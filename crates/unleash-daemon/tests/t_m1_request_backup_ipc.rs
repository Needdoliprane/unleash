// SPDX-License-Identifier: Apache-2.0
//! REQ-REC-002 / REQ-PERSIST-010 : sauvegarde IPC authentifiée et journalisée.
//! REQ-SEC-007 : une politique standard posée ne refuse pas la sauvegarde interne.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use serde_json::{Map, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonError, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, RequestId, Revision};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope, ReceiptState,
};
use unleash_store::{StoreConfig, UnleashStore};
use unleash_testkit::local_test_dir;

const BROKER_DRAIN_ACTIVE: &str = "Travaux broker encore actifs ; verrou d'autorité conservé";

async fn wait_for_backup_drain(handle: &DaemonHandle) {
    // Chaque demande d'arrêt garde son propre délai. Le test borne
    // l'observation de la fin du travail admis après avoir libéré le marqueur.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match handle.shutdown_graceful("drain terminé").await {
                Ok(_) => break,
                Err(DaemonError::InvalidConfiguration(message))
                    if message == BROKER_DRAIN_ACTIVE => {}
                Err(error) => panic!("erreur inattendue après reprise du drain : {error}"),
            }
        }
    })
    .await
    .expect("le drain de la sauvegarde admise doit se terminer");
}

#[derive(Default)]
struct PauseBackup {
    entered: tokio::sync::Notify,
    release: Mutex<bool>,
    condvar: Condvar,
}

#[derive(Default)]
struct PauseDispatch {
    entered: tokio::sync::Notify,
    release: Mutex<bool>,
    condvar: Condvar,
}
impl unleash_store::CutpointObserver for PauseDispatch {
    fn hit(&self, point: unleash_store::StoreCutpoint) -> Result<(), unleash_store::StoreError> {
        if point == unleash_store::StoreCutpoint::C4AfterBrokerDispatchCommit {
            self.entered.notify_one();
            let mut release = self.release.lock().unwrap();
            while !*release {
                release = self.condvar.wait(release).unwrap();
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct LoseBackupReceipt(AtomicBool);
impl unleash_store::CutpointObserver for LoseBackupReceipt {
    fn hit(&self, point: unleash_store::StoreCutpoint) -> Result<(), unleash_store::StoreError> {
        if point == unleash_store::StoreCutpoint::C2AfterCommandCommit
            && self.0.swap(false, Ordering::SeqCst)
        {
            return Err(unleash_store::StoreError::CutpointInjected {
                cutpoint: "C2".into(),
                message: "test".into(),
            });
        }
        Ok(())
    }
}
impl unleash_store::CutpointObserver for PauseBackup {
    fn hit(&self, point: unleash_store::StoreCutpoint) -> Result<(), unleash_store::StoreError> {
        if point == unleash_store::StoreCutpoint::C11aAfterBackupBarrier {
            self.entered.notify_one();
            let mut release = self.release.lock().unwrap();
            while !*release {
                release = self.condvar.wait(release).unwrap();
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct LoseBackupDispatch(AtomicBool);
impl unleash_store::CutpointObserver for LoseBackupDispatch {
    fn hit(&self, point: unleash_store::StoreCutpoint) -> Result<(), unleash_store::StoreError> {
        if point == unleash_store::StoreCutpoint::C4AfterBrokerDispatchCommit
            && self.0.swap(false, Ordering::SeqCst)
        {
            return Err(unleash_store::StoreError::CutpointInjected {
                cutpoint: "C4".into(),
                message: "test".into(),
            });
        }
        Ok(())
    }
}

#[derive(Default)]
struct LoseBackupCompletion(AtomicBool);
impl unleash_store::CutpointObserver for LoseBackupCompletion {
    fn hit(&self, point: unleash_store::StoreCutpoint) -> Result<(), unleash_store::StoreError> {
        if point == unleash_store::StoreCutpoint::C11fAfterBackupJobCommit
            && self.0.swap(false, Ordering::SeqCst)
        {
            return Err(unleash_store::StoreError::CutpointInjected {
                cutpoint: "C11f".into(),
                message: "test".into(),
            });
        }
        Ok(())
    }
}

#[tokio::test]
async fn request_backup_is_authenticated_idempotent_and_physically_verified() {
    use std::os::unix::fs::PermissionsExt;
    let rdv = local_test_dir("m1-request-backup-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-request-backup-data").unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("daemon attendu");
    };
    let socket = handle.socket_path().to_path_buf();
    let mut admin = UnleashClient::connect(ClientConfig::new(
        socket.clone(),
        ClientKind::Cli,
        "backup-test",
    ))
    .await
    .unwrap();
    let mut no_proof = UnleashClient::connect(
        ClientConfig::new(socket.clone(), ClientKind::Cli, "backup-test")
            .without_admin_credential(),
    )
    .await
    .unwrap();
    let backup_id = uuid::Uuid::from_u128(0xb001);
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xb002),
        command_id: CommandId::from_u128(0xb003),
        authority_generation: admin.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id,
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    };
    assert!(matches!(no_proof.send_command(&command).await,
        Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied));
    let mut invalid = command.clone();
    invalid.command_id = CommandId::from_u128(0xb004);
    invalid
        .payload
        .insert("destination".into(), json!("SHOULD_NOT_BE_ECHOED"));
    assert!(matches!(admin.send_command(&invalid).await,
        Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument && !e.message.contains("SHOULD_NOT_BE_ECHOED")));
    let mut invalid_id = command.clone();
    invalid_id.command_id = CommandId::from_u128(0xb005);
    invalid_id.aggregate_id = uuid::Uuid::nil();
    assert!(matches!(admin.send_command(&invalid_id).await,
        Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument));
    let mut invalid_scope = command.clone();
    invalid_scope.command_id = CommandId::from_u128(0xb006);
    invalid_scope.project_id = Some(unleash_domain::ProjectId::from_u128(1));
    assert!(matches!(admin.send_command(&invalid_scope).await,
        Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument));
    let mut invalid_revision = command.clone();
    invalid_revision.command_id = CommandId::from_u128(0xb007);
    invalid_revision.expected_revision = Revision::new(1);
    assert!(matches!(admin.send_command(&invalid_revision).await,
        Err(ClientError::Remote(e)) if e.code == ErrorCode::RevisionConflict));

    let preflight_cfg = StoreConfig::new(data.path());
    assert!(
        !preflight_cfg
            .backups_dir
            .join(backup_id.to_string())
            .exists()
    );
    let preflight_db = preflight_cfg.db_path;
    let reserved_before = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(preflight_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let table_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='backup_requests')",
            [], |row| row.get(0),
        ).unwrap();
        if table_exists {
            conn.query_row("SELECT COUNT(*) FROM backup_requests WHERE backup_id=?1",
                [backup_id.to_string()], |row| row.get::<_, i64>(0)).unwrap()
        } else { 0 }
    }).await.unwrap();
    assert_eq!(reserved_before, 0);
    let mut missing_query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xb009),
        query_type: "GetBackupManifest".into(),
        project_id: None,
        payload: json!({"backup_id":backup_id}).as_object().unwrap().clone(),
    };
    assert!(matches!(no_proof.query(&missing_query).await,
        Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied));
    assert!(matches!(admin.query(&missing_query).await,
        Err(ClientError::Remote(e)) if e.code == ErrorCode::NotFoundOrHidden));
    missing_query
        .payload
        .insert("unexpected".into(), json!("DO_NOT_ECHO"));
    assert!(matches!(admin.query(&missing_query).await,
        Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument && !e.message.contains("DO_NOT_ECHO")));
    let mut concurrent = UnleashClient::connect(ClientConfig::new(
        socket,
        ClientKind::Cli,
        "backup-concurrent-test",
    ))
    .await
    .unwrap();
    let (receipt, duplicate) = tokio::join!(
        admin.send_command(&command),
        concurrent.send_command(&command)
    );
    let receipt = receipt.unwrap();
    assert_eq!(duplicate.unwrap().receipt_id, receipt.receipt_id);
    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(
        admin.send_command(&command).await.unwrap().receipt_id,
        receipt.receipt_id
    );

    let store_cfg = StoreConfig::new(data.path());
    let db_path = store_cfg.db_path.clone();
    let backup_dir = store_cfg.backups_dir.join(backup_id.to_string());
    let observed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let db_path = db_path.clone();
            let status = tokio::task::spawn_blocking(move || {
                let conn = rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
                conn.query_row("SELECT b.state, a.state, (SELECT COUNT(*) FROM action_dispatches d WHERE d.action_id=a.action_id) FROM backup_requests r JOIN backup_jobs b USING(backup_id) JOIN actions a ON a.action_id=r.action_id WHERE r.backup_id=?1",
                    [backup_id.to_string()], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,i64>(2)?))).ok()
            }).await.unwrap();
            if status.as_ref().is_some_and(|(job, action, _)| job == "complete" && action == "observed_success") {
                break status.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await.expect("le reçu Accepted ne prouve pas la sauvegarde ; job/observation attendus");
    assert_eq!(observed.2, 1);
    let verified =
        tokio::task::spawn_blocking(move || UnleashStore::validate_backup(&backup_dir, &store_cfg))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(verified.backup_id.as_uuid(), backup_id);
    assert!(verified.integrity_check_ok);
    assert_eq!(verified.foreign_key_violations, 0);
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xb008),
        query_type: "GetBackupManifest".into(),
        project_id: None,
        payload: json!({"backup_id":backup_id}).as_object().unwrap().clone(),
    };
    let result = admin.query(&query).await.unwrap();
    assert_eq!(result.result["backup_id"], backup_id.to_string());
    assert_eq!(result.result["state"], "completed");
    assert_eq!(
        result.result["manifest"]["backup_id"],
        backup_id.to_string()
    );
    assert!(result.result["manifest_digest"].as_str().is_some());
    assert!(result.watermark.is_some());
    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn required_guard_without_adapter_blocks_backup_before_dispatch() {
    assert_unqualified_profile_blocks_backup(false).await;
}

#[tokio::test]
async fn strict_isolation_without_backend_blocks_backup_before_dispatch() {
    assert_unqualified_profile_blocks_backup(true).await;
}

async fn assert_unqualified_profile_blocks_backup(strict: bool) {
    use std::os::unix::fs::PermissionsExt;
    use unleash_domain::ActorId;
    use unleash_store::{
        AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
        GuardConfigInput, GuardPolicyMode, GuardTransport, PolicyIsolationMode, PolicyScopeKind,
    };
    let rdv = local_test_dir("m1-guard-backup-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-guard-backup-data").unwrap();
    let data_dir = data.path().to_path_buf();
    let seed_dir = data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(StoreConfig::new(seed_dir)).unwrap();
        let generation = store.daemon_state().unwrap().authority_generation;
        let actor = ActorId::new("fixture-admin").unwrap();
        let caller = CallerAuthority {
            actor_id: actor.clone(),
            role: CallerRole::PolicyAdmin,
        };
        let (command_type, target_aggregate, mutation) = if strict {
            (
                "SetPolicy",
                AggregateKind::SecurityPolicy,
                CommandMutation::SetPolicy {
                    scope_kind: PolicyScopeKind::Global,
                    scope_id: "global".into(),
                    isolation_mode: PolicyIsolationMode::Strict,
                    policy_version: "test-v1".into(),
                    reason: "test fixture".into(),
                    caller,
                },
            )
        } else {
            (
                "ConfigureGuard",
                AggregateKind::GuardConfig,
                CommandMutation::ConfigureGuard {
                    config: GuardConfigInput {
                        config_id: "default".into(),
                        guard_mode: GuardPolicyMode::GuardRequired,
                        endpoint: Some("unix:///nonexistent-test-guard.sock".into()),
                        transport: GuardTransport::UnixSocket,
                        secret_ref_id: None,
                        evaluate_timeout_ms: 2000,
                        health_check_interval_s: 30,
                        decision_cache_max_age_s: 0,
                        fallback_policy_ref: None,
                        guard_mapping_profile: "none_accepted".into(),
                        reason: "test fixture".into(),
                    },
                    caller,
                },
            )
        };
        store
            .commit_command(CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(910),
                    command_id: CommandId::from_u128(911),
                    authority_generation: generation,
                    actor_ref: None,
                    project_id: None,
                    aggregate_id: generation.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: command_type.into(),
                    payload: Map::new(),
                },
                target_aggregate,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation,
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
    })
    .await
    .unwrap();
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data_dir.clone()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu")
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "guard-test",
    ))
    .await
    .unwrap();
    let backup_id = uuid::Uuid::from_u128(920);
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(921),
        command_id: CommandId::from_u128(922),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id,
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    };
    let receipt = client.send_command(&command).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(923),
        query_type: "GetBackupManifest".into(),
        project_id: None,
        payload: json!({"backup_id":backup_id}).as_object().unwrap().clone(),
    };
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let result = client.query(&query).await.unwrap();
            if result.result["state"] == "blocked" {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("refus Guard durable attendu");
    assert_eq!(
        result.result["blocked_reason"],
        if strict {
            "isolation_profile_unavailable"
        } else {
            "guard_profile_unavailable"
        }
    );
    assert!(result.result["manifest"].is_null());
    let store_cfg = StoreConfig::new(&data_dir);
    assert!(!store_cfg.backups_dir.join(backup_id.to_string()).exists());
    let count = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(store_cfg.db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.query_row("SELECT COUNT(*) FROM action_dispatches d JOIN backup_requests r ON r.action_id=d.action_id WHERE r.backup_id=?1", [backup_id.to_string()], |r| r.get::<_,i64>(0)).unwrap()
    }).await.unwrap();
    assert_eq!(count, 0);
    handle.shutdown_graceful("test").await.unwrap();
}

// OPUS-001 : sous `unleashd --pinned-guard-endpoint` (posé par `unleash worker persistent-ui`),
// seule `guard_required` vers l'endpoint épinglé est admise, à la mutation comme à l'autorisation.
const OPUS_001_PIN: &str = "https://127.0.0.1:9";

async fn opus_001_daemon(
    rdv: &std::path::Path,
    data: &std::path::Path,
    pinned: Option<&str>,
) -> (DaemonHandle, UnleashClient) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(rdv, std::fs::Permissions::from_mode(0o700)).unwrap();
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.to_path_buf()),
        rendezvous_dir: Some(rdv.to_path_buf()),
        pinned_guard_endpoint: pinned.map(Into::into),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu")
    };
    // Client Cli porteur de la preuve admin : même rôle Administer que l'UI confinée ou un terminal.
    let admin = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "opus-001",
    ))
    .await
    .unwrap();
    (handle, admin)
}

fn opus_001_command(
    generation: unleash_domain::AuthorityGeneration,
    id: u128,
    command_type: &str,
    aggregate_id: uuid::Uuid,
    revision: u64,
    payload: Map<String, serde_json::Value>,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: generation,
        actor_ref: None,
        project_id: None,
        aggregate_id,
        expected_revision: Revision::new(revision),
        command_type: command_type.into(),
        payload,
    }
}

fn opus_001_configure_guard(
    generation: unleash_domain::AuthorityGeneration,
    id: u128,
    revision: u64,
    mode: &str,
    endpoint: Option<&str>,
) -> CommandEnvelope {
    let (transport, profile) = match endpoint {
        Some(_) => ("https_tls", "unleash.guard_mapping.approval_v1"),
        None => ("none", "none_accepted"),
    };
    let payload = json!({"config": {
        "config_id": "default", "guard_mode": mode, "endpoint": endpoint, "transport": transport,
        "secret_ref_id": null, "evaluate_timeout_ms": 5000, "health_check_interval_s": 30,
        "decision_cache_max_age_s": 0, "fallback_policy_ref": null,
        "guard_mapping_profile": profile, "reason": "opus-001"
    }});
    let payload = payload.as_object().unwrap().clone();
    opus_001_command(
        generation,
        id,
        "ConfigureGuard",
        generation.as_uuid(),
        revision,
        payload,
    )
}

#[tokio::test]
async fn opus_001_pinned_guard_refuses_broker_only_downgrade_and_other_endpoint() {
    let rdv = local_test_dir("opus-001a-rdv").unwrap();
    let data = local_test_dir("opus-001a-data").unwrap();
    let (handle, mut admin) = opus_001_daemon(rdv.path(), data.path(), Some(OPUS_001_PIN)).await;
    let generation = admin.hello().authority_generation;

    // Rétrogradation `broker_only` par une session Administer : refusée.
    let downgrade = admin
        .send_command(&opus_001_configure_guard(
            generation,
            0x0010_0001,
            0,
            "broker_only",
            None,
        ))
        .await;
    assert!(
        matches!(&downgrade, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument),
        "ConfigureGuard broker_only doit être refusé sous épingle guard_required, obtenu {downgrade:?}"
    );

    // Le réalignement de `persistent-ui` reste admis ; la même charge vers un autre endpoint est refusée.
    let aligned = admin
        .send_command(&opus_001_configure_guard(
            generation,
            0x0010_0002,
            0,
            "guard_required",
            Some(OPUS_001_PIN),
        ))
        .await
        .unwrap();
    assert_eq!(aligned.new_revision, Revision::new(1));
    let rerouted = admin
        .send_command(&opus_001_configure_guard(
            generation,
            0x0010_0003,
            1,
            "guard_required",
            Some("https://127.0.0.1:10"),
        ))
        .await;
    assert!(
        matches!(&rerouted, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument),
        "ConfigureGuard vers un autre endpoint doit être refusé, obtenu {rerouted:?}"
    );
    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn opus_001_pinned_guard_refuses_local_fallback_from_persisted_config() {
    let rdv = local_test_dir("opus-001b-rdv").unwrap();
    let data = local_test_dir("opus-001b-data").unwrap();
    // Configuration persistée hors épingle (antérieure, restaurée ou éditée dans le SQLite) :
    // `guard_optional` avec repli local préautorisé vers un Guard injoignable.
    let (unpinned, mut admin) = opus_001_daemon(rdv.path(), data.path(), None).await;
    let generation = admin.hello().authority_generation;
    let mut optional = opus_001_configure_guard(
        generation,
        0x0010_0100,
        0,
        "guard_optional",
        Some(OPUS_001_PIN),
    );
    optional.payload.get_mut("config").unwrap()["fallback_policy_ref"] =
        json!("policy.local.fallback.v1");
    admin.send_command(&optional).await.unwrap();
    drop(admin);
    unpinned.shutdown_graceful("test").await.unwrap();

    let (handle, mut admin) = opus_001_daemon(rdv.path(), data.path(), Some(OPUS_001_PIN)).await;
    let backup_id = uuid::Uuid::from_u128(0x0010_0200);
    let receipt = admin
        .send_command(&opus_001_command(
            admin.hello().authority_generation,
            0x0010_0201,
            "RequestBackup",
            backup_id,
            0,
            Map::new(),
        ))
        .await
        .unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x0010_0202),
        query_type: "GetBackupManifest".into(),
        project_id: None,
        payload: json!({"backup_id": backup_id}).as_object().unwrap().clone(),
    };
    let manifest = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let result = admin.query(&query).await.unwrap();
            if matches!(
                result.result["state"].as_str(),
                Some("blocked" | "completed")
            ) {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("issue terminale de la sauvegarde attendue");
    assert_eq!(
        manifest.result["state"], "blocked",
        "repli local sans GuardPort sous épingle : {}",
        manifest.result
    );
    assert_eq!(
        manifest.result["blocked_reason"],
        "guard_profile_unavailable"
    );
    handle.shutdown_graceful("test").await.unwrap();
}

// T-F017-013 / AC-F017-007 / REQ-SEC-007 : une politique validée ne refuse pas la sauvegarde interne.
// Le courtier réservé à `RequestBackup` doit être lié à la révision de politique que la
// demande a engagée : construit à la révision initiale, il répond `PolicyDenied` dès qu'une
// politique a été posée, même standard. L'empreinte de politique engagée est relue dans le
// journal causal du courtier et confrontée à celle de la politique posée, que le magasin
// calcule avant le démarrage du démon.
#[tokio::test]
async fn standard_policy_does_not_deny_internal_backup() {
    use std::os::unix::fs::PermissionsExt;
    use unleash_domain::ActorId;
    use unleash_store::{
        AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
        PolicyIsolationMode, PolicyScopeKind, policies_secrets::engaged_policy_digest,
    };
    let rdv = local_test_dir("m1-standard-backup-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-standard-backup-data").unwrap();
    let data_dir = data.path().to_path_buf();
    let seed_dir = data_dir.clone();
    let posed = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(StoreConfig::new(seed_dir)).unwrap();
        let generation = store.daemon_state().unwrap().authority_generation;
        let actor = ActorId::new("fixture-admin").unwrap();
        store
            .commit_command(CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(930),
                    command_id: CommandId::from_u128(931),
                    authority_generation: generation,
                    actor_ref: None,
                    project_id: None,
                    aggregate_id: generation.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: "SetPolicy".into(),
                    payload: Map::new(),
                },
                target_aggregate: AggregateKind::SecurityPolicy,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::SetPolicy {
                    scope_kind: PolicyScopeKind::Global,
                    scope_id: "global".into(),
                    isolation_mode: PolicyIsolationMode::Standard,
                    policy_version: "test-standard-v1".into(),
                    reason: "test fixture".into(),
                    caller: CallerAuthority {
                        actor_id: actor.clone(),
                        role: CallerRole::PolicyAdmin,
                    },
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
        let summary = store.read_policy_summary_snapshot(None).unwrap().value;
        let digest = engaged_policy_digest(&summary).unwrap().as_prefixed_str();
        (
            summary
                .global_policy
                .as_ref()
                .map_or(u64::MAX, |policy| policy.revision.as_u64()),
            digest,
        )
    })
    .await
    .unwrap();
    assert_eq!(posed.0, 1, "la politique standard posée est la révision 1");
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data_dir.clone()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "standard-policy-backup-test",
    ))
    .await
    .unwrap();
    let backup_id = uuid::Uuid::from_u128(932);
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(933),
        command_id: CommandId::from_u128(934),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id,
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    };
    assert_eq!(
        client.send_command(&command).await.unwrap().state,
        ReceiptState::Accepted
    );

    let store_cfg = StoreConfig::new(&data_dir);
    let db_path = store_cfg.db_path.clone();
    let mut last = (
        "aucune ligne".to_owned(),
        "aucune ligne".to_owned(),
        "aucune ligne".to_owned(),
    );
    let completed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let db_path = db_path.clone();
            let observed = tokio::task::spawn_blocking(move || {
                let conn = rusqlite::Connection::open_with_flags(
                    db_path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .unwrap();
                conn.query_row(
                    "SELECT b.state, a.state, COALESCE((SELECT e.state FROM broker_evaluations e WHERE e.action_id=r.action_id ORDER BY e.ordinal DESC LIMIT 1),'aucune évaluation') FROM backup_requests r JOIN backup_jobs b USING(backup_id) JOIN actions a ON a.action_id=r.action_id WHERE r.backup_id=?1",
                    [backup_id.to_string()],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
                )
                .ok()
            })
            .await
            .unwrap();
            if let Some((job, action, evaluation)) = observed.as_ref() {
                if job == "complete" && action == "observed_success" {
                    return;
                }
                assert!(
                    !matches!(evaluation.as_str(), "denied")
                        && !matches!(
                            action.as_str(),
                            "denied" | "observed_failure" | "outcome_unknown" | "cancelled"
                        ),
                    "une politique standard validée ne doit pas refuser la sauvegarde ; états observés : job='{job}', action='{action}', évaluation du courtier='{evaluation}'"
                );
                last = (job.clone(), action.clone(), evaluation.clone());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        completed.is_ok(),
        "une politique standard validée ne doit pas refuser la sauvegarde ; derniers états observés : job='{}', action='{}', évaluation du courtier='{}'",
        last.0,
        last.1,
        last.2
    );
    let engaged = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(
            store_cfg.db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        conn.query_row(
            "SELECT r.policy_revision, e.policy_snapshot_hash FROM backup_requests r JOIN broker_evaluations e ON e.action_id=r.action_id WHERE r.backup_id=?1 ORDER BY e.ordinal DESC LIMIT 1",
            [backup_id.to_string()],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(engaged.0, 1, "la sauvegarde engage la révision posée");
    assert_eq!(
        engaged.1, posed.1,
        "l'empreinte de politique engagée est celle de la révision posée"
    );
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(935),
        query_type: "GetBackupManifest".into(),
        project_id: None,
        payload: json!({"backup_id": backup_id}).as_object().unwrap().clone(),
    };
    let result = client.query(&query).await.unwrap();
    assert_eq!(result.result["state"], "completed");
    assert!(!result.result["manifest"].is_null());
    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn stopping_during_real_backup_retains_authority_until_writer_finishes() {
    use std::os::unix::fs::PermissionsExt;
    let rdv = local_test_dir("m1-stop-backup-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-stop-backup-data").unwrap();
    let pause = Arc::new(PauseBackup::default());
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        shutdown_drain_timeout: Duration::from_millis(200),
        store_overrides: unleash_daemon::StoreOverrides {
            cutpoints: Some(pause.clone()),
            ..Default::default()
        },
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg.clone()).await.unwrap()
    else {
        panic!("daemon attendu")
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "stop-backup-test",
    ))
    .await
    .unwrap();
    let backup_id = uuid::Uuid::from_u128(0xc001);
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xc002),
        command_id: CommandId::from_u128(0xc003),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id,
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    };
    assert_eq!(
        client.send_command(&command).await.unwrap().state,
        ReceiptState::Accepted
    );
    tokio::time::timeout(Duration::from_secs(10), pause.entered.notified())
        .await
        .unwrap();
    let in_progress = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xc004),
            query_type: "GetBackupManifest".into(),
            project_id: None,
            payload: json!({"backup_id":backup_id}).as_object().unwrap().clone(),
        })
        .await
        .unwrap();
    assert_eq!(in_progress.result["state"], "executing");
    assert!(in_progress.result["manifest"].is_null());
    assert!(matches!(
        handle.shutdown_graceful("backup actif").await,
        Err(DaemonError::InvalidConfiguration(message)) if message == BROKER_DRAIN_ACTIVE
    ));
    assert!(matches!(
        UnleashDaemon::start(cfg.clone()).await,
        Err(unleash_daemon::DaemonError::DaemonAlreadyRunning { .. }
            | unleash_daemon::DaemonError::AuthorityAlreadyActive { .. })
    ));
    *pause.release.lock().unwrap() = true;
    pause.condvar.notify_one();
    drop(client);
    wait_for_backup_drain(&handle).await;
    let DaemonStartOutcome::Started(restarted) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("redémarrage attendu")
    };
    let db_path = StoreConfig::new(data.path()).db_path;
    let (action_state, dispatches) = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.query_row("SELECT a.state, (SELECT COUNT(*) FROM action_dispatches d WHERE d.action_id=a.action_id) FROM backup_requests r JOIN actions a ON a.action_id=r.action_id WHERE r.backup_id=?1",
            [backup_id.to_string()], |r| Ok((r.get::<_,String>(0)?, r.get::<_,i64>(1)?))).unwrap()
    }).await.unwrap();
    assert_eq!(action_state, "outcome_unknown");
    assert_eq!(dispatches, 1);
    restarted.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn lost_backup_receipt_is_reconciled_before_a_single_dispatch() {
    use std::os::unix::fs::PermissionsExt;
    use unleash_protocol::RetryClass;
    let rdv = local_test_dir("m1-lost-backup-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-lost-backup-data").unwrap();
    let cut = Arc::new(LoseBackupReceipt::default());
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        store_overrides: unleash_daemon::StoreOverrides {
            cutpoints: Some(cut.clone()),
            ..Default::default()
        },
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("daemon attendu")
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "lost-backup-test",
    ))
    .await
    .unwrap();
    let backup_id = uuid::Uuid::from_u128(0xd001);
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xd002),
        command_id: CommandId::from_u128(0xd003),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id,
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    };
    cut.0.store(true, Ordering::SeqCst);
    assert!(
        matches!(client.send_command(&command).await, Err(ClientError::Remote(e))
        if e.retry_class == RetryClass::AfterReconciliation)
    );
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xd004),
        query_type: "GetBackupManifest".into(),
        project_id: None,
        payload: json!({"backup_id":backup_id}).as_object().unwrap().clone(),
    };
    let pending = client.query(&query).await.unwrap();
    if pending.result["state"] != "completed" {
        assert!(pending.result["manifest"].is_null());
    }
    let store_cfg = StoreConfig::new(data.path());
    // La reprise doit se faire depuis la réservation attestée, sans attendre
    // qu'un client renvoie la commande.
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let result = client.query(&query).await.unwrap();
            if result.result["state"] == "completed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    let receipt = client.send_command(&command).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(
        client.send_command(&command).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    let count = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(store_cfg.db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.query_row("SELECT COUNT(*) FROM action_dispatches d JOIN backup_requests r ON r.action_id=d.action_id WHERE r.backup_id=?1",
            [backup_id.to_string()], |r| r.get::<_,i64>(0)).unwrap()
    }).await.unwrap();
    assert_eq!(count, 1);
    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn lost_dispatch_ack_never_launches_or_reissues_backup() {
    use std::os::unix::fs::PermissionsExt;
    let rdv = local_test_dir("m1-c4-backup-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-c4-backup-data").unwrap();
    let cut = Arc::new(LoseBackupDispatch::default());
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        store_overrides: unleash_daemon::StoreOverrides {
            cutpoints: Some(cut.clone()),
            ..Default::default()
        },
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg.clone()).await.unwrap()
    else {
        panic!("daemon attendu")
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "c4-backup-test",
    ))
    .await
    .unwrap();
    let backup_id = uuid::Uuid::from_u128(0xe001);
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xe002),
        command_id: CommandId::from_u128(0xe003),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id,
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    };
    cut.0.store(true, Ordering::SeqCst);
    let receipt = client.send_command(&command).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let cfg_store = StoreConfig::new(data.path());
    let db_path = cfg_store.db_path.clone();
    let backup_dir = cfg_store.backups_dir.join(backup_id.to_string());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let db_path = db_path.clone();
            let count = tokio::task::spawn_blocking(move || {
                let conn = rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
                conn.query_row("SELECT COUNT(*) FROM action_dispatches d JOIN backup_requests r ON r.action_id=d.action_id WHERE r.backup_id=?1",
                    [backup_id.to_string()], |r| r.get::<_, i64>(0)).unwrap()
            }).await.unwrap();
            if count == 1 { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    assert!(!backup_dir.exists());
    assert_eq!(
        client.send_command(&command).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    assert!(!backup_dir.exists());
    drop(client);
    handle.shutdown_graceful("test").await.unwrap();
    assert!(!backup_dir.exists());
    let DaemonStartOutcome::Started(restarted) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("redémarrage attendu")
    };
    let state = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(cfg_store.db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.query_row("SELECT a.state, (SELECT COUNT(*) FROM action_dispatches d WHERE d.action_id=a.action_id) FROM backup_requests r JOIN actions a ON a.action_id=r.action_id WHERE r.backup_id=?1",
            [backup_id.to_string()], |r| Ok((r.get::<_,String>(0)?, r.get::<_,i64>(1)?))).unwrap()
    }).await.unwrap();
    assert_eq!(state, ("outcome_unknown".into(), 1));
    restarted.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn stop_after_dispatch_keeps_lock_until_the_admitted_backup_finishes() {
    use std::os::unix::fs::PermissionsExt;

    let rdv = local_test_dir("m1-stop-c4-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-stop-c4-data").unwrap();
    let pause = Arc::new(PauseDispatch::default());
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        shutdown_drain_timeout: Duration::from_millis(200),
        store_overrides: unleash_daemon::StoreOverrides {
            cutpoints: Some(pause.clone()),
            ..Default::default()
        },
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg.clone()).await.unwrap()
    else {
        panic!("daemon attendu")
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "stop-c4-test",
    ))
    .await
    .unwrap();
    let backup_id = uuid::Uuid::from_u128(0xf001);
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xf002),
        command_id: CommandId::from_u128(0xf003),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id,
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    };
    assert_eq!(
        client.send_command(&command).await.unwrap().state,
        ReceiptState::Accepted
    );
    tokio::time::timeout(Duration::from_secs(10), pause.entered.notified())
        .await
        .unwrap();
    let store_cfg = StoreConfig::new(data.path());
    let backup_dir = store_cfg.backups_dir.join(backup_id.to_string());
    let db_path = store_cfg.db_path.clone();
    let before = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.query_row("SELECT a.state, (SELECT COUNT(*) FROM action_dispatches d WHERE d.action_id=a.action_id) FROM backup_requests r JOIN actions a ON a.action_id=r.action_id WHERE r.backup_id=?1",
            [backup_id.to_string()], |r| Ok((r.get::<_,String>(0)?, r.get::<_,i64>(1)?))).unwrap()
    }).await.unwrap();
    assert_eq!(before, ("dispatching".into(), 1));
    assert!(!backup_dir.exists());
    assert!(matches!(
        handle.shutdown_graceful("stop au marqueur").await,
        Err(DaemonError::InvalidConfiguration(message)) if message == BROKER_DRAIN_ACTIVE
    ));
    assert!(matches!(
        UnleashDaemon::start(cfg.clone()).await,
        Err(unleash_daemon::DaemonError::DaemonAlreadyRunning { .. }
            | unleash_daemon::DaemonError::AuthorityAlreadyActive { .. })
    ));
    *pause.release.lock().unwrap() = true;
    pause.condvar.notify_one();
    drop(client);
    wait_for_backup_drain(&handle).await;
    assert!(backup_dir.join("manifest.json").is_file());
    let DaemonStartOutcome::Started(restarted) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("redémarrage attendu")
    };
    let after = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(store_cfg.db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.query_row("SELECT a.state, (SELECT COUNT(*) FROM action_dispatches d WHERE d.action_id=a.action_id) FROM backup_requests r JOIN actions a ON a.action_id=r.action_id WHERE r.backup_id=?1",
            [backup_id.to_string()], |r| Ok((r.get::<_,String>(0)?, r.get::<_,i64>(1)?))).unwrap()
    }).await.unwrap();
    assert_eq!(after, ("outcome_unknown".into(), 1));
    restarted.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn completed_backup_is_distinguished_from_unknown_broker_observation() {
    use std::os::unix::fs::PermissionsExt;
    let rdv = local_test_dir("m1-c11f-backup-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-c11f-backup-data").unwrap();
    let cut = Arc::new(LoseBackupCompletion::default());
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        store_overrides: unleash_daemon::StoreOverrides {
            cutpoints: Some(cut.clone()),
            ..Default::default()
        },
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg.clone()).await.unwrap()
    else {
        panic!("daemon attendu")
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "c11f-test",
    ))
    .await
    .unwrap();
    let backup_id = uuid::Uuid::from_u128(0x1101);
    let command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x1102),
        command_id: CommandId::from_u128(0x1103),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id,
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    };
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x1104),
        query_type: "GetBackupManifest".into(),
        project_id: None,
        payload: json!({"backup_id":backup_id}).as_object().unwrap().clone(),
    };
    cut.0.store(true, Ordering::SeqCst);
    let receipt = client.send_command(&command).await.unwrap();
    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let result = client.query(&query).await.unwrap();
            if result.result["state"] == "completed" {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(completed.result["action_state"], "dispatching");
    assert_eq!(completed.result["lineage_status"], "current");
    assert_eq!(
        completed.result["authority_generation"],
        command.authority_generation.to_string()
    );
    assert!(completed.result["manifest"].is_object());
    assert!(completed.result["manifest_digest"].is_string());
    assert_eq!(
        client.send_command(&command).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    drop(client);
    handle.shutdown_graceful("test").await.unwrap();
    let DaemonStartOutcome::Started(restarted) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("redémarrage attendu")
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        restarted.socket_path().to_path_buf(),
        ClientKind::Cli,
        "c11f-test",
    ))
    .await
    .unwrap();
    let result = client.query(&query).await.unwrap();
    assert_eq!(result.result["state"], "completed");
    assert_eq!(result.result["action_state"], "outcome_unknown");
    assert_eq!(result.result["lineage_status"], "current");
    assert!(result.result["manifest"].is_object());
    restarted.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn request_backup_guardport_require_approval_resolves_after_approval() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use unleash_action_broker::{GUARD_PORT_PROTOCOL_VERSION, GuardConstraint};
    use unleash_guard_adapter::wire::{
        GuardEvaluateResponse, GuardEvaluateResponseV1_1, GuardHealthResponse, ReasonEntryV1_1,
        WireCapabilitiesResponse, WireGuardDecision, WireHealthStatus,
    };
    use unleash_guard_adapter::{
        APPROVAL_V1_PROFILE_ID, CONTRACT_VERSION_V1_1, DEFAULT_CONTRACT_VERSION,
    };

    let require_approval_mode = Arc::new(AtomicBool::new(true));
    let guard_evaluate_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let captured_eval_bodies = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let shutdown = Arc::new(tokio::sync::Notify::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let guard_addr = listener.local_addr().unwrap();

    let mode_srv = Arc::clone(&require_approval_mode);
    let eval_calls_srv = Arc::clone(&guard_evaluate_calls);
    let bodies_srv = Arc::clone(&captured_eval_bodies);
    let shut_srv = Arc::clone(&shutdown);
    tokio::spawn(async move {
        let mut seq_counter: u64 = 0;
        loop {
            tokio::select! {
                () = shut_srv.notified() => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break };
                    seq_counter = seq_counter.saturating_add(1);
                    let seq = seq_counter;
                    let mode_conn = Arc::clone(&mode_srv);
                    let calls_conn = Arc::clone(&eval_calls_srv);
                    let bodies_conn = Arc::clone(&bodies_srv);
                    tokio::spawn(async move {
                        let mut raw = Vec::new();
                        let mut buf = [0_u8; 4096];
                        let mut header_end = None;
                        let mut content_len = 0_usize;
                        loop {
                            match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await {
                                Ok(Ok(0) | Err(_)) | Err(_) => break,
                                Ok(Ok(n)) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if header_end.is_none()
                                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                                    {
                                        header_end = Some(pos + 4);
                                        let head = String::from_utf8_lossy(&raw[..pos]);
                                        content_len = head
                                            .lines()
                                            .find_map(|line| {
                                                let (k, v) = line.split_once(':')?;
                                                k.eq_ignore_ascii_case("content-length")
                                                    .then(|| v.trim().parse::<usize>().ok())
                                                    .flatten()
                                            })
                                            .unwrap_or(0);
                                    }
                                    if let Some(end) = header_end
                                        && raw.len() >= end + content_len
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                        let Some(end) = header_end else { return; };
                        let head_str = String::from_utf8_lossy(&raw[..end - 4]);
                        let req_line = head_str.lines().next().unwrap_or("");
                        let mut parts = req_line.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let path = parts.next().unwrap_or("");
                        let body_end = (end + content_len).min(raw.len());
                        let body_bytes = &raw[end..body_end];
                        let now_ms = chrono::Utc::now().timestamp_millis();

                        let (status, resp_json) = match (method, path) {
                            ("GET", "/v1/capabilities") => {
                                let caps = WireCapabilitiesResponse {
                                    schema_version: String::from(DEFAULT_CONTRACT_VERSION),
                                    protocol_version: String::from(GUARD_PORT_PROTOCOL_VERSION),
                                    contract_versions: vec![
                                        String::from(DEFAULT_CONTRACT_VERSION),
                                        String::from(CONTRACT_VERSION_V1_1),
                                    ],
                                    mapping_profiles: vec![String::from(APPROVAL_V1_PROFILE_ID)],
                                    default_mapping_profile: String::from(APPROVAL_V1_PROFILE_ID),
                                    supports_revocation: true,
                                    supports_suspend_resume: false,
                                    supports_execute_authorized_action: false,
                                    supports_remote_approval: true,
                                    supports_remote_policy_write: false,
                                    supports_policy_summary: true,
                                    supports_audit_reference: true,
                                    supported_obligations: Vec::new(),
                                    supported_effect_classes: vec![
                                        String::from("local_write"),
                                        String::from("process_exec"),
                                        String::from("network_egress"),
                                    ],
                                    max_timeout_ms: 60_000,
                                    recommended_timeout_ms: 5_000,
                                    checked_at_ms: now_ms,
                                    signature_sha256: None,
                                };
                                ("200 OK", serde_json::to_string(&caps).unwrap())
                            }
                            ("GET", "/v1/health") => {
                                let health = GuardHealthResponse {
                                    schema_version: String::from(DEFAULT_CONTRACT_VERSION),
                                    status: WireHealthStatus::Healthy,
                                    contract_version: String::from(DEFAULT_CONTRACT_VERSION),
                                    policy_version: String::from("1"),
                                    checked_at_ms: now_ms,
                                    signature_sha256: None,
                                };
                                ("200 OK", serde_json::to_string(&health).unwrap())
                            }
                            ("POST", "/v1/evaluate") => {
                                calls_conn.fetch_add(1, Ordering::SeqCst);
                                let req_val: serde_json::Value =
                                    serde_json::from_slice(body_bytes).unwrap();
                                bodies_conn.lock().unwrap().push(req_val.clone());
                                let schema_ver = req_val["schema_version"]
                                    .as_str()
                                    .unwrap_or(DEFAULT_CONTRACT_VERSION);
                                let req_id = req_val["request_id"].as_str().unwrap().to_owned();
                                let intent_digest =
                                    req_val["intent_digest"].as_str().unwrap().to_owned();
                                let tenant_id = req_val["tenant_id"]
                                    .as_str()
                                    .unwrap_or("local")
                                    .to_owned();
                                let subject_key = req_val["subject"]["principal_id"]
                                    .as_str()
                                    .unwrap_or("local-user")
                                    .to_owned();
                                let guard_eval_id = format!("guard-eval-{seq}");
                                let require_approval = mode_conn.load(Ordering::SeqCst);
                                let constraints = if require_approval {
                                    let approval_request_id = format!("apr_backup_{seq}");
                                    let mut params = BTreeMap::new();
                                    params.insert(
                                        String::from("profile"),
                                        String::from(APPROVAL_V1_PROFILE_ID),
                                    );
                                    params.insert(
                                        String::from("approval_request_id"),
                                        approval_request_id.clone(),
                                    );
                                    params.insert(String::from("approval_digest"), intent_digest);
                                    params.insert(
                                        String::from("evaluation_id"),
                                        guard_eval_id.clone(),
                                    );
                                    params.insert(String::from("tenant_id"), tenant_id);
                                    params.insert(String::from("subject_key"), subject_key);
                                    params.insert(
                                        String::from("expires_at_ms"),
                                        (now_ms + 300_000).to_string(),
                                    );
                                    vec![GuardConstraint {
                                        constraint_id: approval_request_id,
                                        kind: String::from("unleash.approval_v1.request"),
                                        parameters: params,
                                        contradiction_group: None,
                                        continuous: false,
                                    }]
                                } else {
                                    Vec::new()
                                };
                                let (decision, reason_code, reason_message) = if require_approval {
                                    (
                                        WireGuardDecision::RequireApproval,
                                        String::from("POLICY_APPROVAL_REQUIRED"),
                                        String::from(
                                            "Approbation humaine requise pour sauvegarde",
                                        ),
                                    )
                                } else {
                                    (
                                        WireGuardDecision::Allow,
                                        String::from("ALLOW"),
                                        String::from("Sauvegarde approuvée"),
                                    )
                                };
                                let payload_str = if schema_ver == CONTRACT_VERSION_V1_1 {
                                    let auth_eval_id = req_val["authorization_evaluation_id"]
                                        .as_str()
                                        .unwrap_or(&guard_eval_id)
                                        .to_owned();
                                    let resp = GuardEvaluateResponseV1_1 {
                                        schema_version: String::from(CONTRACT_VERSION_V1_1),
                                        request_id: req_id,
                                        authorization_evaluation_id: auth_eval_id,
                                        decision,
                                        evaluation_id: guard_eval_id,
                                        policy_version: String::from("1"),
                                        policy_revision: 1,
                                        reason_code: reason_code.clone(),
                                        reason_message: reason_message.clone(),
                                        reasons: vec![ReasonEntryV1_1 {
                                            code: reason_code,
                                            message: reason_message,
                                            source: String::from("policy"),
                                        }],
                                        expires_at_ms: Some(now_ms + 300_000),
                                        constraints,
                                        audit_ref: format!("audit:backup:{seq}"),
                                        request_hash: format!("sha256:{}", "a".repeat(64)),
                                        signature_sha256: None,
                                    };
                                    serde_json::to_string(&resp).unwrap()
                                } else {
                                    let resp = GuardEvaluateResponse {
                                        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
                                        request_id: req_id,
                                        decision,
                                        evaluation_id: guard_eval_id,
                                        policy_version: String::from("1"),
                                        reason_code,
                                        reason_message,
                                        expires_at_ms: Some(now_ms + 300_000),
                                        constraints,
                                        signature_sha256: None,
                                    };
                                    serde_json::to_string(&resp).unwrap()
                                };
                                ("200 OK", payload_str)
                            }
                            _ => ("404 Not Found", String::from("{}")),
                        };
                        let reply = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_json}",
                            resp_json.len()
                        );
                        let _ = stream.write_all(reply.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            }
        }
    });

    let rdv = local_test_dir("m1-backup-approval-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-backup-approval-data").unwrap();
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu");
    };

    let mut admin = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "backup-guard-approval-test",
    ))
    .await
    .unwrap();
    let auth_gen = admin.hello().authority_generation;

    let guard_cfg_rcpt = admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xD101),
            command_id: CommandId::from_u128(0xD101),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: json!({
                "config": {
                    "config_id": "default",
                    "guard_mode": "guard_required",
                    "endpoint": format!("http://{guard_addr}"),
                    "transport": "https_tls",
                    "secret_ref_id": null,
                    "evaluate_timeout_ms": 5000,
                    "health_check_interval_s": 30,
                    "decision_cache_max_age_s": 0,
                    "fallback_policy_ref": null,
                    "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                    "reason": "require approval for RequestBackup regression"
                }
            })
            .as_object()
            .unwrap()
            .clone(),
        })
        .await
        .unwrap();
    assert!(matches!(
        guard_cfg_rcpt.state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));

    let health_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let h = admin
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xD102),
                query_type: "ReadGuardHealth".into(),
                project_id: None,
                payload: Map::new(),
            })
            .await
            .unwrap();
        if h.result["health_status"] == "healthy" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < health_deadline,
            "ReadGuardHealth non healthy: {:?}",
            h.result
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let backup_id = uuid::Uuid::from_u128(0xD200);
    let req_rcpt = admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xD201),
            command_id: CommandId::from_u128(0xD201),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_id,
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(req_rcpt.state, ReceiptState::Accepted);

    // Phase 1: GuardPort returns RequireApproval -> backup stays Claimed with action_state = approval_required.
    let phase1_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let (action_id, approval_scope, payload_hash, action_rev) = loop {
        let manifest = admin
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xD202),
                query_type: "GetBackupManifest".into(),
                project_id: None,
                payload: json!({ "backup_id": backup_id })
                    .as_object()
                    .unwrap()
                    .clone(),
            })
            .await
            .unwrap();
        let rec = admin
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xD203),
                query_type: "InspectRecovery".into(),
                project_id: None,
                payload: Map::new(),
            })
            .await
            .unwrap();
        if manifest.result["state"] == "claimed"
            && manifest.result["action_state"] == "approval_required"
            && let Some(items) = rec.result["items"]
                .as_array()
                .or_else(|| rec.result["pending_unknown_actions"].as_array())
            && let Some(item) = items
                .iter()
                .find(|entry| entry["state"] == "approval_required")
        {
            break (
                item["action_id"].as_str().unwrap().to_owned(),
                item["approval_scope"]
                    .as_str()
                    .or_else(|| item["scope_key"].as_str())
                    .unwrap()
                    .to_owned(),
                item["payload_hash"].as_str().unwrap().to_owned(),
                u64::try_from(item["revision"].as_i64().unwrap()).unwrap(),
            );
        }
        assert!(
            tokio::time::Instant::now() < phase1_deadline,
            "RequestBackup did not reach approval_required: manifest={:?} recovery={:?}",
            manifest.result,
            rec.result
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    // Phase 2: Switch GuardPort to Allow, approve via ResolveActionApproval, verify backup completes cleanly!
    require_approval_mode.store(false, Ordering::SeqCst);
    let aid_parsed: unleash_domain::ActionId = action_id.parse().unwrap();
    let approve_rcpt = admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xD204),
            command_id: CommandId::from_u128(0xD204),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: aid_parsed.as_uuid(),
            expected_revision: Revision::new(action_rev),
            command_type: "ResolveActionApproval".into(),
            payload: json!({
                "action_id": aid_parsed,
                "approval_scope": approval_scope,
                "payload_digest": payload_hash,
                "decision": "approve",
                "reason": "opérateur approuve la sauvegarde GuardPort"
            })
            .as_object()
            .unwrap()
            .clone(),
        })
        .await
        .unwrap();
    assert_eq!(approve_rcpt.state, ReceiptState::Completed);

    let phase2_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let manifest = admin
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xD205),
                query_type: "GetBackupManifest".into(),
                project_id: None,
                payload: json!({ "backup_id": backup_id })
                    .as_object()
                    .unwrap()
                    .clone(),
            })
            .await
            .unwrap();
        if manifest.result["state"] == "completed"
            && manifest.result["action_state"] == "observed_success"
        {
            assert_eq!(manifest.result["lineage_status"], "current");
            assert!(manifest.result["manifest"].is_object());
            break;
        }
        assert!(
            tokio::time::Instant::now() < phase2_deadline,
            "approved backup did not complete: {:?}",
            manifest.result
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    assert_eq!(
        guard_evaluate_calls.load(Ordering::SeqCst),
        2,
        "Phase 2 POST /v1/evaluate obligatoire après ResolveActionApproval avant tout dispatch"
    );
    {
        let bodies = captured_eval_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 2);
        assert!(bodies[0]["approval_resolution"].is_null());
        assert!(
            bodies[1]["approval_resolution"]["previous_evaluation_id"]
                .as_str()
                .is_some()
        );
        assert_eq!(
            bodies[1]["approval_resolution"]["decision"].as_str(),
            Some("approved")
        );
        assert_eq!(
            bodies[1]["approval_resolution"]["approval_digest"].as_str(),
            bodies[0]["intent_digest"].as_str()
        );
    }

    shutdown.notify_waiters();
    drop(admin);
    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn request_backup_guardport_phase2_deny_prevents_dispatch_and_expired_approval_rejected() {
    use rusqlite::{Connection, OpenFlags};
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use unleash_action_broker::{GUARD_PORT_PROTOCOL_VERSION, GuardConstraint};
    use unleash_guard_adapter::wire::{
        GuardEvaluateResponseV1_1, GuardHealthResponse, ReasonEntryV1_1, WireCapabilitiesResponse,
        WireGuardDecision, WireHealthStatus,
    };
    use unleash_guard_adapter::{
        APPROVAL_V1_PROFILE_ID, CONTRACT_VERSION_V1_1, DEFAULT_CONTRACT_VERSION,
    };
    use unleash_testkit::ManualClock;

    #[derive(Clone, Copy)]
    enum Phase2Behavior {
        Deny,
    }

    let phase2_mode = Arc::new(std::sync::Mutex::new(Phase2Behavior::Deny));
    let guard_evaluate_calls = Arc::new(AtomicUsize::new(0));
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let clock_srv = Arc::clone(&clock);
    let shutdown = Arc::new(tokio::sync::Notify::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let guard_addr = listener.local_addr().unwrap();

    let mode_srv = Arc::clone(&phase2_mode);
    let calls_srv = Arc::clone(&guard_evaluate_calls);
    let shut_srv = Arc::clone(&shutdown);
    tokio::spawn(async move {
        let mut seq_counter: u64 = 0;
        loop {
            tokio::select! {
                () = shut_srv.notified() => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break };
                    seq_counter = seq_counter.saturating_add(1);
                    let seq = seq_counter;
                    let _mode_conn = Arc::clone(&mode_srv);
                    let calls_conn = Arc::clone(&calls_srv);
                    let clk_conn = Arc::clone(&clock_srv);
                    tokio::spawn(async move {
                        let mut raw = Vec::new();
                        let mut buf = [0_u8; 4096];
                        let mut header_end = None;
                        let mut content_len = 0_usize;
                        loop {
                            match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await {
                                Ok(Ok(0) | Err(_)) | Err(_) => break,
                                Ok(Ok(n)) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if header_end.is_none()
                                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                                    {
                                        header_end = Some(pos + 4);
                                        let head = String::from_utf8_lossy(&raw[..pos]);
                                        content_len = head
                                            .lines()
                                            .find_map(|line| {
                                                let (k, v) = line.split_once(':')?;
                                                k.eq_ignore_ascii_case("content-length")
                                                    .then(|| v.trim().parse::<usize>().ok())
                                                    .flatten()
                                            })
                                            .unwrap_or(0);
                                    }
                                    if let Some(end) = header_end && raw.len() >= end + content_len {
                                        break;
                                    }
                                }
                            }
                        }
                        let Some(end) = header_end else { return; };
                        let head_str = String::from_utf8_lossy(&raw[..end - 4]);
                        let req_line = head_str.lines().next().unwrap_or("");
                        let mut parts = req_line.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let path = parts.next().unwrap_or("");
                        let body_bytes = &raw[end..(end + content_len).min(raw.len())];
                        let now_ms = clk_conn.utc_ms();

                        let (status, resp_json) = match (method, path) {
                            ("GET", "/v1/capabilities") => {
                                let caps = WireCapabilitiesResponse {
                                    schema_version: String::from(DEFAULT_CONTRACT_VERSION),
                                    protocol_version: String::from(GUARD_PORT_PROTOCOL_VERSION),
                                    contract_versions: vec![
                                        String::from(DEFAULT_CONTRACT_VERSION),
                                        String::from(CONTRACT_VERSION_V1_1),
                                    ],
                                    mapping_profiles: vec![String::from(APPROVAL_V1_PROFILE_ID)],
                                    default_mapping_profile: String::from(APPROVAL_V1_PROFILE_ID),
                                    supports_revocation: true,
                                    supports_suspend_resume: false,
                                    supports_execute_authorized_action: false,
                                    supports_remote_approval: true,
                                    supports_remote_policy_write: false,
                                    supports_policy_summary: true,
                                    supports_audit_reference: true,
                                    supported_obligations: Vec::new(),
                                    supported_effect_classes: vec![
                                        String::from("local_write"),
                                        String::from("process_exec"),
                                    ],
                                    max_timeout_ms: 60_000,
                                    recommended_timeout_ms: 5_000,
                                    checked_at_ms: now_ms,
                                    signature_sha256: None,
                                };
                                ("200 OK", serde_json::to_string(&caps).unwrap())
                            }
                            ("GET", "/v1/health") => {
                                let health = GuardHealthResponse {
                                    schema_version: String::from(DEFAULT_CONTRACT_VERSION),
                                    status: WireHealthStatus::Healthy,
                                    contract_version: String::from(DEFAULT_CONTRACT_VERSION),
                                    policy_version: String::from("1"),
                                    checked_at_ms: now_ms,
                                    signature_sha256: None,
                                };
                                ("200 OK", serde_json::to_string(&health).unwrap())
                            }
                            ("POST", "/v1/evaluate") => {
                                calls_conn.fetch_add(1, Ordering::SeqCst);
                                let req_val: serde_json::Value =
                                    serde_json::from_slice(body_bytes).unwrap();
                                let req_id = req_val["request_id"].as_str().unwrap().to_owned();
                                let intent_digest =
                                    req_val["intent_digest"].as_str().unwrap().to_owned();
                                let auth_eval_id = req_val["authorization_evaluation_id"]
                                    .as_str()
                                    .unwrap()
                                    .to_owned();
                                let is_phase2 = req_val["approval_resolution"].is_object();
                                let guard_eval_id = format!("guard-p2deny-{seq}");
                                if is_phase2 {
                                    let resp = GuardEvaluateResponseV1_1 {
                                        schema_version: String::from(CONTRACT_VERSION_V1_1),
                                        request_id: req_id,
                                        authorization_evaluation_id: auth_eval_id,
                                        decision: WireGuardDecision::Deny,
                                        evaluation_id: guard_eval_id,
                                        policy_version: String::from("1"),
                                        policy_revision: 1,
                                        reason_code: String::from("GUARD_PHASE2_DENY"),
                                        reason_message: String::from("Refus AI-Guard Phase 2"),
                                        reasons: vec![ReasonEntryV1_1 {
                                            code: String::from("GUARD_PHASE2_DENY"),
                                            message: String::from("Refus AI-Guard Phase 2"),
                                            source: String::from("policy"),
                                        }],
                                        expires_at_ms: None,
                                        constraints: Vec::new(),
                                        audit_ref: format!("audit:p2deny:{seq}"),
                                        request_hash: format!("sha256:{}", "a".repeat(64)),
                                        signature_sha256: None,
                                    };
                                    ("200 OK", serde_json::to_string(&resp).unwrap())
                                } else {
                                    let approval_request_id = format!("apr_p2deny_{seq}");
                                    let mut params = BTreeMap::new();
                                    params.insert(
                                        String::from("profile"),
                                        String::from(APPROVAL_V1_PROFILE_ID),
                                    );
                                    params.insert(
                                        String::from("approval_request_id"),
                                        approval_request_id.clone(),
                                    );
                                    params.insert(String::from("approval_digest"), intent_digest);
                                    params.insert(
                                        String::from("evaluation_id"),
                                        guard_eval_id.clone(),
                                    );
                                    params.insert(String::from("tenant_id"), String::from("local"));
                                    params.insert(
                                        String::from("subject_key"),
                                        String::from("uid:test"),
                                    );
                                    params.insert(
                                        String::from("expires_at_ms"),
                                        (now_ms + 30_000).to_string(),
                                    );
                                    let resp = GuardEvaluateResponseV1_1 {
                                        schema_version: String::from(CONTRACT_VERSION_V1_1),
                                        request_id: req_id,
                                        authorization_evaluation_id: auth_eval_id,
                                        decision: WireGuardDecision::RequireApproval,
                                        evaluation_id: guard_eval_id,
                                        policy_version: String::from("1"),
                                        policy_revision: 1,
                                        reason_code: String::from("POLICY_APPROVAL_REQUIRED"),
                                        reason_message: String::from("Approbation requise"),
                                        reasons: vec![ReasonEntryV1_1 {
                                            code: String::from("POLICY_APPROVAL_REQUIRED"),
                                            message: String::from("Approbation requise"),
                                            source: String::from("policy"),
                                        }],
                                        expires_at_ms: Some(now_ms + 30_000),
                                        constraints: vec![GuardConstraint {
                                            constraint_id: approval_request_id,
                                            kind: String::from("unleash.approval_v1.request"),
                                            parameters: params,
                                            contradiction_group: None,
                                            continuous: false,
                                        }],
                                        audit_ref: format!("audit:p2deny:{seq}"),
                                        request_hash: format!("sha256:{}", "a".repeat(64)),
                                        signature_sha256: None,
                                    };
                                    ("200 OK", serde_json::to_string(&resp).unwrap())
                                }
                            }
                            _ => ("404 Not Found", String::from("{}")),
                        };
                        let reply = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_json}",
                            resp_json.len()
                        );
                        let _ = stream.write_all(reply.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            }
        }
    });

    let rdv = local_test_dir("m1-backup-p2deny-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-backup-p2deny-data").unwrap();
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        store_overrides: unleash_daemon::config::StoreOverrides {
            clock: Some(Arc::clone(&clock) as Arc<_>),
            ..unleash_daemon::config::StoreOverrides::default()
        },
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu");
    };

    let mut admin = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "backup-guard-p2deny-test",
    ))
    .await
    .unwrap();
    let auth_gen = admin.hello().authority_generation;

    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xE101),
            command_id: CommandId::from_u128(0xE101),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: json!({
                "config": {
                    "config_id": "default",
                    "guard_mode": "guard_required",
                    "endpoint": format!("http://{guard_addr}"),
                    "transport": "https_tls",
                    "secret_ref_id": null,
                    "evaluate_timeout_ms": 5000,
                    "health_check_interval_s": 30,
                    "decision_cache_max_age_s": 0,
                    "fallback_policy_ref": null,
                    "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                    "reason": "test phase2 deny & expiry"
                }
            })
            .as_object()
            .unwrap()
            .clone(),
        })
        .await
        .unwrap();

    // Cas A : Phase 1 RequireApproval -> ResolveActionApproval(approve) -> Phase 2 Deny => guard_evaluate_calls == 2, dispatch_count == 0
    let backup_deny_id = uuid::Uuid::from_u128(0xE200);
    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xE201),
            command_id: CommandId::from_u128(0xE201),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_deny_id,
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await
        .unwrap();

    let p1_dl = tokio::time::Instant::now() + Duration::from_secs(10);
    let (aid_1, scope_1, hash_1, rev_1) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM backup_requests b JOIN actions a ON a.action_id = b.action_id
                 WHERE b.backup_id = ?1",
                [backup_deny_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(sc), dig, rv)) = row
            && st == "approval_required"
        {
            break (aid, sc, dig, u64::try_from(rv).unwrap());
        }
        assert!(
            tokio::time::Instant::now() < p1_dl,
            "backup_deny not approval_required"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(guard_evaluate_calls.load(Ordering::SeqCst), 1);

    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xE202),
            command_id: CommandId::from_u128(0xE202),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: aid_1.parse::<uuid::Uuid>().unwrap(),
            expected_revision: Revision::new(rev_1),
            command_type: "ResolveActionApproval".into(),
            payload: json!({
                "action_id": aid_1,
                "approval_scope": scope_1,
                "payload_digest": hash_1,
                "decision": "approve",
                "reason": "opérateur approuve, AI-Guard va refuser en Phase 2"
            })
            .as_object()
            .unwrap()
            .clone(),
        })
        .await
        .unwrap();

    let p2_dl = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let m = admin
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xE203),
                query_type: "GetBackupManifest".into(),
                project_id: None,
                payload: json!({ "backup_id": backup_deny_id })
                    .as_object()
                    .unwrap()
                    .clone(),
            })
            .await
            .unwrap();
        if m.result["state"] == "blocked" {
            assert_eq!(m.result["blocked_reason"], "authorization_denied");
            break;
        }
        assert!(
            tokio::time::Instant::now() < p2_dl,
            "Phase 2 Deny doit bloquer la sauvegarde sans dispatch, état={:?}",
            m.result
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(guard_evaluate_calls.load(Ordering::SeqCst), 2);
    {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let dispatches: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM action_dispatches WHERE action_id = ?1",
                [&aid_1],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dispatches, 0, "Phase 2 Deny ne doit jamais dispatcher");
    }

    // Cas B : Phase 1 RequireApproval avec expires_at_ms expiré (`now > expires_at_ms`) => rejeté sans dispatch ni appel Phase 2
    let backup_exp_id = uuid::Uuid::from_u128(0xE300);
    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xE301),
            command_id: CommandId::from_u128(0xE301),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_exp_id,
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await
        .unwrap();

    let exp_dl = tokio::time::Instant::now() + Duration::from_secs(10);
    let (aid_2, scope_2, hash_2, rev_2) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM backup_requests b JOIN actions a ON a.action_id = b.action_id
                 WHERE b.backup_id = ?1",
                [backup_exp_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(sc), dig, rv)) = row
            && st == "approval_required"
        {
            break (aid, sc, dig, u64::try_from(rv).unwrap());
        }
        assert!(tokio::time::Instant::now() < exp_dl);
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(guard_evaluate_calls.load(Ordering::SeqCst), 3);

    // Avancer l'horloge au-delà de expires_at_ms (+30_000 ms) avant ResolveActionApproval(approve)
    clock.advance_ms(60_000);
    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xE302),
            command_id: CommandId::from_u128(0xE302),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: aid_2.parse::<uuid::Uuid>().unwrap(),
            expected_revision: Revision::new(rev_2),
            command_type: "ResolveActionApproval".into(),
            payload: json!({
                "action_id": aid_2,
                "approval_scope": scope_2,
                "payload_digest": hash_2,
                "decision": "approve",
                "reason": "approbation après expiration Phase 1"
            })
            .as_object()
            .unwrap()
            .clone(),
        })
        .await
        .unwrap();

    let exp_p2_dl = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let m = admin
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xE303),
                query_type: "GetBackupManifest".into(),
                project_id: None,
                payload: json!({ "backup_id": backup_exp_id })
                    .as_object()
                    .unwrap()
                    .clone(),
            })
            .await
            .unwrap();
        if m.result["state"] == "blocked" {
            assert_eq!(m.result["blocked_reason"], "authorization_denied");
            break;
        }
        assert!(
            tokio::time::Instant::now() < exp_p2_dl,
            "Approbation expirée doit bloquer sans dispatch, état={:?}",
            m.result
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        guard_evaluate_calls.load(Ordering::SeqCst),
        3,
        "L'approbation expirée doit être refusée localement avant tout appel Phase 2"
    );
    {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let dispatches: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM action_dispatches WHERE action_id = ?1",
                [&aid_2],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            dispatches, 0,
            "Approbation expirée ne doit jamais dispatcher"
        );
    }

    shutdown.notify_waiters();
    drop(admin);
    handle.shutdown_graceful("test").await.unwrap();
}

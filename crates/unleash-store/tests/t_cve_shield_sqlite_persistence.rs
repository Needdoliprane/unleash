// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-store` core `SQLite` persistence & transaction engine (`M296 Phase 1`).
//!
//! Exercises `SQLite` WAL integrity, schema tamper, `application_id` and version rejection, atomic command
//! idempotency conflicts, lease fencing (`INV-007`), and backup/restore tamper detection without
//! any external database server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use rusqlite::Connection;
use serde_json::{Map, json};
use unleash_domain::{ActorId, CommandId, DaemonEpoch, Fence, ProjectId, RequestId, Revision};
use unleash_protocol::{CommandEnvelope, ProtocolVersion, ReceiptState};
use unleash_store::{
    AcquireLeaseRequest, AggregateKind, BackupRetentionTier, CommandMutation, CommitCommandRequest,
    CommitOutcome, FenceAssertion, PrepareBackupRequest, StoreConfig, StoreError, StoreOpenStage,
    UnleashStore,
};
use unleash_testkit::local_test_dir;

#[test]
fn cve_shield_sqlite_schema_tamper_and_application_id_fail_closed() {
    let dir = local_test_dir("cve-shield-schema-tamper").expect("tempdir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    let store = UnleashStore::open(cfg.clone()).expect("open fresh store");
    let state = store.daemon_state().expect("daemon_state");
    assert_eq!(state.daemon_epoch, DaemonEpoch::INITIAL);
    store.shutdown().expect("shutdown");

    // 1. Tamper application_id -> must fail in ReadOnlyPreflight with SqliteSchemaMismatch
    {
        let conn = Connection::open(&cfg.db_path).expect("open raw sqlite");
        conn.pragma_update(None, "application_id", 0x1234_5678_i64)
            .expect("tamper app id");
    }
    let err = UnleashStore::open_classified(cfg.clone()).expect_err("wrong app_id must fail");
    assert_eq!(err.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(err.error, StoreError::SqliteSchemaMismatch(_)));

    // 2. Restore application_id, tamper daemon_state.schema_version -> SqliteSchemaMismatch
    {
        let conn = Connection::open(&cfg.db_path).expect("open raw sqlite");
        conn.pragma_update(None, "application_id", 0x554e_4c53_i64)
            .expect("restore app id");
        conn.execute(
            "UPDATE daemon_state SET schema_version = 999 WHERE singleton = 1",
            [],
        )
        .expect("tamper daemon_state schema_version");
    }
    let err2 =
        UnleashStore::open_classified(cfg.clone()).expect_err("mismatched daemon_state version");
    assert_eq!(err2.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(err2.error, StoreError::SqliteSchemaMismatch(_)));

    // 3. Tamper user_version to unsupported future schema -> UnsupportedSchemaVersion
    {
        let conn = Connection::open(&cfg.db_path).expect("open raw sqlite");
        conn.pragma_update(None, "user_version", 999_i64)
            .expect("tamper user_version");
    }
    let err3 = UnleashStore::open_classified(cfg).expect_err("unsupported schema version");
    assert_eq!(err3.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(
        err3.error,
        StoreError::UnsupportedSchemaVersion { .. }
    ));
}

#[test]
fn cve_shield_sqlite_idempotency_conflict_lease_fencing_and_backup_tamper() {
    let dir = local_test_dir("cve-shield-tx-security").expect("tempdir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    let store = UnleashStore::open(cfg.clone()).expect("open store");
    store
        .register_principal("p-sec", "user", "uid:sec-tester")
        .expect("register principal");

    let authority = store.active_authority_generation().expect("authority");
    let cmd_id = CommandId::from_u128(0xC0DE_0001);
    let project_id = ProjectId::from_u128(0xA000_0001);

    let make_req = |name: &str| CommitCommandRequest {
        actor_id: ActorId::new("uid:sec-tester").expect("actor"),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x0001_0001),
            command_id: cmd_id,
            authority_generation: authority,
            actor_ref: Some(String::from("uid:sec-tester")),
            project_id: Some(project_id),
            aggregate_id: project_id.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("CreateProject"),
            payload: serde_json::from_value::<Map<String, serde_json::Value>>(
                json!({ "name": name }),
            )
            .expect("map"),
        },
        target_aggregate: AggregateKind::Project,
        operation_id: None,
        receipt_state: ReceiptState::Accepted,
        result_ref: Some(String::from("proj:1")),
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::CreateProject {
            project_id,
            name: name.to_owned(),
            weight: 1,
        },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    };

    // 1. First commit succeeds
    let first = store
        .commit_command(make_req("alpha"))
        .expect("first commit");
    assert!(matches!(first, CommitOutcome::Committed(_)));

    // 2. Identical replay returns IdempotentReplay
    let replay = store
        .commit_command(make_req("alpha"))
        .expect("idempotent replay");
    assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));

    // 3. Same command_id with mutated payload MUST fail closed with IdempotencyConflict
    let conflict = store
        .commit_command(make_req("beta-tampered"))
        .expect_err("payload mutation on same command_id must conflict");
    assert!(matches!(conflict, StoreError::IdempotencyConflict { .. }));

    // 4. Monotone lease fencing: acquiring a new fence invalidates stale fence assertion
    let lease_1 = store
        .acquire_lease(AcquireLeaseRequest {
            resource_kind: String::from("worktree"),
            resource_key: String::from("wt-cve-1"),
            owner_type: String::from("worker"),
            owner_id: String::from("worker-1"),
            ttl_ms: 60_000,
        })
        .expect("acquire lease 1");
    assert_eq!(lease_1.fence, Fence::new(1));
    store.release_lease(lease_1.lease_id).expect("release 1");

    let lease_2 = store
        .acquire_lease(AcquireLeaseRequest {
            resource_kind: String::from("worktree"),
            resource_key: String::from("wt-cve-1"),
            owner_type: String::from("worker"),
            owner_id: String::from("worker-2"),
            ttl_ms: 60_000,
        })
        .expect("acquire lease 2");
    assert_eq!(lease_2.fence, Fence::new(2));

    let stale_err = store
        .validate_lease_fence(&FenceAssertion {
            lease_id: lease_1.lease_id,
            authority_generation: authority,
            daemon_epoch: lease_1.daemon_epoch,
            fence: lease_1.fence,
            owner_id: String::from("worker-1"),
        })
        .expect_err("stale lease fence must fail closed");
    assert!(matches!(stale_err, StoreError::StaleFence { .. }));

    // 5. Backup creation + validation + SQLite file tamper detection
    let backup_dir = dir.path().join("backup-cve-shield");
    let _manifest = store
        .prepare_backup(PrepareBackupRequest {
            destination_dir: backup_dir.clone(),
            retention_tier: BackupRetentionTier::Manual,
            coverage: String::from("db_and_objects"),
        })
        .expect("prepare backup");
    store.shutdown().expect("shutdown");

    let valid = UnleashStore::validate_backup(&backup_dir, &cfg).expect("validate clean backup");
    assert!(valid.integrity_check_ok);
    assert_eq!(valid.foreign_key_violations, 0);

    // Tamper any SQLite snapshot file in backup_dir -> validate_backup MUST fail closed
    let sqlite_file = std::fs::read_dir(&backup_dir)
        .expect("read backup_dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "sqlite" || e == "db"))
        .expect("backup sqlite file present");
    let mut raw = std::fs::read(&sqlite_file).expect("read backup db");
    if let Some(last) = raw.last_mut() {
        *last ^= 0xFF;
    }
    std::fs::write(&sqlite_file, &raw).expect("tamper backup db");
    assert!(
        UnleashStore::validate_backup(&backup_dir, &cfg).is_err(),
        "tampered SQLite backup MUST fail validation"
    );
}

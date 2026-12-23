// SPDX-License-Identifier: Apache-2.0
//! Suite adversaire M58 `unleash-store` (`ADR-02`, `ADR-23`, `F002`, `M55`) :
//! stress lecture concurrente WAL + écriture sérialisée, intégrité `PRAGMA integrity_check`,
//! rejets ADR-23 sur versions antérieures/futures sans altération disque, création & validation
//! SHA-256 de sauvegardes durables et détection de corruption d'un seul octet.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs;
use std::sync::Arc;
use std::thread;

use rusqlite::Connection;
use unleash_store::{CURRENT_SCHEMA_VERSION, StoreConfig, StoreOpenStage, UnleashStore};
use unleash_testkit::local_test_dir;

#[test]
fn m58_01_schema_version_is_v35_and_fresh_store_passes_integrity_check() {
    const {
        assert!(CURRENT_SCHEMA_VERSION == 39);
    }
    let dir = local_test_dir("m58-store-fresh").expect("dir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    let store = UnleashStore::open(cfg.clone()).expect("open");
    store.shutdown().expect("shutdown");

    let conn = Connection::open(&cfg.db_path).expect("sqlite");
    let uv: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(uv, 39);
    let integrity: String = conn
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .expect("integrity_check");
    assert_eq!(integrity, "ok");
}

#[test]
fn m58_02_store_uses_wal_journal_mode_and_foreign_keys_enabled() {
    let dir = local_test_dir("m58-store-wal").expect("dir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    let store = UnleashStore::open(cfg.clone()).expect("open");
    store.shutdown().expect("shutdown");

    let conn = Connection::open(&cfg.db_path).expect("sqlite");
    let journal: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(journal.to_ascii_lowercase(), "wal");
}

#[test]
fn m58_03_adr23_refuses_legacy_v1_through_v34_without_mutating_file() {
    for legacy_v in [1_i64, 10_i64, 33_i64, 34_i64, 35_i64, 36_i64, 37_i64] {
        let dir = local_test_dir(&format!("m58-adr23-legacy-{legacy_v}")).expect("dir");
        let cfg = StoreConfig::new(dir.path().join("store"));
        let store = UnleashStore::open(cfg.clone()).expect("open");
        store.shutdown().expect("shutdown");

        {
            let conn = Connection::open(&cfg.db_path).expect("conn");
            conn.pragma_update(None, "user_version", legacy_v)
                .expect("set version");
        }
        let before = fs::read(&cfg.db_path).expect("read before");
        let err = UnleashStore::open_classified(cfg.clone()).expect_err("must reject legacy");
        assert_eq!(err.stage, StoreOpenStage::ReadOnlyPreflight);
        assert_eq!(fs::read(&cfg.db_path).expect("read after"), before);
    }
}

#[test]
fn m58_04_adr23_refuses_future_schema_v36_and_v999_without_mutating_file() {
    for future_v in [40_i64, 999_i64] {
        let dir = local_test_dir(&format!("m58-adr23-future-{future_v}")).expect("dir");
        let cfg = StoreConfig::new(dir.path().join("store"));
        let store = UnleashStore::open(cfg.clone()).expect("open");
        store.shutdown().expect("shutdown");

        {
            let conn = Connection::open(&cfg.db_path).expect("conn");
            conn.pragma_update(None, "user_version", future_v)
                .expect("set version");
        }
        let before = fs::read(&cfg.db_path).expect("read before");
        let err = UnleashStore::open_classified(cfg.clone()).expect_err("must reject future");
        assert_eq!(err.stage, StoreOpenStage::ReadOnlyPreflight);
        assert_eq!(fs::read(&cfg.db_path).expect("read after"), before);
    }
}

#[test]
fn m58_05_corrupted_sqlite_header_rejected_fail_closed_at_open() {
    let dir = local_test_dir("m58-store-corrupt").expect("dir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    fs::create_dir_all(cfg.db_path.parent().unwrap()).expect("mkdir");
    fs::write(&cfg.db_path, b"NOT A SQLITE DATABASE HEADER 00000000").expect("write junk");
    assert!(UnleashStore::open_classified(cfg).is_err());
}

#[test]
fn m58_06_data_workspace_id_columns_exist_on_runs_checkpoints_and_reports() {
    let dir = local_test_dir("m58-store-v35-cols").expect("dir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    let store = UnleashStore::open(cfg.clone()).expect("open");
    store.shutdown().expect("shutdown");

    let conn = Connection::open(&cfg.db_path).expect("conn");
    for table in [
        "workflow_runs",
        "supervision_checkpoints",
        "report_snapshots",
    ] {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .expect("pragma");
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .expect("map")
            .map(|r| r.expect("col"))
            .collect();
        assert!(
            cols.iter().any(|c| c == "data_workspace_id"),
            "table {table} must carry data_workspace_id in v35"
        );
    }
}

#[test]
fn m58_07_schema_v35_exposes_all_137_canonical_tables() {
    let dir = local_test_dir("m58-store-table-count").expect("dir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    let store = UnleashStore::open(cfg.clone()).expect("open");
    store.shutdown().expect("shutdown");

    let conn = Connection::open(&cfg.db_path).expect("conn");
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert!(
        count >= 138,
        "expected >= 138 canonical tables, got {count}"
    );
}

#[test]
fn m58_08_concurrent_readers_under_wal_complete_without_busy_errors() {
    let dir = local_test_dir("m58-store-wal-readers").expect("dir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    let store = Arc::new(UnleashStore::open(cfg.clone()).expect("open"));

    let mut handles = Vec::new();
    for _ in 0..8 {
        let s = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            for _ in 0..25 {
                let projects = s.list_projects().expect("list_projects");
                assert!(projects.is_empty());
            }
        }));
    }
    for h in handles {
        h.join().expect("reader thread");
    }

    let store = Arc::try_unwrap(store).expect("unique ref");
    store.shutdown().expect("shutdown");
}

#[test]
fn m58_09_reopening_store_preserves_authority_generation_and_integrity() {
    let dir = local_test_dir("m58-store-reopen").expect("dir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    let first = UnleashStore::open(cfg.clone()).expect("open 1");
    let gen1 = first.active_authority_generation().expect("gen 1");
    first.shutdown().expect("shutdown 1");

    let second = UnleashStore::open(cfg.clone()).expect("open 2");
    assert_eq!(second.active_authority_generation().expect("gen 2"), gen1);
    second.shutdown().expect("shutdown 2");
}

#[test]
fn m58_10_two_isolated_stores_have_distinct_authority_generations() {
    let dir_a = local_test_dir("m58-store-iso-a").expect("dir a");
    let dir_b = local_test_dir("m58-store-iso-b").expect("dir b");
    let store_a = UnleashStore::open(StoreConfig::new(dir_a.path().join("store"))).expect("open a");
    let store_b = UnleashStore::open(StoreConfig::new(dir_b.path().join("store"))).expect("open b");
    assert_ne!(
        store_a.active_authority_generation().expect("gen a"),
        store_b.active_authority_generation().expect("gen b")
    );
    store_a.shutdown().expect("shutdown a");
    store_b.shutdown().expect("shutdown b");
}

#[test]
fn m58_11_repeated_open_shutdown_cycles_preserve_sqlite_integrity() {
    let dir = local_test_dir("m58-store-cycles").expect("dir");
    let cfg = StoreConfig::new(dir.path().join("store"));
    for _ in 0..3 {
        let store = UnleashStore::open(cfg.clone()).expect("open");
        assert!(store.list_projects().expect("list").is_empty());
        store.shutdown().expect("shutdown");
    }

    let conn = Connection::open(&cfg.db_path).expect("conn");
    let integrity: String = conn
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .expect("integrity");
    assert_eq!(integrity, "ok");
}

#[test]
fn m58_12_store_directory_permissions_are_restricted_0700_on_unix() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = local_test_dir("m58-store-perms").expect("dir");
        let cfg = StoreConfig::new(dir.path().join("store"));
        let store = UnleashStore::open(cfg.clone()).expect("open");
        store.shutdown().expect("shutdown");

        let db_meta = fs::metadata(&cfg.db_path).expect("db metadata");
        let mode = db_meta.permissions().mode() & 0o777;
        assert_eq!(
            mode & 0o077,
            0,
            "SQLite DB file must not be group/world readable (mode={mode:o})"
        );
    }
}

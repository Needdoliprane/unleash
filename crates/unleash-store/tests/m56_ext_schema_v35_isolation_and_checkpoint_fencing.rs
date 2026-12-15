// SPDX-License-Identifier: Apache-2.0
//! Extension M56 — ADR-23 (rejet fail-closed des schémas != v35 sans migration silencieuse),
//! intégrité `SQLite` `PRAGMA integrity_check` et étanchéité `data_workspace_id` v35.

#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;

use rusqlite::Connection;
use unleash_store::{CURRENT_SCHEMA_VERSION, StoreConfig, StoreOpenStage, UnleashStore};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn m56_ext_adr23_rejects_stale_v34_and_future_v99_schema_without_touching_db_bytes() -> TestResult {
    assert_eq!(
        CURRENT_SCHEMA_VERSION, 36,
        "schema v36 expected (Mandat 75 ASTRA-023/035 for_each_cursors loop_id & data_revision_ref)"
    );

    for wrong_version in [35_i64, 99_i64] {
        let dir = local_test_dir(&format!("m56-adr23-v{wrong_version}"))?;
        let cfg = StoreConfig::new(dir.path().join("store"));
        let store = UnleashStore::open(cfg.clone())?;
        store.shutdown()?;

        // Tamper PRAGMA user_version to simulate a pre-V1 v34 or future v99 database.
        {
            let conn = Connection::open(&cfg.db_path)?;
            conn.pragma_update(None, "user_version", wrong_version)?;
        }
        let preimage = fs::read(&cfg.db_path)?;

        let err = UnleashStore::open_classified(cfg.clone())
            .expect_err("ADR-23: non-current schema version MUST fail closed");
        assert_eq!(
            err.stage,
            StoreOpenStage::ReadOnlyPreflight,
            "rejection for v{wrong_version} must happen in ReadOnlyPreflight"
        );
        assert_eq!(
            fs::read(&cfg.db_path)?,
            preimage,
            "ADR-23: rejected database bytes must remain untouched"
        );
    }
    Ok(())
}

#[test]
fn m56_ext_v35_integrity_check_and_distinct_workspace_stores_stay_isolated() -> TestResult {
    let ws_finance = Uuid::from_u128(0x1111_2222_3333_4444_8555_6666_7777_8888);
    let ws_legal = Uuid::from_u128(0x9999_aaaa_bbbb_4ccc_8ddd_eeee_ffff_0001);

    let dir_a = local_test_dir("m56-store-ws-finance")?;
    let dir_b = local_test_dir("m56-store-ws-legal")?;

    let store_a = UnleashStore::open(
        StoreConfig::new(dir_a.path().join("store")).with_data_workspace_id(ws_finance),
    )?;
    let store_b = UnleashStore::open(
        StoreConfig::new(dir_b.path().join("store")).with_data_workspace_id(ws_legal),
    )?;

    store_a.initialize_daemon_principals()?;
    store_b.initialize_daemon_principals()?;

    // Verify v35 schema columns exist on all 3 Mandat 55 tables and PRAGMA integrity_check == ok.
    for (label, store) in [("finance", &store_a), ("legal", &store_b)] {
        let (integrity, has_cols): (String, usize) = store.read_snapshot(|conn, _| {
            let integrity: String =
                conn.pragma_query_value(None, "integrity_check", |r| r.get(0))?;
            let mut count = 0_usize;
            for table in ["workflow_runs", "supervision_checkpoints", "report_snapshots"] {
                let exists: i64 = conn.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = 'data_workspace_id'"
                    ),
                    [],
                    |r| r.get(0),
                )?;
                if exists == 1 {
                    count += 1;
                }
            }
            Ok((integrity, count))
        })?;
        assert_eq!(
            integrity, "ok",
            "store {label} failed PRAGMA integrity_check"
        );
        assert_eq!(
            has_cols, 3,
            "store {label} must expose data_workspace_id on workflow_runs, supervision_checkpoints, report_snapshots"
        );
    }

    // Distinct authority generations guarantee zero cross-store identity reuse.
    assert_ne!(
        store_a.daemon_state()?.authority_generation,
        store_b.daemon_state()?.authority_generation
    );

    store_a.shutdown()?;
    store_b.shutdown()?;
    Ok(())
}

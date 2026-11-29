//! T-F002-005 / REQ-PERSIST-005 — création et réouverture du catalogue courant.

use std::fs;

use rusqlite::Connection;
use unleash_store::{CURRENT_SCHEMA_VERSION, StoreConfig, StoreOpenStage, UnleashStore};
use unleash_testkit::local_test_dir;

#[test]
fn t_f002_005_creates_current_catalogue_and_reopens_the_same_authority()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = local_test_dir("f002-current-catalogue")?;
    let config = StoreConfig::new(directory.path().join("store"));
    let store = UnleashStore::open(config.clone())?;
    let identity = store.daemon_state()?;
    assert_eq!(identity.schema_version, CURRENT_SCHEMA_VERSION);
    let (application_id, has_migration_ledger): (i64, bool) = store.read_snapshot(|db, _| {
        let application_id = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let has_migration_ledger = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'schema_migrations')",
            [],
            |row| row.get(0),
        )?;
        Ok((application_id, has_migration_ledger))
    })?;
    assert_eq!((application_id, has_migration_ledger), (0x554e_4c53, false));
    store.register_principal("fixture-user", "user", "uid:fixture-actor")?;
    store.shutdown()?;

    let reopened = UnleashStore::open(config)?;
    assert_eq!(reopened.daemon_state()?, identity);
    let actor: String = reopened.read_snapshot(|db, _| {
        Ok(db.query_row(
            "SELECT actor_id FROM principals WHERE principal_id = 'fixture-user'",
            [],
            |row| row.get(0),
        )?)
    })?;
    assert_eq!(actor, "uid:fixture-actor");
    reopened.shutdown()?;
    Ok(())
}

#[test]
fn t_f002_005_refuses_a_different_catalogue_before_writing()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = local_test_dir("f002-divergent-catalogue")?;
    let config = StoreConfig::new(directory.path());
    UnleashStore::open(config.clone())?.shutdown()?;
    {
        let database = Connection::open(&config.db_path)?;
        database.execute_batch("CREATE TABLE fixture_drift (id INTEGER PRIMARY KEY) STRICT;")?;
    }
    let preimage = fs::read(&config.db_path)?;

    let failure = UnleashStore::open_classified(config.clone())
        .expect_err("the current format marker does not authorize a different catalogue");

    assert_eq!(failure.stage, StoreOpenStage::ReadOnlyPreflight);
    assert_eq!(fs::read(&config.db_path)?, preimage);
    Ok(())
}

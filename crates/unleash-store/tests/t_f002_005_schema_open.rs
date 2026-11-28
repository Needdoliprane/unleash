//! REQ-PERSIST-005 : un schéma incompatible est refusé à l'ouverture.

use std::fs;
use std::sync::Arc;

use rusqlite::{Connection, OpenFlags};
use unleash_store::{
    CURRENT_SCHEMA_VERSION, CutpointObserver, StoreConfig, StoreCutpoint, StoreError,
    StoreOpenStage, UnleashStore,
};
use unleash_testkit::local_test_dir;

#[test]
fn t_f002_005_refuses_unversioned_nonempty_database_without_writes() {
    let directory = local_test_dir("f002-005-unversioned").unwrap();
    let config = StoreConfig::new(directory.path());
    {
        let connection = Connection::open(&config.db_path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE sentinel (value TEXT NOT NULL) STRICT;
                 INSERT INTO sentinel VALUES ('fixture intacte');",
            )
            .unwrap();
    }
    let bytes = fs::read(&config.db_path).unwrap();

    let failure = UnleashStore::open_classified(config.clone()).unwrap_err();

    assert_eq!(failure.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(
        failure.error,
        StoreError::UnsupportedSchemaVersion { found: 0, .. }
    ));
    assert_eq!(fs::read(&config.db_path).unwrap(), bytes);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);

    let read_only =
        Connection::open_with_flags(&config.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let version: i64 = read_only
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    let value: String = read_only
        .query_row("SELECT value FROM sentinel", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 0);
    assert_eq!(value, "fixture intacte");
}

#[test]
fn t_f002_005_initializes_and_reopens_current_schema() {
    let directory = local_test_dir("f002-005-current-schema").unwrap();
    let config = StoreConfig::new(directory.path().join("store"));
    let store = UnleashStore::open(config.clone()).unwrap();
    let identity = store.daemon_state().unwrap();
    assert_eq!(identity.schema_version, CURRENT_SCHEMA_VERSION);
    let (source, observation): (i64, i64) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT source.revision, observation.revision
                   FROM admission_source_clock source, admission_observation_clock observation
                  WHERE source.singleton = 1 AND observation.singleton = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    // L’insertion du singleton de l’autorité avance la source d’admission.
    assert_eq!((source, observation), (1, 0));
    store
        .register_principal("fixture-user", "user", "uid:fixture-actor")
        .unwrap();
    store.shutdown().unwrap();

    let reopened = UnleashStore::open_classified(config).unwrap();
    assert_eq!(reopened.daemon_state().unwrap(), identity);
    let actor: String = reopened
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT actor_id FROM principals WHERE principal_id = 'fixture-user'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(actor, "uid:fixture-actor");
    reopened.shutdown().unwrap();
}

#[test]
fn t_f002_005_refuses_a_changed_catalogue_with_current_marker() {
    let directory = local_test_dir("f002-005-different-catalogue").unwrap();
    let config = StoreConfig::new(directory.path());
    UnleashStore::open(config.clone())
        .unwrap()
        .shutdown()
        .unwrap();
    {
        let connection = Connection::open(&config.db_path).unwrap();
        connection
            .execute_batch("CREATE TABLE another_table (id INTEGER PRIMARY KEY) STRICT;")
            .unwrap();
    }
    let bytes = fs::read(&config.db_path).unwrap();
    let entry_count = fs::read_dir(directory.path()).unwrap().count();

    let failure = UnleashStore::open_classified(config.clone()).unwrap_err();

    assert_eq!(failure.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(failure.error, StoreError::SqliteSchemaMismatch(_)));
    assert_eq!(fs::read(&config.db_path).unwrap(), bytes);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), entry_count);
}

struct InterruptInitialization;

impl CutpointObserver for InterruptInitialization {
    fn hit(&self, cutpoint: StoreCutpoint) -> Result<(), StoreError> {
        if cutpoint == StoreCutpoint::C11MigrationInProgress {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C11".to_owned(),
                message: "interruption synthétique de l’initialisation".to_owned(),
            });
        }
        Ok(())
    }
}

#[test]
fn t_f002_005_rolls_back_an_interrupted_initialization() {
    let directory = local_test_dir("f002-005-init-cut").unwrap();
    let config = StoreConfig::new(directory.path());
    let mut interrupted = config.clone();
    interrupted.cutpoints = Arc::new(InterruptInitialization);

    let failure = UnleashStore::open_classified(interrupted).unwrap_err();

    assert_eq!(failure.stage, StoreOpenStage::AfterPreflight);
    assert!(matches!(failure.error, StoreError::CutpointInjected { .. }));
    {
        let connection =
            Connection::open_with_flags(&config.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let application: i64 = connection
            .pragma_query_value(None, "application_id", |row| row.get(0))
            .unwrap();
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM sqlite_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!((version, application, count), (0, 0, 0));
    }

    UnleashStore::open(config).unwrap().shutdown().unwrap();
}

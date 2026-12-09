// SPDX-License-Identifier: Apache-2.0
//! T-F002-005 / REQ-PERSIST-005 — création et réouverture du catalogue courant.
//! REQ-PERSIST-005 : un schéma incompatible est refusé à l'ouverture.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};
use unleash_domain::Revision;
use unleash_store::{
    CURRENT_SCHEMA_VERSION, CutpointObserver, ExecutionPoolSettings, RetentionPolicySettings,
    SettingsScopeKind, StoreConfig, StoreCutpoint, StoreError, StoreOpenStage, UnleashStore,
    WriteCriticality,
};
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
    let (source, observation): (i64, i64) = store.read_snapshot(|db, _| {
        Ok(db.query_row(
            "SELECT source.revision, observation.revision
               FROM admission_source_clock source, admission_observation_clock observation
              WHERE source.singleton = 1 AND observation.singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })?;
    assert_eq!((source, observation), (1, 0));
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
fn t_f002_005_settings_metadata_does_not_grant_model_authority()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = local_test_dir("f002-005-settings-model-metadata")?;
    let config = StoreConfig::new(directory.path());
    let store = UnleashStore::open(config.clone())?;
    let metadata = r#"{"model_policy_versions":[{"policy_id":"fixture-metadata"}]}"#;
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO settings (scope_kind, scope_id, revision, execution_pool_json,
                     retention_policy_json, extra_typed_json, updated_at_ms, updated_by_actor)
                 VALUES ('user', 'default', 7, ?1, ?2, ?3, ?4, 'fixture')",
            rusqlite::params![
                serde_json::to_string(&ExecutionPoolSettings::default())?,
                serde_json::to_string(&RetentionPolicySettings::default())?,
                metadata,
                now.as_i64(),
            ],
        )?;
        Ok(())
    })?;
    let before = store.read_settings(SettingsScopeKind::User, "default")?;
    assert_eq!(before.revision, Revision::new(7));
    assert_eq!(
        before.extra_typed,
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(metadata)?
    );
    store.shutdown()?;

    let reopened = UnleashStore::open(config)?;
    let after = reopened.read_settings(SettingsScopeKind::User, "default")?;
    assert_eq!(after, before);
    assert!(after.model_selection_bindings.is_empty());
    let history: String = reopened.read_snapshot(|db, _| {
        Ok(db.query_row(
            "SELECT model_policy_history_json FROM settings
             WHERE scope_kind = 'user' AND scope_id = 'default'",
            [],
            |row| row.get(0),
        )?)
    })?;
    assert_eq!(history, "[]");
    reopened.shutdown()?;
    Ok(())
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
    let entries = directory_entries(directory.path()).unwrap();
    let wal = sidecar(&config.db_path, "-wal");
    assert!(!wal.try_exists().unwrap());

    let failure = UnleashStore::open_classified(config.clone()).unwrap_err();

    assert_eq!(failure.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(failure.error, StoreError::SqliteSchemaMismatch(_)));
    assert_eq!(fs::read(&config.db_path).unwrap(), bytes);
    if wal.try_exists().unwrap() {
        assert!(fs::read(wal).unwrap().is_empty());
    }
    assert_only_native_sidecars_added(&config, entries).unwrap();
}

#[test]
fn t_f002_005_rejects_catalogue_changes_committed_only_to_the_wal() {
    let directory = local_test_dir("f002-005-uncheckpointed-wal").unwrap();
    let source = StoreConfig::new(directory.path().join("source"));
    UnleashStore::open(source.clone())
        .unwrap()
        .shutdown()
        .unwrap();
    let db_bytes = fs::read(&source.db_path).unwrap();
    {
        let connection = Connection::open(&source.db_path).unwrap();
        assert!(
            connection
                .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
                .unwrap()
        );
        connection
            .execute_batch(
                "PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE wal_only_table (id INTEGER PRIMARY KEY) STRICT;",
            )
            .unwrap();
    }
    assert_eq!(fs::read(&source.db_path).unwrap(), db_bytes);
    let wal_bytes = fs::read(sidecar(&source.db_path, "-wal")).unwrap();
    assert!(!wal_bytes.is_empty());

    // Un instantané de fixture conserve le WAL durable et omet son index transitoire.
    let config = StoreConfig::new(directory.path().join("restart"));
    fs::create_dir(&config.data_root).unwrap();
    let wal = sidecar(&config.db_path, "-wal");
    fs::write(&config.db_path, &db_bytes).unwrap();
    fs::write(&wal, &wal_bytes).unwrap();
    let entries = directory_entries(&config.data_root).unwrap();

    let failure = UnleashStore::open_classified(config.clone()).unwrap_err();

    assert_eq!(failure.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(failure.error, StoreError::SqliteSchemaMismatch(_)));
    assert_eq!(fs::read(&config.db_path).unwrap(), db_bytes);
    assert_eq!(fs::read(wal).unwrap(), wal_bytes);
    assert_only_native_sidecars_added(&config, entries).unwrap();
}

fn directory_entries(path: &Path) -> std::io::Result<BTreeSet<PathBuf>> {
    fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect()
}

fn sidecar(db_path: &Path, suffix: &str) -> PathBuf {
    let mut name = db_path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn assert_only_native_sidecars_added(
    config: &StoreConfig,
    mut expected: BTreeSet<PathBuf>,
) -> std::io::Result<()> {
    for suffix in ["-wal", "-shm"] {
        let path = sidecar(&config.db_path, suffix);
        if path.try_exists()? {
            assert!(fs::symlink_metadata(&path)?.is_file());
            expected.insert(path);
        }
    }
    assert_eq!(directory_entries(&config.data_root)?, expected);
    Ok(())
}

struct InterruptInitialization;

impl CutpointObserver for InterruptInitialization {
    fn hit(&self, cutpoint: StoreCutpoint) -> Result<(), StoreError> {
        if cutpoint == StoreCutpoint::C11SchemaBeforeCommit {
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

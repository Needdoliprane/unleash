//! REQ-PERSIST-005 : un schéma incompatible est refusé à l'ouverture.

use std::fs;

use rusqlite::{Connection, OpenFlags};
use unleash_store::{StoreConfig, StoreError, StoreOpenStage, UnleashStore};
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

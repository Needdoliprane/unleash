// T-F002-005 / AC-F002-005 / REQ-PERSIST-005
//! Migrations versionnées, checksums, refus binaire ancien et sauvegarde préalable.

use std::sync::Arc;
use std::time::Duration;

use unleash_domain::Sha256Digest;
use unleash_store::{
    BackupRetentionTier, CutpointObserver, ExecutionPoolSettings, MonotonicClockPort,
    PrepareBackupRequest, RetentionPolicySettings, SettingsScopeKind, StoreConfig, StoreCutpoint,
    StoreError, StoreOpenStage, UnleashStore, WriteCriticality,
};
use unleash_testkit::{
    Cutpoint, CutpointAction, CutpointController, DeterministicIdGenerator, ManualClock,
    local_test_dir,
};

struct ClockAdapter(Arc<ManualClock>);
impl MonotonicClockPort for ClockAdapter {
    fn monotonic_now(&self) -> Duration {
        self.0.monotonic_now()
    }
}

struct CutpointAdapter(CutpointController);
impl CutpointObserver for CutpointAdapter {
    fn hit(&self, cutpoint: StoreCutpoint) -> Result<(), StoreError> {
        if matches!(cutpoint, StoreCutpoint::C11MigrationInProgress) {
            self.0
                .hit(Cutpoint::C11)
                .map_err(|e| StoreError::CutpointInjected {
                    cutpoint: "C11".to_owned(),
                    message: e.to_string(),
                })?;
        }
        Ok(())
    }
}

#[test]
fn test_t_f002_005_migration_interrupt_older_binary_checksum_and_backup_gate() {
    // 1. Interrompre la migration V001 via C11 (hit 1)
    let dir_v1 = local_test_dir("f002-005-v1").unwrap();
    let ctrl1 = CutpointController::new();
    ctrl1
        .set_action_on_hit(Cutpoint::C11, 1, CutpointAction::Fail("abort-v1"))
        .unwrap();
    let mut cfg1 = StoreConfig::new(dir_v1.path());
    cfg1.cutpoints = Arc::new(CutpointAdapter(ctrl1));
    assert!(UnleashStore::open(cfg1).is_err());

    // 2. Simuler une migration V002 interrompue (state = 'applying') -> refus à l'ouverture ordinaire
    let dir_v2 = local_test_dir("f002-005-v2").unwrap();
    let clock = Arc::new(ManualClock::default());
    let ids = Arc::new(DeterministicIdGenerator::new(0xF002_0005));
    let mut cfg_base = StoreConfig::new(dir_v2.path());
    cfg_base.clock = clock.clone();
    cfg_base.monotonic_clock = Arc::new(ClockAdapter(Arc::clone(&clock)));
    cfg_base.id_generator = ids.clone();

    // Ouvrir d'abord à version 1 seulement
    cfg_base.max_supported_schema_version = 1;
    let store_v1 = UnleashStore::open(cfg_base.clone()).unwrap();

    // Tenter une migration v1 -> v2 SANS sauvegarde vérifiée préalable -> refus MigrationBackupRequired
    store_v1.shutdown().unwrap();
    let mut cfg_v2_no_backup = cfg_base.clone();
    cfg_v2_no_backup.max_supported_schema_version = 2;
    assert!(matches!(
        UnleashStore::open(cfg_v2_no_backup.clone()),
        Err(StoreError::MigrationBackupRequired)
    ));

    // Produire une sauvegarde vérifiée sur la v1 puis tenter la montée v1 -> v2 avec interruption C11
    let store_v1_again = UnleashStore::open(cfg_base.clone()).unwrap();
    let backup = store_v1_again
        .prepare_backup(PrepareBackupRequest {
            destination_dir: dir_v2.path().join("backups/pre-mig"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .unwrap();
    store_v1_again.shutdown().unwrap();

    let ctrl2 = CutpointController::new();
    ctrl2
        .set_action_on_hit(Cutpoint::C11, 1, CutpointAction::Fail("abort-v2"))
        .unwrap();
    let mut cfg_v2_interrupt = cfg_v2_no_backup.clone();
    cfg_v2_interrupt.cutpoints = Arc::new(CutpointAdapter(ctrl2));
    assert!(
        UnleashStore::open_with_migration_backup(cfg_v2_interrupt, Some(backup.backup_id)).is_err()
    );

    // Ouverture propre avec sauvegarde validée -> passe en v2
    let store_v2 =
        UnleashStore::open_with_migration_backup(cfg_v2_no_backup.clone(), Some(backup.backup_id))
            .unwrap();
    assert_eq!(store_v2.daemon_state().unwrap().schema_version, 2);
    store_v2.shutdown().unwrap();

    // 3. Ouvrir une DB v2 avec un binaire plus ancien (max_supported_schema_version = 1) -> refus sans écriture !
    let db_mtime_before = std::fs::metadata(dir_v2.path().join("unleash-authority.db"))
        .unwrap()
        .modified()
        .unwrap();
    let err_old_bin = UnleashStore::open(cfg_base.clone()).unwrap_err();
    assert!(matches!(
        err_old_bin,
        StoreError::UnsupportedSchemaVersion {
            found: 2,
            supported_max: 1
        }
    ));
    let db_mtime_after = std::fs::metadata(dir_v2.path().join("unleash-authority.db"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(db_mtime_before, db_mtime_after);

    // 4. Altérer un checksum dans schema_migrations -> refus MigrationChecksumMismatch sans écriture !
    let raw_conn = rusqlite::Connection::open(dir_v2.path().join("unleash-authority.db")).unwrap();
    raw_conn
        .execute(
            "UPDATE schema_migrations SET checksum_sha256 = 'sha256:0000' WHERE version = 1",
            [],
        )
        .unwrap();
    drop(raw_conn);
    let err_csum = UnleashStore::open(cfg_v2_no_backup.clone()).unwrap_err();
    assert!(matches!(
        err_csum,
        StoreError::MigrationChecksumMismatch { version: 1, .. }
    ));

    // 5. Remettre une ligne en état 'applying' -> refus MigrationInterrupted sans écriture !
    let raw_conn2 = rusqlite::Connection::open(dir_v2.path().join("unleash-authority.db")).unwrap();
    raw_conn2
        .execute(
            "UPDATE schema_migrations SET state = 'applying' WHERE version = 2",
            [],
        )
        .unwrap();
    drop(raw_conn2);
    let err_int = UnleashStore::open(cfg_v2_no_backup).unwrap_err();
    assert!(matches!(
        err_int,
        StoreError::MigrationInterrupted { version: 2, .. }
    ));
}

#[test]
fn migration_v003_to_v004_preserves_history_and_requires_backup() {
    let dir = local_test_dir("f018-v003-v004").unwrap();
    let mut v3 = StoreConfig::new(dir.path());
    v3.max_supported_schema_version = 3;
    let store = UnleashStore::open(v3.clone()).unwrap();
    let original: String = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT checksum_sha256 FROM schema_migrations WHERE version = 3",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap();
    let backup = store
        .prepare_backup(PrepareBackupRequest {
            destination_dir: dir.path().join("backups/v003"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .unwrap();
    store.shutdown().unwrap();
    let mut v4 = StoreConfig::new(dir.path());
    v4.max_supported_schema_version = 4;
    assert!(matches!(
        UnleashStore::open(v4.clone()),
        Err(StoreError::MigrationBackupRequired)
    ));
    let store = UnleashStore::open_with_migration_backup(v4, Some(backup.backup_id)).unwrap();
    assert_eq!(store.daemon_state().unwrap().schema_version, 4);
    let preserved: String = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT checksum_sha256 FROM schema_migrations WHERE version = 3",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap();
    assert_eq!(preserved, original);
    let snapshot = store.inspect_recovery_snapshot().unwrap();
    assert_eq!(
        snapshot.cursor.stream_id,
        store.daemon_state().unwrap().stream_id
    );
    assert_eq!(snapshot.cursor.sequence.as_u64(), 0);
}

#[test]
fn migration_v004_to_v005_requires_backup_and_preserves_v004_checksum() {
    let dir = local_test_dir("f018-v004-v005").unwrap();
    let mut v4 = StoreConfig::new(dir.path());
    v4.max_supported_schema_version = 4;
    let store = UnleashStore::open(v4).unwrap();
    let checksum: String = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT checksum_sha256 FROM schema_migrations WHERE version=4",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap();
    let backup = store
        .prepare_backup(PrepareBackupRequest {
            destination_dir: dir.path().join("backup-v004"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .unwrap();
    store.shutdown().unwrap();
    let mut v5 = StoreConfig::new(dir.path());
    v5.max_supported_schema_version = 5;
    assert!(matches!(
        UnleashStore::open(v5.clone()),
        Err(StoreError::MigrationBackupRequired)
    ));
    let store = UnleashStore::open_with_migration_backup(v5, Some(backup.backup_id)).unwrap();
    assert_eq!(store.daemon_state().unwrap().schema_version, 5);
    let (retained,tables):(String,i64)=store.read_snapshot(|conn,_| {
        let retained=conn.query_row("SELECT checksum_sha256 FROM schema_migrations WHERE version=4",[],|r|r.get(0)).map_err(StoreError::from_rusqlite)?;
        let tables=conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('broker_intents','broker_evaluations','broker_phase_records','broker_dispatches') AND type='table'",[],|r|r.get(0)).map_err(StoreError::from_rusqlite)?;
        Ok((retained,tables))
    }).unwrap();
    assert_eq!(retained, checksum);
    assert_eq!(tables, 4);
}

fn migration_checksums(store: &UnleashStore) -> Result<Vec<(i64, String)>, StoreError> {
    store.read_snapshot(|db, _| {
        let mut statement = db.prepare(
            "SELECT version, checksum_sha256
             FROM schema_migrations ORDER BY version",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<_, _>>()
            .map_err(StoreError::from_rusqlite)
    })
}

fn has_model_policy_history_column(store: &UnleashStore) -> Result<bool, StoreError> {
    store.read_snapshot(|db, _| {
        db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('settings')
                            WHERE name = 'model_policy_history_json')",
            [],
            |row| row.get(0),
        )
        .map_err(StoreError::from_rusqlite)
    })
}

fn assert_v020_refuses_v021_without_writes(config: StoreConfig) -> Result<(), StoreError> {
    let db_path = config.db_path.clone();
    let before_refusal = std::fs::read(&db_path)?;
    let refusal = UnleashStore::open_classified(config).err();
    assert_eq!(
        refusal.as_ref().map(|failure| &failure.stage),
        Some(&StoreOpenStage::ReadOnlyPreflight)
    );
    assert!(
        matches!(
            refusal.as_ref().map(|failure| &failure.error),
            Some(StoreError::UnsupportedSchemaVersion {
                found: 21,
                supported_max: 20
            })
        ),
        "refus de version attendu, résultat {refusal:?}"
    );
    assert!(
        std::fs::read(db_path)? == before_refusal,
        "le refus de V020 a modifié le fichier SQLite"
    );
    Ok(())
}

#[test]
fn migration_v020_to_v021_preserves_settings_without_granting_model_authority()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = local_test_dir("f012-policy-v020")?;
    let mut previous = StoreConfig::new(dir.path());
    previous.max_supported_schema_version = 20;
    let store = UnleashStore::open(previous.clone())?;
    store.execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
        tx.execute(
            "INSERT INTO settings (scope_kind, scope_id, revision, execution_pool_json,
                     retention_policy_json, extra_typed_json, updated_at_ms, updated_by_actor)
                 VALUES ('user', 'default', 7, ?1, ?2, ?3, ?4, 'fixture')",
            rusqlite::params![
                serde_json::to_string(&ExecutionPoolSettings::default())?,
                serde_json::to_string(&RetentionPolicySettings::default())?,
                r#"{"model_policy_versions":[{"policy_id":"legacy-metadata"}]}"#,
                now.as_i64(),
            ],
        )?;
        Ok(())
    })?;
    let before = store.read_settings(SettingsScopeKind::User, "default")?;
    assert!(!has_model_policy_history_column(&store)?);
    let mut expected_checksums = migration_checksums(&store)?;
    assert_eq!(expected_checksums.len(), 20);
    let backup = store.prepare_backup(PrepareBackupRequest {
        destination_dir: dir.path().join("v020-backup"),
        retention_tier: BackupRetentionTier::Manual,
        coverage: "db_and_objects".to_owned(),
    })?;
    store.shutdown()?;

    let mut next = StoreConfig::new(dir.path());
    next.max_supported_schema_version = 21;
    assert!(matches!(
        UnleashStore::open(next.clone()),
        Err(StoreError::MigrationBackupRequired)
    ));
    let cutpoints = CutpointController::new();
    cutpoints.set_action_on_hit(Cutpoint::C11, 1, CutpointAction::Fail("abort-v021"))?;
    let mut interrupted = next.clone();
    interrupted.cutpoints = Arc::new(CutpointAdapter(cutpoints));
    let attempt = UnleashStore::open_with_migration_backup(interrupted, Some(backup.backup_id));
    assert!(
        matches!(&attempt, Err(StoreError::CutpointInjected { cutpoint, .. }) if cutpoint == "C11"),
        "échec attendu au C11 de V021, résultat {attempt:?}"
    );

    let rolled_back = UnleashStore::open(previous.clone())?;
    assert_eq!(rolled_back.daemon_state()?.schema_version, 20);
    assert_eq!(migration_checksums(&rolled_back)?, expected_checksums);
    assert_eq!(
        rolled_back.read_settings(SettingsScopeKind::User, "default")?,
        before
    );
    assert!(!has_model_policy_history_column(&rolled_back)?);
    rolled_back.shutdown()?;

    let upgraded = UnleashStore::open_with_migration_backup(next, Some(backup.backup_id))?;
    assert_eq!(upgraded.daemon_state()?.schema_version, 21);
    assert_eq!(
        upgraded.read_settings(SettingsScopeKind::User, "default")?,
        before
    );
    let migration_sql = include_bytes!("../src/migrations/v021_settings_model_policy_history.sql");
    expected_checksums.push((21, Sha256Digest::from_bytes(migration_sql).to_string()));
    assert_eq!(migration_checksums(&upgraded)?, expected_checksums);
    let history: String = upgraded.read_snapshot(|db, _| {
        db.query_row(
            "SELECT model_policy_history_json FROM settings
                 WHERE scope_kind='user' AND scope_id='default'",
            [],
            |row| row.get(0),
        )
        .map_err(StoreError::from_rusqlite)
    })?;
    assert_eq!(history, "[]");
    upgraded.shutdown()?;
    assert_v020_refuses_v021_without_writes(previous)?;
    Ok(())
}

#[test]
fn migrations_v005_to_v007_preserve_legacy_jobs_without_fabricated_requests() {
    let dir = local_test_dir("f018-v005-v007").unwrap();
    let mut v5 = StoreConfig::new(dir.path());
    v5.max_supported_schema_version = 5;
    let store = UnleashStore::open(v5).unwrap();
    let checksum: String = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT checksum_sha256 FROM schema_migrations WHERE version=5",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap();
    let backup = store
        .prepare_backup(PrepareBackupRequest {
            destination_dir: dir.path().join("v005-backup"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .unwrap();
    store.shutdown().unwrap();
    let v7 = StoreConfig::new(dir.path());
    assert!(matches!(
        UnleashStore::open(v7.clone()),
        Err(StoreError::MigrationBackupRequired)
    ));
    let store = UnleashStore::open_with_migration_backup(v7, Some(backup.backup_id)).unwrap();
    assert_eq!(
        store.daemon_state().unwrap().schema_version,
        unleash_store::CURRENT_SCHEMA_VERSION
    );
    let (retained, requests, jobs): (String, i64, i64) = store
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row(
                    "SELECT checksum_sha256 FROM schema_migrations WHERE version=5",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?,
                conn.query_row("SELECT COUNT(*) FROM backup_requests", [], |r| r.get(0))
                    .map_err(StoreError::from_rusqlite)?,
                conn.query_row(
                    "SELECT COUNT(*) FROM backup_jobs WHERE state='complete'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?,
            ))
        })
        .unwrap();
    assert_eq!(retained, checksum);
    assert_eq!(requests, 0);
    assert_eq!(jobs, 1);
    assert!(
        store
            .inspect_backup_request(backup.backup_id)
            .unwrap()
            .is_none()
    );
}

/// Ligne `backup_requests` telle qu'elle est stockée : identité, état, motif, révision.
type BackupRequestRow = (String, String, Option<String>, i64);

fn backup_request_command(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
    backup: unleash_domain::BackupId,
) -> Result<unleash_store::CommitCommandRequest, StoreError> {
    use unleash_domain::{ActorId, IdGeneratorPort, Revision};
    use unleash_protocol::{CommandEnvelope, ProtocolVersion, ReceiptState};
    use unleash_store::{AggregateKind, CommandMutation, CommitCommandRequest};
    Ok(CommitCommandRequest {
        actor_id: ActorId::new("p-sys")?,
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: unleash_domain::RequestId::from_uuid(ids.new_uuid()),
            command_id: ids.new_command_id(),
            authority_generation: store.active_authority_generation()?,
            actor_ref: Some("p-sys".to_owned()),
            project_id: None,
            aggregate_id: backup.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".to_owned(),
            payload: serde_json::Map::new(),
        },
        target_aggregate: AggregateKind::BackupJob,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::RequestBackup { backup_id: backup },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    })
}

fn backup_request_rows(
    db: &rusqlite::Connection,
    ids: &[unleash_domain::BackupId],
) -> Result<Vec<BackupRequestRow>, StoreError> {
    ids.iter()
        .map(|id| {
            db.query_row(
                "SELECT backup_id, state, block_reason, revision FROM backup_requests WHERE backup_id=?1",
                [id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .collect()
}

/// Déclencheurs de `backup_requests`, nombre de ses index et objets restés sur le nom temporaire de la V022.
fn backup_request_schema(db: &rusqlite::Connection) -> Result<(Vec<String>, i64, i64), StoreError> {
    let triggers = db
        .prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='backup_requests' ORDER BY name")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let indexes = db.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND tbl_name='backup_requests'",
        [],
        |row| row.get(0),
    )?;
    let stray = db.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'backup_requests_v022%'",
        [],
        |row| row.get(0),
    )?;
    Ok((triggers, indexes, stray))
}

fn backup_request_table_sql(db: &rusqlite::Connection) -> Result<String, StoreError> {
    db.query_row(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='backup_requests'",
        [],
        |row| row.get(0),
    )
    .map_err(StoreError::from_rusqlite)
}

/// Écrit un motif par SQL brut : seule la contrainte CHECK de la colonne peut refuser.
fn set_backup_block_reason(
    store: &UnleashStore,
    id: unleash_domain::BackupId,
    reason: &str,
) -> Result<(), StoreError> {
    let reason = reason.to_owned();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
        tx.execute(
            "UPDATE backup_requests SET block_reason=?2 WHERE backup_id=?1",
            rusqlite::params![id.to_string(), reason],
        )?;
        Ok(())
    })
}

/// Enregistrement de la V022 dans `schema_migrations` : nom, somme de contrôle, état, sauvegarde préalable, nombre de lignes.
fn v022_record(
    db: &rusqlite::Connection,
) -> Result<(String, String, String, Option<String>, i64), StoreError> {
    Ok((
        db.query_row(
            "SELECT name FROM schema_migrations WHERE version=22",
            [],
            |row| row.get(0),
        )?,
        db.query_row(
            "SELECT checksum_sha256 FROM schema_migrations WHERE version=22",
            [],
            |row| row.get(0),
        )?,
        db.query_row(
            "SELECT state FROM schema_migrations WHERE version=22",
            [],
            |row| row.get(0),
        )?,
        db.query_row(
            "SELECT pre_migration_backup_id FROM schema_migrations WHERE version=22",
            [],
            |row| row.get(0),
        )?,
        db.query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version=22",
            [],
            |row| row.get(0),
        )?,
    ))
}

fn read_only(db_path: &std::path::Path) -> Result<rusqlite::Connection, StoreError> {
    rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(StoreError::from_rusqlite)
}

/// Entier unique renvoyé par une requête de contrôle en lecture.
fn scalar(db: &rusqlite::Connection, sql: &str) -> Result<i64, StoreError> {
    db.query_row(sql, [], |row| row.get(0))
        .map_err(StoreError::from_rusqlite)
}

/// Base V021 peuplée, lue telle quelle : une demande réservée, une réclamée,
/// une bloquée avant dispatch par un motif de la V007.
struct V021Fixture {
    order: [unleash_domain::BackupId; 3],
    rows: Vec<BackupRequestRow>,
    schema: (Vec<String>, i64, i64),
    table_sql: String,
}

fn populated_v021(
    root: &std::path::Path,
    ids: &Arc<DeterministicIdGenerator>,
) -> Result<(UnleashStore, V021Fixture), StoreError> {
    use unleash_domain::{BackupId, IdGeneratorPort};
    let mut v21 = StoreConfig::new(root);
    v21.max_supported_schema_version = 21;
    v21.id_generator = ids.clone();
    let store = UnleashStore::open(v21)?;
    assert_eq!(store.daemon_state()?.schema_version, 21);
    store.register_principal("p-sys", "system", "p-sys")?;
    store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
        tx.execute("INSERT INTO guard_configs (config_id,guard_mode,endpoint,transport,updated_by_actor,updated_at_ms) VALUES ('default','guard_required','https://guard.invalid','https_tls','p-sys',0)",[]).map_err(StoreError::from_rusqlite)?;
        Ok(())
    })?;
    let reserved = BackupId::from_uuid(ids.new_uuid());
    store.commit_command(backup_request_command(&store, ids, reserved)?)?;
    let claimed = BackupId::from_uuid(ids.new_uuid());
    store.commit_command(backup_request_command(&store, ids, claimed)?)?;
    store.claim_backup_request(claimed, store.active_authority_generation()?)?;
    let refused = BackupId::from_uuid(ids.new_uuid());
    store.commit_command(backup_request_command(&store, ids, refused)?)?;
    store.claim_backup_request(refused, store.active_authority_generation()?)?;
    store.block_claimed_backup(
        refused,
        store.active_authority_generation()?,
        unleash_store::BackupBlockReason::GuardProfileUnavailable,
    )?;
    let order = [reserved, claimed, refused];
    let (rows, schema, table_sql) = store.read_snapshot(|db, _| {
        Ok((
            backup_request_rows(db, &order)?,
            backup_request_schema(db)?,
            backup_request_table_sql(db)?,
        ))
    })?;
    Ok((
        store,
        V021Fixture {
            order,
            rows,
            schema,
            table_sql,
        },
    ))
}

// T-F002-005 / AC-F002-005 / REQ-PERSIST-005 ; ensemble fermé des motifs : REQ-SEC-007.
// La V022 reconstruit `backup_requests` pour étendre la contrainte CHECK de `block_reason`
// (V007) sans perdre une seule demande : base V021 peuplée, rollback injecté, rejeu exact.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Une seule chronologie : base V021 peuplée, CHECK fermée, rollback injecté, montée réelle et rejeu exact"
)]
fn migration_v021_to_v022_keeps_every_backup_request_and_widens_the_closed_block_reasons() {
    use sha2::{Digest, Sha256};
    const ORDER: [&str; 3] = ["reserved", "claimed", "blocked"];
    const TRIGGERS: [&str; 3] = [
        "backup_block_reason_immutable",
        "backup_requests_immutable",
        "backup_requests_no_delete",
    ];
    const V007_CHECK: &str =
        "IN ('guard_profile_unavailable','isolation_profile_unavailable','authorization_denied')";
    let dir = local_test_dir("f017-013-v021-v022").unwrap();
    let ids = Arc::new(DeterministicIdGenerator::new(0xF017_1322));
    let (store, fixture) =
        populated_v021(dir.path(), &ids).expect("La fixture V021 peuplée doit être créée");
    let V021Fixture {
        order,
        rows: before,
        schema: schema_before,
        table_sql: sql_before,
    } = fixture;
    let [reserved, claimed, _refused] = order;
    assert_eq!(
        before.iter().map(|row| row.1.as_str()).collect::<Vec<_>>(),
        ORDER
    );
    assert_eq!(
        before.get(2).and_then(|row| row.2.as_deref()),
        Some("guard_profile_unavailable")
    );
    assert_eq!(schema_before.0, TRIGGERS);
    assert_eq!(schema_before.2, 0);
    assert!(sql_before.contains(V007_CHECK));
    // La CHECK de la V007 ferme l'ensemble à trois motifs : SQLite lui-même refuse tout autre texte.
    assert!(set_backup_block_reason(&store, reserved, "policy_changed").is_err());
    assert!(set_backup_block_reason(&store, claimed, "preflight_failed").is_err());
    assert_eq!(
        store
            .read_snapshot(|db, _| backup_request_rows(db, &order))
            .unwrap(),
        before
    );
    let backup = store
        .prepare_backup(PrepareBackupRequest {
            destination_dir: dir.path().join("v021-backup"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .unwrap();
    let mut v22 = StoreConfig::new(dir.path());
    v22.max_supported_schema_version = 22;
    let db_path = v22.db_path.clone();
    store.shutdown().unwrap();

    // Rollback injecté pendant la V022 : la base reste une V021 intacte, table comprise.
    let controller = CutpointController::new();
    controller
        .set_action_on_hit(Cutpoint::C11, 1, CutpointAction::Fail("abort-v022"))
        .unwrap();
    let mut interrupted = v22.clone();
    interrupted.cutpoints = Arc::new(CutpointAdapter(controller));
    assert!(matches!(
        UnleashStore::open_with_migration_backup(interrupted, Some(backup.backup_id)),
        Err(StoreError::CutpointInjected { .. })
    ));
    let disk = read_only(&db_path).expect("La base interrompue doit rester lisible");
    assert_eq!(
        disk.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        21
    );
    assert_eq!(
        scalar(
            &disk,
            "SELECT COUNT(*) FROM schema_migrations WHERE version=22"
        )
        .expect("Le nombre de migrations V022 doit être lisible"),
        0
    );
    assert_eq!(backup_request_rows(&disk, &order).unwrap(), before);
    assert_eq!(backup_request_schema(&disk).unwrap(), schema_before);
    assert_eq!(
        backup_request_table_sql(&disk).expect("Le schéma V021 doit rester lisible après rollback"),
        sql_before
    );

    // Montée réelle : lignes, déclencheurs et index conservés ; ensemble fermé étendu, jamais ouvert.
    let upgraded =
        UnleashStore::open_with_migration_backup(v22.clone(), Some(backup.backup_id)).unwrap();
    assert_eq!(upgraded.daemon_state().unwrap().schema_version, 22);
    let (after, schema_after) = upgraded
        .read_snapshot(|db, _| Ok((backup_request_rows(db, &order)?, backup_request_schema(db)?)))
        .unwrap();
    assert_eq!(after, before);
    assert_eq!(schema_after, schema_before);
    assert!(set_backup_block_reason(&upgraded, reserved, "texte libre").is_err());
    set_backup_block_reason(&upgraded, reserved, "policy_changed").unwrap();
    assert!(set_backup_block_reason(&upgraded, claimed, "").is_err());
    set_backup_block_reason(&upgraded, claimed, "preflight_failed").unwrap();
    // Un motif engagé reste immutable (déclencheur de la V007, recréé).
    assert!(set_backup_block_reason(&upgraded, reserved, "preflight_failed").is_err());
    let recorded = upgraded.read_snapshot(|db, _| v022_record(db)).unwrap();
    upgraded.shutdown().unwrap();
    assert_eq!(recorded.0, "v022_backup_block_reasons");
    assert_eq!(recorded.2, "applied");
    assert_eq!(
        recorded.3.as_deref(),
        Some(backup.backup_id.to_string().as_str())
    );
    assert_eq!(recorded.4, 1);
    let ddl = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/migrations/v022_backup_block_reasons.sql"
    ))
    .expect("DDL de la V022 présent dans les sources");
    assert_eq!(
        recorded.1,
        format!("sha256:{}", hex::encode(Sha256::digest(ddl.as_bytes())))
    );

    // Rejeu exact : réouverture sans nouvelle migration, même somme de contrôle ; binaire ancien refusé.
    let replayed = UnleashStore::open(v22).unwrap();
    assert_eq!(replayed.daemon_state().unwrap().schema_version, 22);
    assert_eq!(
        replayed.read_snapshot(|db, _| v022_record(db)).unwrap(),
        recorded
    );
    replayed.shutdown().unwrap();
    let mut older = StoreConfig::new(dir.path());
    older.max_supported_schema_version = 21;
    assert!(matches!(
        UnleashStore::open(older),
        Err(StoreError::UnsupportedSchemaVersion {
            found: 22,
            supported_max: 21
        })
    ));
}

fn seed_legacy_discovery_receipt(store: &UnleashStore) -> Result<(), StoreError> {
    let authority = store.active_authority_generation()?.to_string();
    let digest = Sha256Digest::from_bytes(b"fixture V021 discovery").to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
        tx.execute(
            "INSERT INTO discovery_receipts
             (discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
             VALUES ('fixture-v021-discovery', ?1, 'create', ?2, 1)",
            rusqlite::params![authority, digest],
        )?;
        tx.execute(
            "INSERT INTO evaluation_reports
             (evaluation_report_id, subject_kind, subject_id, required_checks,
              judge_policy, result, content_hash, created_at_ms)
             VALUES ('fixture-v021-evaluation', 'technical_resource', 'fixture-v021-resource',
                     '[]', 'fixture', 'passed', ?1, 1)",
            [&digest],
        )?;
        tx.execute(
            "INSERT INTO registry_entries
             (entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
             VALUES ('technical_resource', 'global', 'global', 'fixture-v021-resource',
                     'active', 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO registry_versions
             (registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
              version, schema_version, content_hash, publication_state, author_principal_id,
              discovery_receipt_id, evaluation_report_id, published_at_ms)
             VALUES ('fixture-v021-resource-v1', 'technical_resource', 'global', 'global',
                     'fixture-v021-resource', 1, 1, ?1, 'published', 'p-sys',
                     'fixture-v021-discovery', 'fixture-v021-evaluation', 1)",
            [&digest],
        )?;
        Ok(())
    })
}

fn retained_legacy_discovery_receipt(store: &UnleashStore) -> Result<String, StoreError> {
    store.read_snapshot(|db, _| {
        db.query_row(
            "SELECT json_array(r.discovery_receipt_id, r.authority_generation, r.decision,
                               r.content_hash, r.created_at_ms, v.registry_version_id)
             FROM discovery_receipts r JOIN registry_versions v USING (discovery_receipt_id)
             WHERE r.discovery_receipt_id='fixture-v021-discovery'
               AND v.registry_version_id='fixture-v021-resource-v1'",
            [],
            |row| row.get(0),
        )
        .map_err(StoreError::from_rusqlite)
    })
}

fn post_v021_migration_checksums() -> [(i64, String); 9] {
    // Somme des octets SQL du brouillon dans le candidat 042d9ec.
    const DRAFT_CHECKSUM: &str =
        "sha256:803297c2f563e93a47839c041e62f3ef394342e1144aaa2c6d7f2b72a4340531";
    let backup_sql = include_bytes!("../src/migrations/v022_backup_block_reasons.sql");
    let validation_sql = include_bytes!("../src/migrations/v024_workflow_validation.sql");
    let version_drafts_sql = include_bytes!("../src/migrations/v025_workflow_version_drafts.sql");
    let work_intents_sql = include_bytes!("../src/migrations/v026_work_intents.sql");
    let discovery_sql = include_bytes!("../src/migrations/v027_discovery_queries.sql");
    let publication_sql =
        include_bytes!("../src/migrations/v028_workflow_publication_versions.sql");
    let access_observation_sql =
        include_bytes!("../src/migrations/v029_discovery_query_access_observations.sql");
    let decision_sql = include_bytes!("../src/migrations/v030_discovery_decisions.sql");
    [
        (22, Sha256Digest::from_bytes(backup_sql).to_string()),
        (23, DRAFT_CHECKSUM.to_owned()),
        (24, Sha256Digest::from_bytes(validation_sql).to_string()),
        (25, Sha256Digest::from_bytes(version_drafts_sql).to_string()),
        (26, Sha256Digest::from_bytes(work_intents_sql).to_string()),
        (27, Sha256Digest::from_bytes(discovery_sql).to_string()),
        (28, Sha256Digest::from_bytes(publication_sql).to_string()),
        (
            29,
            Sha256Digest::from_bytes(access_observation_sql).to_string(),
        ),
        (30, Sha256Digest::from_bytes(decision_sql).to_string()),
    ]
}

// T-F002-005 / REQ-PERSIST-005 / REQ-COMP-010 / REQ-KNOW-005 / REQ-KNOW-009
#[test]
fn migration_v021_to_current_records_backup_and_draft_migrations()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = local_test_dir("f002-v021-v030")?;
    let ids = Arc::new(DeterministicIdGenerator::new(0xF002_0523));
    let (store, fixture) = populated_v021(dir.path(), &ids)?;
    seed_legacy_discovery_receipt(&store)?;
    let legacy_receipt = retained_legacy_discovery_receipt(&store)?;
    let mut expected_checksums = migration_checksums(&store)?;
    assert_eq!(expected_checksums.len(), 21);

    let config = StoreConfig::new(dir.path());
    let backup_dir = config.backups_dir.join("k1-v021");
    let backup = store.prepare_backup(PrepareBackupRequest {
        destination_dir: backup_dir.clone(),
        retention_tier: BackupRetentionTier::Manual,
        coverage: "db_and_objects".to_owned(),
    })?;
    let verified = UnleashStore::validate_backup(&backup_dir, &config)?;
    assert_eq!(verified.manifest, backup);
    assert_eq!(verified.manifest.schema_version, 21);
    assert!(verified.integrity_check_ok);
    assert_eq!(verified.foreign_key_violations, 0);
    store.shutdown()?;

    let upgraded = UnleashStore::open_with_migration_backup(config, Some(backup.backup_id))?;
    let applied: Vec<(i64, String, String, Option<String>)> = upgraded.read_snapshot(|db, _| {
        let mut statement = db.prepare(
            "SELECT version, name, state, pre_migration_backup_id
             FROM schema_migrations WHERE version > 21 ORDER BY version",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect::<Result<_, _>>()
            .map_err(StoreError::from_rusqlite)
    })?;
    let backup_id = backup.backup_id.to_string();
    let expected = [
        (22_i64, "v022_backup_block_reasons"),
        (23, "v023_workflow_drafts"),
        (24, "v024_workflow_validation"),
        (25, "v025_workflow_version_drafts"),
        (26, "v026_work_intents"),
        (27, "v027_discovery_queries"),
        (28, "v028_workflow_publication_versions"),
        (29, "v029_discovery_query_access_observations"),
        (30, "v030_discovery_decisions"),
    ]
    .into_iter()
    .map(|(version, name)| {
        (
            version,
            name.to_owned(),
            "applied".to_owned(),
            Some(backup_id.clone()),
        )
    })
    .collect::<Vec<_>>();
    assert_eq!(
        applied, expected,
        "le registre doit retenir V022 à V030 avec la sauvegarde V021",
    );
    assert_eq!(upgraded.daemon_state()?.schema_version, 30);
    expected_checksums.extend(post_v021_migration_checksums());
    assert_eq!(migration_checksums(&upgraded)?, expected_checksums);
    assert_eq!(
        retained_legacy_discovery_receipt(&upgraded)?,
        legacy_receipt
    );
    assert_eq!(
        upgraded
            .read_snapshot(|db, _| scalar(db, "SELECT COUNT(*) FROM discovery_receipt_details"))?,
        0
    );
    assert_eq!(
        upgraded.read_snapshot(|db, _| scalar(db, "SELECT COUNT(*) FROM work_intents"))?,
        0
    );
    assert_eq!(
        upgraded.read_snapshot(|db, _| scalar(db, "SELECT COUNT(*) FROM discovery_queries"))?,
        0
    );
    assert_eq!(
        upgraded.read_snapshot(|db, _| {
            scalar(
                db,
                "SELECT COUNT(*) FROM discovery_query_access_observations",
            )
        })?,
        0
    );
    assert_eq!(
        upgraded.read_snapshot(|db, _| backup_request_rows(db, &fixture.order))?,
        fixture.rows
    );
    upgraded.shutdown()?;
    Ok(())
}

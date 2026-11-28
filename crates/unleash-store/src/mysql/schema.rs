use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{ConnectOptions, MySqlConnection};
use unleash_domain::{ClockPort, Sha256Digest};

use super::unavailable;
use crate::{StoreError, SystemUtcClock};

const VERSION: i64 = 4;
const SCHEMA: &str = include_str!("schema.sql");
const TABLES: [&str; 5] = [
    "command_receipts",
    "events",
    "mysql_project_ledger",
    "principals",
    "projects",
];

pub(super) async fn open(
    options: MySqlConnectOptions,
) -> Result<(MySqlConnection, String, u64), StoreError> {
    let database = options
        .get_database()
        .filter(|name| {
            name.starts_with("unleash_f002_")
                && name.len() > "unleash_f002_".len()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
        .ok_or_else(|| unavailable("un schéma de fixture dédié est requis"))?
        .to_owned();
    let mut connection = options
        .ssl_mode(MySqlSslMode::VerifyIdentity)
        .disable_statement_logging()
        .connect()
        .await
        .map_err(|_| unavailable("connexion TLS"))?;
    qualify_server(&mut connection, &database).await?;
    let locked: Option<i64> = sqlx::query_scalar("SELECT CAST(GET_LOCK(?, 1) AS SIGNED)")
        .bind(&database)
        .fetch_one(&mut connection)
        .await
        .map_err(|_| unavailable("verrou d'autorité"))?;
    if locked != Some(1) {
        return Err(unavailable("autorité déjà détenue ou verrou indisponible"));
    }
    sqlx::query("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut connection)
        .await
        .map_err(|_| unavailable("isolation de la session"))?;
    let epoch = prepare_schema(&mut connection).await?;
    Ok((connection, database, epoch))
}

async fn qualify_server(
    connection: &mut MySqlConnection,
    database: &str,
) -> Result<(), StoreError> {
    let version: Option<String> = sqlx::query_scalar(
        "SELECT VERSION() FROM DUAL
         WHERE CAST(DATABASE() AS BINARY) = CAST(? AS BINARY)
           AND @@GLOBAL.innodb_flush_log_at_trx_commit = 1
           AND @@GLOBAL.read_only = 0
           AND @@GLOBAL.foreign_key_checks = 1
           AND @@SESSION.foreign_key_checks = 1
           AND @@SESSION.autocommit = 1",
    )
    .bind(database)
    .fetch_optional(connection)
    .await
    .map_err(|_| unavailable("qualification du serveur"))?;
    if !version.is_some_and(|version| version.starts_with("8.4.")) {
        return Err(unavailable("serveur d'écriture InnoDB 8.4 non qualifié"));
    }
    Ok(())
}

async fn prepare_schema(connection: &mut MySqlConnection) -> Result<u64, StoreError> {
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT TABLE_NAME, COALESCE(ENGINE, '') FROM information_schema.TABLES
         WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| unavailable("inventaire du schéma"))?;
    let expected = Sha256Digest::from_bytes(SCHEMA.as_bytes()).as_prefixed_str();
    if tables.is_empty() {
        sqlx::raw_sql(SCHEMA)
            .execute(&mut *connection)
            .await
            .map_err(|_| interrupted())?;
        #[cfg(unix)]
        let owner_uid = rustix::process::geteuid().as_raw();
        #[cfg(not(unix))]
        let owner_uid = 0_u32;
        sqlx::query(
            "INSERT INTO mysql_project_ledger
             (singleton, schema_version, schema_digest, authority_generation,
              stream_id, writer_epoch, last_sequence, owner_uid, daemon_epoch,
              daemon_instance_id, boot_identity, daemon_mode, daemon_revision, daemon_started_at_ms)
             VALUES (1, ?, ?, UUID(), UUID(), 0, 0, ?, 1, UUID(), UUID(), 'ready', 0, ?)",
        )
        .bind(VERSION)
        .bind(&expected)
        .bind(owner_uid)
        .bind(SystemUtcClock.now_ms().as_i64())
        .execute(&mut *connection)
        .await
        .map_err(|_| interrupted())?;
    } else if !tables
        .iter()
        .map(|(name, engine)| (name.as_str(), engine.as_str()))
        .eq(TABLES.into_iter().map(|name| (name, "InnoDB")))
    {
        return Err(interrupted());
    }
    let (version, digest, epoch): (i64, String, u64) = sqlx::query_as(
        "SELECT schema_version, schema_digest, writer_epoch FROM mysql_project_ledger
         WHERE singleton = 1",
    )
    .fetch_optional(&mut *connection)
    .await
    .map_err(|_| unavailable("lecture du registre de schéma"))?
    .ok_or_else(interrupted)?;
    // Earlier experimental layouts are refused before taking a writer epoch.
    if version != VERSION {
        return Err(StoreError::UnsupportedSchemaVersion {
            found: version,
            supported_max: VERSION,
        });
    }
    if digest != expected {
        return Err(StoreError::MigrationChecksumMismatch {
            version,
            expected,
            actual: "divergent".into(),
        });
    }
    let next = epoch
        .checked_add(1)
        .ok_or_else(|| unavailable("époque saturée"))?;
    let update = sqlx::query(
        "UPDATE mysql_project_ledger SET writer_epoch = ? WHERE singleton = 1 AND writer_epoch = ?",
    )
    .bind(next)
    .bind(epoch)
    .execute(connection)
    .await
    .map_err(|_| unavailable("engagement de l'époque"))?;
    if update.rows_affected() != 1 {
        return Err(StoreError::StaleFence {
            message: "époque d'écriture MySQL divergente".into(),
        });
    }
    Ok(next)
}

fn interrupted() -> StoreError {
    StoreError::MigrationInterrupted {
        version: VERSION,
        detail: "schéma de fixture MySQL incomplet ou divergent".into(),
    }
}

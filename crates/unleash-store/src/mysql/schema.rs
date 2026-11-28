// SPDX-License-Identifier: Apache-2.0
use std::borrow::Cow;

use sha2::{Digest, Sha256};
use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{AssertSqlSafe, ConnectOptions, MySqlConnection};
use unleash_domain::{ClockPort, Sha256Digest};

use super::unavailable;
use crate::{StoreError, SystemUtcClock};

const VERSION: i64 = 6;
const SCHEMA: &str = include_str!("schema.sql");
// To regenerate, apply only schema.sql to an empty MySQL 8.4.13 fixture in its default SQL mode.
// Set sql_quote_show_create=1 and request utf8mb4 results. Count the tables and read each name
// and its SHOW CREATE TABLE definition in ORDER BY BINARY TABLE_NAME. Remove the numeric
// AUTO_INCREMENT table option from resource_fences. Feed each name, then its DDL, to SHA-256,
// prefixing each field's exact UTF-8 bytes with its unsigned 8-byte big-endian length. Keep
// internal newlines and exclude the SQL client's output delimiters.
const CATALOG_TABLE_COUNT: u16 = 10;
const CATALOG_DIGEST: &str =
    "sha256:7dc662d883c19c224b149330daaa1da56e5b23cacfd1d27a3a359af3709c8e31";
// Process at most 64 KiB per SHOW CREATE TABLE definition after SQLx decodes the row.
const MAX_TABLE_DDL_BYTES: usize = 64 * 1024;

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
    sqlx::query("SET SESSION sql_quote_show_create = 1, character_set_results = 'utf8mb4'")
        .execute(&mut connection)
        .await
        .map_err(|_| unavailable("configuration de la lecture du catalogue"))?;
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
           AND FIND_IN_SET('ANSI_QUOTES', @@SESSION.sql_mode) = 0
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

/// The named writer lock is already held. `InnoDB` commits each `CREATE` separately.
/// Publish the identity only after the complete catalog has passed qualification.
async fn prepare_schema(connection: &mut MySqlConnection) -> Result<u64, StoreError> {
    let mut inventory = read_inventory(connection).await?;
    let fresh = inventory.is_empty();
    if fresh {
        sqlx::raw_sql(SCHEMA)
            .execute(&mut *connection)
            .await
            .map_err(|_| unavailable("création du schéma de développement"))?;
        inventory = read_inventory(connection).await?;
    }
    if inventory.len() != usize::from(CATALOG_TABLE_COUNT) {
        return Err(incompatible("inventaire des tables"));
    }
    verify_catalog(connection, &inventory).await?;
    let digest = Sha256Digest::from_bytes(SCHEMA.as_bytes()).as_prefixed_str();
    if fresh {
        initialize_ledger(connection, &digest).await
    } else {
        acquire_existing_epoch(connection, &digest).await
    }
}

async fn read_inventory(connection: &mut MySqlConnection) -> Result<Vec<String>, StoreError> {
    let extras: i64 = sqlx::query_scalar(
        "SELECT CAST(EXISTS(SELECT 1 FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE()
                    AND (TABLE_TYPE <> 'BASE TABLE' OR COALESCE(ENGINE, '') <> 'InnoDB'))
          OR EXISTS(SELECT 1 FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE())
          OR EXISTS(SELECT 1 FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE())
          OR EXISTS(SELECT 1 FROM information_schema.EVENTS WHERE EVENT_SCHEMA = DATABASE())
          OR EXISTS(SELECT 1 FROM information_schema.PARTITIONS WHERE TABLE_SCHEMA = DATABASE()
                    AND PARTITION_NAME IS NOT NULL) AS SIGNED)",
    )
    .fetch_one(&mut *connection)
    .await
    .map_err(|_| unavailable("inventaire des objets du schéma"))?;
    if extras != 0 {
        return Err(incompatible("objets supplémentaires"));
    }
    sqlx::query_scalar(
        "SELECT TABLE_NAME FROM information_schema.TABLES
         WHERE TABLE_SCHEMA = DATABASE() ORDER BY BINARY TABLE_NAME LIMIT ?",
    )
    .bind(u64::from(CATALOG_TABLE_COUNT) + 1)
    .fetch_all(connection)
    .await
    .map_err(|_| unavailable("inventaire des tables"))
}

async fn verify_catalog(
    connection: &mut MySqlConnection,
    tables: &[String],
) -> Result<(), StoreError> {
    let mut digest = Sha256::new();
    for name in tables {
        // SHOW takes an identifier, so quote the entire catalog name and double interior backticks.
        let quoted = name.replace('`', "``");
        let statement = AssertSqlSafe(format!("SHOW CREATE TABLE `{quoted}`"));
        let (reported_name, ddl): (String, String) = sqlx::query_as(statement)
            .fetch_one(&mut *connection)
            .await
            .map_err(|_| unavailable("lecture de la définition des tables"))?;
        if ddl.len() > MAX_TABLE_DDL_BYTES {
            return Err(incompatible("taille du catalogue"));
        }
        if reported_name != *name {
            return Err(incompatible("nom de table du catalogue"));
        }
        let ddl = stable_table_ddl(name, &ddl);
        // Frame each UTF-8 value with its unsigned 64-bit, big-endian byte length.
        for value in [name.as_str(), ddl.as_ref()] {
            let length =
                u64::try_from(value.len()).map_err(|_| incompatible("taille du catalogue"))?;
            digest.update(length.to_be_bytes());
            digest.update(value.as_bytes());
        }
    }
    let observed = Sha256Digest::from_raw_bytes(digest.finalize().into());
    if observed.as_prefixed_str() != CATALOG_DIGEST {
        return Err(incompatible("empreinte du catalogue"));
    }
    Ok(())
}

fn stable_table_ddl<'a>(name: &str, ddl: &'a str) -> Cow<'a, str> {
    if name == "resource_fences"
        && let Some((columns, options)) = ddl.rsplit_once('\n')
        && let Some(value) = options.strip_prefix(") ENGINE=InnoDB AUTO_INCREMENT=")
    {
        let (counter, suffix) = value.split_at(value.find(' ').unwrap_or(value.len()));
        if !counter.is_empty() && counter.bytes().all(|byte| byte.is_ascii_digit()) {
            return Cow::Owned(format!("{columns}\n) ENGINE=InnoDB{suffix}"));
        }
    }
    Cow::Borrowed(ddl)
}

async fn initialize_ledger(
    connection: &mut MySqlConnection,
    digest: &str,
) -> Result<u64, StoreError> {
    #[cfg(unix)]
    let owner_uid = rustix::process::geteuid().as_raw();
    #[cfg(not(unix))]
    let owner_uid = 0_u32;
    sqlx::query(
        "INSERT INTO mysql_project_ledger
         (singleton, schema_version, schema_digest, authority_generation,
          stream_id, writer_epoch, last_sequence, owner_uid, daemon_epoch,
          daemon_instance_id, boot_identity, daemon_mode, daemon_revision, daemon_started_at_ms)
         VALUES (1, ?, ?, UUID(), UUID(), 1, 0, ?, 1, UUID(), UUID(), 'ready', 0, ?)",
    )
    .bind(VERSION)
    .bind(digest)
    .bind(owner_uid)
    .bind(SystemUtcClock.now_ms().as_i64())
    .execute(connection)
    .await
    .map_err(|_| unavailable("publication de l'identité du schéma"))?;
    Ok(1)
}

async fn acquire_existing_epoch(
    connection: &mut MySqlConnection,
    digest: &str,
) -> Result<u64, StoreError> {
    let rows: Vec<(u8, i64, String, u64)> = sqlx::query_as(
        "SELECT singleton, schema_version, schema_digest, writer_epoch FROM mysql_project_ledger LIMIT 2",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| unavailable("lecture de l'identité du schéma"))?;
    let [(1, version, stored, epoch)] = rows.as_slice() else {
        return Err(incompatible("identité absente ou multiple"));
    };
    if *version != VERSION || stored != digest {
        return Err(incompatible("version ou empreinte du schéma"));
    }
    let next = epoch
        .checked_add(1)
        .ok_or_else(|| unavailable("époque saturée"))?;
    let update = sqlx::query(
        "UPDATE mysql_project_ledger SET writer_epoch = ?
         WHERE singleton = 1 AND writer_epoch = ? AND schema_version = ? AND schema_digest = ?",
    )
    .bind(next)
    .bind(*epoch)
    .bind(VERSION)
    .bind(digest)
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

fn incompatible(part: &str) -> StoreError {
    StoreError::InvariantViolation(format!(
        "Schéma MySQL de développement incompatible ({part}). Recréer la base ciblée."
    ))
}

#[cfg(test)]
mod tests {
    use super::stable_table_ddl;

    #[test]
    fn only_the_resource_fences_table_counter_is_ignored() {
        let initial = concat!(
            "CREATE TABLE `resource_fences` (\n",
            "  `id` bigint NOT NULL AUTO_INCREMENT\n",
            ") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
        );
        let advanced = initial.replace("ENGINE=InnoDB ", "ENGINE=InnoDB AUTO_INCREMENT=17 ");
        assert_eq!(stable_table_ddl("resource_fences", &advanced), initial);
        assert_eq!(stable_table_ddl("projects", &advanced), advanced);
        let changed = advanced.replace("NOT NULL AUTO_INCREMENT", "NOT NULL");
        assert_ne!(stable_table_ddl("resource_fences", &changed), initial);
        let comment = format!("{initial} COMMENT='AUTO_INCREMENT=17'");
        assert_eq!(stable_table_ddl("resource_fences", &comment), comment);
        let malformed = advanced.replace("AUTO_INCREMENT=17", "AUTO_INCREMENT=17x");
        assert_eq!(stable_table_ddl("resource_fences", &malformed), malformed);
    }
}

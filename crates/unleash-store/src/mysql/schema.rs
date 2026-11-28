// SPDX-License-Identifier: Apache-2.0
use std::collections::BTreeMap;

use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{ConnectOptions, MySqlConnection};
use unleash_domain::{ClockPort, Sha256Digest};

use super::unavailable;
use crate::{StoreError, SystemUtcClock};

const VERSION: i64 = 6;
const SCHEMA: &str = include_str!("schema.sql");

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
    if !inventory
        .iter()
        .map(|(name, collation)| (name.as_str(), collation.as_str()))
        .eq(TABLES.iter().map(|table| (table.name, table.collation)))
    {
        return Err(incompatible("inventaire des tables"));
    }
    verify_catalog(connection).await?;
    let digest = Sha256Digest::from_bytes(SCHEMA.as_bytes()).as_prefixed_str();
    if fresh {
        initialize_ledger(connection, &digest).await
    } else {
        acquire_existing_epoch(connection, &digest).await
    }
}

async fn read_inventory(
    connection: &mut MySqlConnection,
) -> Result<Vec<(String, String)>, StoreError> {
    let extras: i64 = sqlx::query_scalar(
        "SELECT CAST(EXISTS(SELECT 1 FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE())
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
    sqlx::query_as(
        "SELECT TABLE_NAME, IF(TABLE_TYPE = 'BASE TABLE' AND ENGINE = 'InnoDB',
                               COALESCE(TABLE_COLLATION, ''), '!')
         FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() ORDER BY BINARY TABLE_NAME",
    )
    .fetch_all(connection)
    .await
    .map_err(|_| unavailable("inventaire des tables"))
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

struct TableShape {
    name: &'static str,
    collation: &'static str,
    columns: &'static [&'static str],
    keys: &'static [&'static str],
    references: &'static [&'static str],
    expressions: &'static [(&'static str, &'static str)],
}

const EVENT_CAUSAL_SHAPE: &str = "(event_type = 'ProjectCreated' AND project_id IS NOT NULL AND actor_key IS NOT NULL
         AND command_id IS NOT NULL AND causation_receipt_id IS NOT NULL
         AND causation_instance_id IS NULL AND causation_event_id IS NULL)
        OR
        (event_type = 'DaemonRecoveryStarted' AND project_id IS NULL AND actor_key IS NULL
         AND command_id IS NULL AND causation_receipt_id IS NULL
         AND causation_instance_id IS NOT NULL AND causation_event_id IS NULL)
        OR
        (event_type IN ('DaemonReady','ActionOutcomeUnknown') AND project_id IS NULL AND actor_key IS NULL
         AND command_id IS NULL AND causation_receipt_id IS NULL
         AND causation_instance_id IS NULL AND causation_event_id IS NOT NULL)";

// Catalog names are in binary sort order. Column order is significant in tables and keys.
const TABLES: &[TableShape] = &[
    TableShape {
        name: "actions",
        collation: "utf8mb4_0900_bin",
        columns: &[
            "action_id char(36)! ascii_bin",
            "origin_kind enum('control_plane')! utf8mb4_0900_bin",
            "control_principal_id varchar(255)! utf8mb4_0900_bin",
            "action_type longtext! utf8mb4_0900_bin",
            "payload_hash char(71)! ascii_bin",
            "authorization_ref longtext? utf8mb4_0900_bin",
            "policy_revision bigint unsigned!",
            "resource_lease_id char(36)? ascii_bin",
            "authority_generation char(36)! ascii_bin",
            "daemon_epoch bigint unsigned!",
            "fence bigint unsigned!",
            "state enum('prepared','authorizing','approval_required','authorized','denied','dispatching','in_flight','observed_success','observed_failure','outcome_unknown','cancel_requested','cancelled')! utf8mb4_0900_bin",
            "reconcile_strategy enum('read_only_retryable','local_compare_and_set','provider_idempotency','observe_then_decide','manual_reconciliation')! utf8mb4_0900_bin",
            "provider_idempotency_key longtext? utf8mb4_0900_bin",
            "revision bigint unsigned!",
            "created_at_ms bigint!",
        ],
        keys: &[
            "PRIMARY:0:action_id",
            "action_lease:1:resource_lease_id",
            "action_principal:1:control_principal_id",
            "action_recovery:1:authority_generation,state",
        ],
        references: &[
            "action_lease:resource_lease_id:resource_leases:lease_id",
            "action_principal:control_principal_id:principals:principal_id",
        ],
        expressions: &[
            ("action_origin_known", "origin_kind <> ''"),
            ("action_state_known", "state <> ''"),
            ("action_strategy_known", "reconcile_strategy <> ''"),
            (
                "action_pre_authorization",
                "authorization_ref IS NULL OR FIELD(state,'prepared','authorizing','approval_required') = 0",
            ),
        ],
    },
    TableShape {
        name: "budget_accounts",
        collation: "utf8mb4_0900_bin",
        columns: &[
            "account_id char(36)! ascii_bin",
            "scope_type enum('global','project','provider')! utf8mb4_0900_bin",
            "scope_id longtext! utf8mb4_0900_bin",
            "currency longtext! utf8mb4_0900_bin",
            "limit_micros bigint unsigned!",
            "spent_micros bigint unsigned!",
            "reserved_micros bigint unsigned!",
            "revision bigint unsigned!",
            "scope_digest binary(32)? STORED GENERATED",
            "currency_digest binary(32)? STORED GENERATED",
        ],
        keys: &[
            "PRIMARY:0:account_id",
            "budget_scope:0:scope_type,scope_digest,currency_digest",
        ],
        references: &[],
        expressions: &[
            ("scope_digest", "unhex(sha2(scope_id,256))"),
            ("currency_digest", "unhex(sha2(currency,256))"),
            ("budget_scope_known", "scope_type <> ''"),
        ],
    },
    TableShape {
        name: "budget_reservations",
        collation: "utf8mb4_0900_bin",
        columns: &[
            "reservation_id char(36)! ascii_bin",
            "account_id char(36)! ascii_bin",
            "action_id char(36)! ascii_bin",
            "reserved_micros bigint unsigned!",
            "settled_micros bigint unsigned?",
            "state enum('held','unknown','settled','released')! utf8mb4_0900_bin",
            "pricing_version longtext! utf8mb4_0900_bin",
            "max_request_hash char(71)! ascii_bin",
        ],
        keys: &[
            "PRIMARY:0:reservation_id",
            "reservation_account_action:0:account_id,action_id",
            "reservation_action:1:action_id",
        ],
        references: &[
            "reservation_account:account_id:budget_accounts:account_id",
            "reservation_action:action_id:actions:action_id",
        ],
        expressions: &[("reservation_state_known", "state <> ''")],
    },
    TableShape {
        name: "command_receipts",
        collation: "utf8mb4_0900_ai_ci",
        columns: &[
            "actor_key binary(32)!",
            "actor_id longtext! utf8mb4_0900_ai_ci",
            "command_id char(36)! ascii_bin",
            "receipt_id char(36)! ascii_bin",
            "authority_generation char(36)! ascii_bin",
            "command_digest char(71)! ascii_bin",
            "committed_at_ms bigint!",
            "response_retained_until_ms bigint!",
            "response_json longtext! utf8mb4_0900_ai_ci",
        ],
        keys: &[
            "PRIMARY:0:actor_key,command_id",
            "receipt_cause:0:actor_key,command_id,receipt_id",
            "receipt_identity:0:receipt_id",
        ],
        references: &[],
        expressions: &[("receipt_json", "json_valid(response_json)")],
    },
    TableShape {
        name: "events",
        collation: "utf8mb4_0900_ai_ci",
        columns: &[
            "stream_id char(36)! ascii_bin",
            "sequence_number bigint unsigned!",
            "event_id char(36)! ascii_bin",
            "event_type varchar(64)! ascii_bin",
            "project_id char(36)? ascii_bin",
            "actor_key binary(32)?",
            "command_id char(36)? ascii_bin",
            "causation_receipt_id char(36)? ascii_bin",
            "causation_instance_id char(36)? ascii_bin",
            "causation_event_id char(36)? ascii_bin",
            "recorded_at_ms bigint!",
            "envelope_json longtext! utf8mb4_0900_ai_ci",
            "ready_slot tinyint? STORED GENERATED",
            "action_parent_type varchar(64)? ascii_bin STORED GENERATED",
        ],
        keys: &[
            "PRIMARY:0:stream_id,sequence_number",
            "action_recovery_parent:1:stream_id,causation_event_id,action_parent_type",
            "event_command:0:actor_key,command_id",
            "event_identity:0:event_id",
            "event_in_stream:0:stream_id,event_id",
            "event_receipt:1:actor_key,command_id,causation_receipt_id",
            "events_by_type:1:stream_id,event_type",
            "one_ready_per_start:0:stream_id,causation_event_id,ready_slot",
            "project_creation:0:project_id",
            "typed_event_in_stream:0:stream_id,event_id,event_type",
        ],
        references: &[
            "action_recovery_parent:stream_id:events:stream_id",
            "action_recovery_parent:causation_event_id:events:event_id",
            "action_recovery_parent:action_parent_type:events:event_type",
            "event_command_receipt:actor_key:command_receipts:actor_key",
            "event_command_receipt:command_id:command_receipts:command_id",
            "event_command_receipt:causation_receipt_id:command_receipts:receipt_id",
            "event_parent:stream_id:events:stream_id",
            "event_parent:causation_event_id:events:event_id",
            "event_project:project_id:projects:project_id",
        ],
        expressions: &[
            (
                "event_sequence",
                "sequence_number BETWEEN 1 AND 9007199254740991",
            ),
            ("event_json", "json_valid(envelope_json)"),
            ("ready_slot", "if(field(event_type,'DaemonReady'),1,null)"),
            (
                "action_parent_type",
                "if(field(event_type,'ActionOutcomeUnknown'),'DaemonRecoveryStarted',null)",
            ),
            ("event_causal_shape", EVENT_CAUSAL_SHAPE),
        ],
    },
    TableShape {
        name: "mysql_project_ledger",
        collation: "utf8mb4_0900_ai_ci",
        columns: &[
            "singleton tinyint unsigned!",
            "schema_version bigint!",
            "schema_digest char(71)! ascii_bin",
            "authority_generation char(36)! ascii_bin",
            "stream_id char(36)! ascii_bin",
            "writer_epoch bigint unsigned!",
            "last_sequence bigint unsigned!",
            "owner_uid int unsigned!",
            "daemon_epoch bigint unsigned!",
            "daemon_instance_id char(36)! ascii_bin",
            "boot_identity longtext! utf8mb4_0900_ai_ci",
            "daemon_mode varchar(16)! ascii_bin",
            "daemon_revision bigint unsigned!",
            "daemon_started_at_ms bigint!",
        ],
        keys: &["PRIMARY:0:singleton"],
        references: &[],
        expressions: &[
            ("ledger_singleton", "singleton = 1"),
            ("ledger_sequence", "last_sequence <= 9007199254740991"),
            (
                "ledger_epoch",
                "daemon_epoch BETWEEN 1 AND 9007199254740991",
            ),
            ("ledger_mode", "daemon_mode IN ('ready','recovering')"),
            ("ledger_revision", "daemon_revision <= 9007199254740991"),
        ],
    },
    TableShape {
        name: "principals",
        collation: "utf8mb4_0900_bin",
        columns: &[
            "principal_id varchar(255)! utf8mb4_0900_bin",
            "principal_kind varchar(16)! utf8mb4_0900_bin",
            "actor_id varchar(255)! utf8mb4_0900_bin",
            "state varchar(16)! utf8mb4_0900_bin DEFAULT active",
            "created_at_ms bigint!",
        ],
        keys: &["PRIMARY:0:principal_id", "principal_actor:0:actor_id"],
        references: &[],
        expressions: &[
            (
                "principal_type",
                "principal_kind IN ('user','service','agent','system')",
            ),
        ],
    },
    TableShape {
        name: "projects",
        collation: "utf8mb4_0900_ai_ci",
        columns: &[
            "project_id char(36)! ascii_bin",
            "name longtext! utf8mb4_0900_ai_ci",
            "weight bigint!",
            "revision bigint unsigned!",
            "created_at_ms bigint!",
            "updated_at_ms bigint!",
        ],
        keys: &["PRIMARY:0:project_id"],
        references: &[],
        expressions: &[
            ("project_weight", "weight BETWEEN 1 AND 10"),
            ("project_revision", "revision = 1"),
        ],
    },
    TableShape {
        name: "resource_fences",
        collation: "utf8mb4_0900_bin",
        columns: &[
            "fence_row_id bigint unsigned! auto_increment",
            "authority_generation char(36)! ascii_bin",
            "resource_kind longtext! utf8mb4_0900_bin",
            "resource_key longtext! utf8mb4_0900_bin",
            "last_fence bigint unsigned!",
            "kind_digest binary(32)? STORED GENERATED",
            "key_digest binary(32)? STORED GENERATED",
        ],
        keys: &[
            "PRIMARY:0:fence_row_id",
            "fence_identity:0:authority_generation,kind_digest,key_digest",
        ],
        references: &[],
        expressions: &[
            ("kind_digest", "unhex(sha2(resource_kind,256))"),
            ("key_digest", "unhex(sha2(resource_key,256))"),
        ],
    },
    TableShape {
        name: "resource_leases",
        collation: "utf8mb4_0900_bin",
        columns: &[
            "lease_id char(36)! ascii_bin",
            "authority_generation char(36)! ascii_bin",
            "resource_kind longtext! utf8mb4_0900_bin",
            "resource_key longtext! utf8mb4_0900_bin",
            "owner_type longtext! utf8mb4_0900_bin",
            "owner_id longtext! utf8mb4_0900_bin",
            "daemon_epoch bigint unsigned!",
            "fence bigint unsigned!",
            "boot_identity longtext! utf8mb4_0900_bin",
            "ttl_ms bigint unsigned!",
            "last_heartbeat_seq bigint unsigned!",
            "expires_at_ms bigint!",
            "state enum('held','suspect','reconciling','released','revoked')! utf8mb4_0900_bin",
            "kind_digest binary(32)? STORED GENERATED",
            "key_digest binary(32)? STORED GENERATED",
            "active_slot tinyint? STORED GENERATED",
        ],
        keys: &[
            "PRIMARY:0:lease_id",
            "one_active_lease:0:authority_generation,kind_digest,key_digest,active_slot",
        ],
        references: &[
            "lease_fence:authority_generation:resource_fences:authority_generation",
            "lease_fence:kind_digest:resource_fences:kind_digest",
            "lease_fence:key_digest:resource_fences:key_digest",
        ],
        expressions: &[
            ("kind_digest", "unhex(sha2(resource_kind,256))"),
            ("key_digest", "unhex(sha2(resource_key,256))"),
            (
                "active_slot",
                "if(field(state,'held','suspect','reconciling'),1,null)",
            ),
            ("lease_ttl_positive", "ttl_ms > 0"),
            ("lease_state_present", "state <> ''"),
        ],
    },
];

type TableValues = BTreeMap<String, Vec<String>>;

async fn verify_catalog(connection: &mut MySqlConnection) -> Result<(), StoreError> {
    let columns = read_columns(connection).await?;
    let keys = read_indexes(connection).await?;
    let references = read_references(connection).await?;
    let expressions = read_expressions(connection).await?;
    for table in TABLES {
        for (part, observed, expected) in [
            ("colonnes", &columns, table.columns),
            ("index", &keys, table.keys),
            ("clés étrangères", &references, table.references),
        ] {
            if !observed
                .get(table.name)
                .into_iter()
                .flatten()
                .map(String::as_str)
                .eq(expected.iter().copied())
            {
                return Err(incompatible(&format!("{} ({part})", table.name)));
            }
        }
        let actual = expressions.get(table.name);
        if actual.map_or(0, BTreeMap::len) != table.expressions.len() {
            return Err(incompatible(&format!("{} (expressions)", table.name)));
        }
        for &(name, expected) in table.expressions {
            if !actual
                .and_then(|definitions| definitions.get(name))
                .is_some_and(|definition| same_expression(definition, expected))
            {
                return Err(incompatible(&format!("{} ({name})", table.name)));
            }
        }
    }
    Ok(())
}

fn group_values(rows: Vec<(String, String)>) -> TableValues {
    let mut grouped = TableValues::new();
    for (table, value) in rows {
        grouped.entry(table).or_default().push(value);
    }
    grouped
}

async fn read_columns(connection: &mut MySqlConnection) -> Result<TableValues, StoreError> {
    let rows = sqlx::query_as(
        "SELECT TABLE_NAME,
                CONCAT(COLUMN_NAME, ' ', COLUMN_TYPE, IF(IS_NULLABLE = 'NO', '!', '?'),
                       COALESCE(CONCAT(' ', COLLATION_NAME), ''),
                       IF(EXTRA = '', '', CONCAT(' ', EXTRA)),
                       COALESCE(CONCAT(' DEFAULT ', COLUMN_DEFAULT), ''))
         FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE()
         ORDER BY BINARY TABLE_NAME, ORDINAL_POSITION",
    )
    .fetch_all(connection)
    .await
    .map_err(|_| unavailable("lecture des colonnes du schéma"))?;
    Ok(group_values(rows))
}

async fn read_indexes(connection: &mut MySqlConnection) -> Result<TableValues, StoreError> {
    type IndexPart = (String, String, u64, u64, Option<String>);
    let rows: Vec<IndexPart> = sqlx::query_as(
        "SELECT TABLE_NAME, INDEX_NAME, CAST(NON_UNIQUE AS UNSIGNED), CAST(SEQ_IN_INDEX AS UNSIGNED),
                IF(EXPRESSION IS NULL AND SUB_PART IS NULL AND COLLATION = 'A' AND INDEX_TYPE = 'BTREE'
                   AND IS_VISIBLE = 'YES', COLUMN_NAME, NULL)
         FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE()
         ORDER BY BINARY TABLE_NAME, BINARY INDEX_NAME, SEQ_IN_INDEX",
    )
    .fetch_all(connection)
    .await
    .map_err(|_| unavailable("lecture des index du schéma"))?;
    let mut parts = BTreeMap::<_, Vec<String>>::new();
    for (table, name, non_unique, ordinal, column) in rows {
        let columns = parts.entry((table, name, non_unique)).or_default();
        if u64::try_from(columns.len() + 1).ok() != Some(ordinal) {
            return Err(incompatible("ordre des colonnes d'index"));
        }
        columns.push(column.ok_or_else(|| incompatible("définition d'index"))?);
    }
    let mut indexes = TableValues::new();
    for ((table, name, non_unique), columns) in parts {
        indexes
            .entry(table)
            .or_default()
            .push(format!("{name}:{non_unique}:{}", columns.join(",")));
    }
    Ok(indexes)
}

async fn read_references(connection: &mut MySqlConnection) -> Result<TableValues, StoreError> {
    let rows = sqlx::query_as(
        "SELECT k.TABLE_NAME, CONCAT(k.CONSTRAINT_NAME, ':', k.COLUMN_NAME, ':',
                 k.REFERENCED_TABLE_NAME, ':', k.REFERENCED_COLUMN_NAME,
                 IF(BINARY k.REFERENCED_TABLE_SCHEMA = BINARY DATABASE()
                    AND r.UPDATE_RULE IN ('NO ACTION', 'RESTRICT')
                    AND r.DELETE_RULE IN ('NO ACTION', 'RESTRICT'), '', '!'))
         FROM information_schema.KEY_COLUMN_USAGE k JOIN information_schema.REFERENTIAL_CONSTRAINTS r
           ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME
          AND r.TABLE_NAME = k.TABLE_NAME
         WHERE k.TABLE_SCHEMA = DATABASE() AND k.REFERENCED_TABLE_NAME IS NOT NULL
         ORDER BY BINARY k.TABLE_NAME, BINARY k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
    )
    .fetch_all(connection)
    .await
    .map_err(|_| unavailable("lecture des clés étrangères du schéma"))?;
    Ok(group_values(rows))
}

async fn read_expressions(
    connection: &mut MySqlConnection,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, StoreError> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT TABLE_NAME, COLUMN_NAME, GENERATION_EXPRESSION FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = DATABASE() AND GENERATION_EXPRESSION <> ''
         UNION ALL
         SELECT t.TABLE_NAME, t.CONSTRAINT_NAME, IF(t.ENFORCED = 'YES', c.CHECK_CLAUSE, '!')
         FROM information_schema.TABLE_CONSTRAINTS t JOIN information_schema.CHECK_CONSTRAINTS c
           ON c.CONSTRAINT_SCHEMA = t.CONSTRAINT_SCHEMA AND c.CONSTRAINT_NAME = t.CONSTRAINT_NAME
         WHERE t.TABLE_SCHEMA = DATABASE() AND t.CONSTRAINT_TYPE = 'CHECK'",
    )
    .fetch_all(connection)
    .await
    .map_err(|_| unavailable("lecture des expressions du schéma"))?;
    let mut expressions = BTreeMap::<_, BTreeMap<_, _>>::new();
    for (table, name, definition) in rows {
        if expressions
            .entry(table)
            .or_default()
            .insert(name, definition)
            .is_some()
        {
            return Err(incompatible("nom d'expression en double"));
        }
    }
    Ok(expressions)
}

fn same_expression(actual: &str, expected: &str) -> bool {
    let (Some(actual), Some(expected)) = (tokens(actual), tokens(expected)) else {
        return false;
    };
    let (Some(left), Some(right)) = (predicate(&actual), predicate(&expected)) else {
        return false;
    };
    left == right
}

// MySQL quotes identifiers and may prefix literals with their character set. Only
// normalize this catalog syntax, keeping the string contents byte-for-byte.
fn tokens(mut sql: &str) -> Option<Vec<String>> {
    if sql.len() > 8192 {
        return None;
    }
    let mut result = Vec::new();
    while !sql.trim_start().is_empty() {
        sql = sql.trim_start();
        if let Some(rest) = ["_utf8mb4", "_ascii"].into_iter().find_map(|prefix| {
            sql.strip_prefix(prefix)
                .filter(|tail| tail.starts_with('\'') || tail.starts_with("\\'"))
        }) {
            sql = rest;
        }
        if sql.starts_with('\'') || sql.starts_with("\\'") {
            let (literal, tail) = take_literal(sql)?;
            result.push(format!("'{literal}'"));
            sql = tail;
        } else if let Some(quoted) = sql.strip_prefix('`') {
            let (identifier, tail) = quoted.split_once('`')?;
            if identifier.is_empty()
                || !identifier
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return None;
            }
            result.push(identifier.to_ascii_lowercase());
            sql = tail;
        } else if let Some(op) = ["<>", "<=", ">=", "(", ")", ",", "=", "<", ">"]
            .into_iter()
            .find(|&op| sql.starts_with(op))
        {
            result.push(op.to_owned());
            sql = sql.strip_prefix(op)?;
        } else {
            let size = sql
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
                .count();
            if size == 0 {
                return None;
            }
            result.push(sql.get(..size)?.to_ascii_lowercase());
            sql = sql.get(size..)?;
        }
        if result.len() > 512 {
            return None;
        }
    }
    Some(result)
}

fn take_literal(sql: &str) -> Option<(&str, &str)> {
    if let Some(escaped) = sql.strip_prefix("\\'") {
        // The 8.4 catalog may escape the delimiters around these enum values.
        let (literal, tail) = escaped.split_once("\\'")?;
        return literal
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            .then_some((literal, tail));
    }
    let quoted = sql.strip_prefix('\'')?;
    let mut chars = quoted.char_indices().peekable();
    while let Some((offset, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next()?;
            }
            '\'' if chars.next_if(|(_, next)| *next == '\'').is_none() => {
                return Some((quoted.get(..offset)?, quoted.get(offset + 1..)?));
            }
            _ => {}
        }
    }
    None
}

#[derive(PartialEq, Eq)]
enum Predicate<'a> {
    Or(Vec<Predicate<'a>>),
    And(Vec<Predicate<'a>>),
    Atom(&'a [String]),
}

// The catalog adds parentheses around predicates. Compare the Boolean groups
// with SQL precedence, leaving function arguments and each comparison intact.
fn predicate(mut words: &[String]) -> Option<Predicate<'_>> {
    while words.first()?.as_str() == "(" {
        let mut depth = 0_u32;
        let mut last = None;
        for (i, word) in words.iter().enumerate() {
            match word.as_str() {
                "(" => depth += 1,
                ")" => depth = depth.checked_sub(1)?,
                _ => {}
            }
            if depth == 0 {
                last = Some(i);
                break;
            }
        }
        if last? + 1 != words.len() {
            break;
        }
        words = words.split_first()?.1.split_last()?.1;
    }
    for operator in ["or", "and"] {
        let mut depth = 0_u32;
        let mut last = 0;
        let mut children = Vec::new();
        for (i, word) in words.iter().enumerate() {
            match word.as_str() {
                "(" => depth += 1,
                ")" => depth = depth.checked_sub(1)?,
                token if depth == 0 && token == operator => {
                    children.push(predicate(words.get(last..i)?)?);
                    last = i + 1;
                }
                _ => {}
            }
        }
        if depth != 0 {
            return None;
        }
        if !children.is_empty() {
            children.push(predicate(words.get(last..)?)?);
            return Some(if operator == "or" {
                Predicate::Or(children)
            } else {
                Predicate::And(children)
            });
        }
    }
    Some(Predicate::Atom(words))
}

#[cfg(test)]
mod tests {
    use super::{EVENT_CAUSAL_SHAPE, same_expression};

    #[test]
    fn mysql_expression_preserves_literal_bytes() {
        assert!(same_expression(
            "if(field(`state`,_utf8mb4'held',_utf8mb4'suspect',_utf8mb4'reconciling'),1,NULL)",
            "if(field(state,'held','suspect','reconciling'),1,null)"
        ));
        let observed = "(`state` = _utf8mb4'held_utf8mb4')";
        assert!(
            !same_expression(observed, "state='held'"),
            "different SQL literal values must remain different"
        );
        assert!(same_expression(observed, "state='held_utf8mb4'"));
        assert!(same_expression(
            r"(`state` = _utf8mb4'Hold\' A'' B_été')",
            r"state='Hold\' A'' B_été'"
        ));
        assert!(same_expression(
            r"if(field(`state`,_utf8mb4\'held\',_utf8mb4\'suspect\',_utf8mb4\'reconciling\'),1,NULL)",
            "if(field(state,'held','suspect','reconciling'),1,null)"
        ));
        assert!(same_expression(
            r"(`state` <> _utf8mb4\'\')",
            "state<>''"
        ));
        assert!(!same_expression(
            r"(`state` <> _utf8mb4\'_utf8mb4\')",
            "state<>''"
        ));
    }

    #[test]
    fn mysql_catalog_keeps_literal_bytes_and_boolean_groups() {
        assert!(same_expression(
            r"((a = _utf8mb4\'DaemonReady\') or ((b is null) and (c is not null)))",
            "a = 'DaemonReady' OR (b IS NULL AND c IS NOT NULL)"
        ));
        assert!(!same_expression("a = 'daemonready'", "a = 'DaemonReady'"));
        assert!(!same_expression("(a OR b) AND c", "a OR (b AND c)"));
        assert!(EVENT_CAUSAL_SHAPE.contains("ProjectCreated"));
        assert!(EVENT_CAUSAL_SHAPE.contains("DaemonRecoveryStarted"));
        assert!(EVENT_CAUSAL_SHAPE.contains("DaemonReady"));
        assert!(EVENT_CAUSAL_SHAPE.contains("ActionOutcomeUnknown"));
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Add the two lease tables to a qualified V4 ledger under its writer lock.

use sqlx::MySqlConnection;

use super::interrupted;
use crate::StoreError;

pub(super) const VERSION: i64 = 5;
pub(super) const TABLES: [&str; 3] = [
    "mysql_schema_migrations",
    "resource_fences",
    "resource_leases",
];
const MIGRATION: &str = include_str!("v5_recovery_leases.sql");

pub(super) async fn qualify(
    connection: &mut MySqlConnection,
    tables: &[(String, String)],
    version: i64,
    source: &str,
    target: &str,
    epoch: u64,
) -> Result<(), StoreError> {
    let [journal, fences, leases] =
        TABLES.map(|name| tables.iter().any(|(table, _)| table == name));
    if (!journal && fences)
        || (!fences && leases)
        || (version == VERSION && !(journal && fences && leases))
    {
        return Err(interrupted());
    }
    let definitions: Vec<_> = MIGRATION
        .split_terminator(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .collect();
    let &[journal_ddl, fences_ddl, leases_ddl] = definitions.as_slice() else {
        return Err(interrupted());
    };
    if !journal {
        create_table(connection, journal_ddl).await?;
    }
    verify_table(connection, &JOURNAL).await?;

    let history: Vec<(i64, String, String, u8)> = sqlx::query_as(
        "SELECT version, source_digest, target_digest, completed_steps FROM mysql_schema_migrations",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| interrupted())?;
    let mut completed = match history.as_slice() {
        [(VERSION, from, to, steps)] if from == source && to == target && *steps <= 2 => *steps,
        [] if version == 4 && !fences && !leases => {
            sqlx::query("INSERT INTO mysql_schema_migrations VALUES (?, ?, ?, 0)")
                .bind(VERSION)
                .bind(source)
                .bind(target)
                .execute(&mut *connection)
                .await
                .map_err(|_| interrupted())?;
            0
        }
        _ => return Err(interrupted()),
    };
    // DDL commits before a progress update. Only the next physical table may be ahead.
    let physical = u8::from(fences) + u8::from(leases);
    if physical < completed || physical > completed + 1 || (version == VERSION && completed != 2) {
        return Err(interrupted());
    }
    for (step, present, shape, ddl) in [
        (1, fences, &FENCES, fences_ddl),
        (2, leases, &LEASES, leases_ddl),
    ] {
        if !present {
            create_table(connection, ddl).await?;
        }
        verify_table(connection, shape).await?;
        if completed < step {
            let updated = sqlx::query(
                "UPDATE mysql_schema_migrations SET completed_steps = ?
                 WHERE version = ? AND source_digest = ? AND target_digest = ? AND completed_steps = ?",
            )
            .bind(step)
            .bind(VERSION)
            .bind(source)
            .bind(target)
            .bind(completed)
            .execute(&mut *connection)
            .await
            .map_err(|_| interrupted())?;
            if updated.rows_affected() != 1 {
                return Err(interrupted());
            }
            completed = step;
        }
    }
    if version == 4 {
        let published = sqlx::query(
            "UPDATE mysql_project_ledger SET schema_version = ?, schema_digest = ?
             WHERE singleton = 1 AND schema_version = 4 AND schema_digest = ? AND writer_epoch = ?",
        )
        .bind(VERSION)
        .bind(target)
        .bind(source)
        .bind(epoch)
        .execute(connection)
        .await
        .map_err(|_| interrupted())?;
        if published.rows_affected() != 1 {
            return Err(interrupted());
        }
    }
    Ok(())
}

async fn create_table(
    connection: &mut MySqlConnection,
    ddl: &'static str,
) -> Result<(), StoreError> {
    sqlx::raw_sql(ddl)
        .execute(connection)
        .await
        .map_err(|_| interrupted())?;
    Ok(())
}

struct TableShape {
    name: &'static str,
    columns: &'static [&'static str],
    indexes: &'static [&'static str],
    expressions: &'static [(&'static str, &'static str)],
    references: &'static [&'static str],
}

const JOURNAL: TableShape = TableShape {
    name: "mysql_schema_migrations",
    columns: &[
        "version bigint!",
        "source_digest char(71)! ascii_bin",
        "target_digest char(71)! ascii_bin",
        "completed_steps tinyint unsigned!",
    ],
    indexes: &["PRIMARY:0:version"],
    expressions: &[],
    references: &[],
};

const FENCES: TableShape = TableShape {
    name: "resource_fences",
    columns: &[
        "fence_row_id bigint unsigned! auto_increment",
        "authority_generation char(36)! ascii_bin",
        "resource_kind longtext! utf8mb4_0900_bin",
        "resource_key longtext! utf8mb4_0900_bin",
        "last_fence bigint unsigned!",
        "kind_digest binary(32)? STORED GENERATED",
        "key_digest binary(32)? STORED GENERATED",
    ],
    indexes: &[
        "PRIMARY:0:fence_row_id",
        "fence_identity:0:authority_generation,kind_digest,key_digest",
    ],
    expressions: &[
        ("key_digest", "unhex(sha2(resource_key,256))"),
        ("kind_digest", "unhex(sha2(resource_kind,256))"),
    ],
    references: &[],
};

const LEASES: TableShape = TableShape {
    name: "resource_leases",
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
    indexes: &[
        "PRIMARY:0:lease_id",
        "one_active_lease:0:authority_generation,kind_digest,key_digest,active_slot",
    ],
    expressions: &[
        (
            "active_slot",
            "if(field(state,'held','suspect','reconciling'),1,null)",
        ),
        ("key_digest", "unhex(sha2(resource_key,256))"),
        ("kind_digest", "unhex(sha2(resource_kind,256))"),
        ("lease_state_present", "state<>''"),
        ("lease_ttl_positive", "ttl_ms>0"),
    ],
    references: &[
        "lease_fence:authority_generation:resource_fences:authority_generation:RESTRICT:RESTRICT",
        "lease_fence:kind_digest:resource_fences:kind_digest:RESTRICT:RESTRICT",
        "lease_fence:key_digest:resource_fences:key_digest:RESTRICT:RESTRICT",
    ],
};

async fn verify_table(
    connection: &mut MySqlConnection,
    shape: &TableShape,
) -> Result<(), StoreError> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT CONCAT(c.COLUMN_NAME, ' ', c.COLUMN_TYPE, IF(c.IS_NULLABLE = 'NO', '!', '?'),
                COALESCE(CONCAT(' ', c.COLLATION_NAME), ''), IF(c.EXTRA = '', '', CONCAT(' ', c.EXTRA)))
         FROM information_schema.COLUMNS c JOIN information_schema.TABLES t
           ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME
         WHERE c.TABLE_SCHEMA = DATABASE() AND c.TABLE_NAME = ? AND t.ENGINE = 'InnoDB'
           AND t.TABLE_COLLATION = 'utf8mb4_0900_bin' ORDER BY c.ORDINAL_POSITION",
    )
    .bind(shape.name)
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| interrupted())?;
    if columns != shape.columns {
        return Err(mismatch(shape, "colonnes"));
    }
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT CONCAT(INDEX_NAME, ':', NON_UNIQUE, ':', GROUP_CONCAT(
                 IF(SUB_PART IS NULL AND COLLATION = 'A' AND INDEX_TYPE = 'BTREE'
                    AND IS_VISIBLE = 'YES', COLUMN_NAME, '!') ORDER BY SEQ_IN_INDEX))
         FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?
         GROUP BY INDEX_NAME, NON_UNIQUE ORDER BY BINARY INDEX_NAME",
    )
    .bind(shape.name)
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| interrupted())?;
    if indexes != shape.indexes {
        return Err(mismatch(shape, "index"));
    }
    let expressions: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, definition FROM (
            SELECT COLUMN_NAME AS name, GENERATION_EXPRESSION AS definition
            FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?
              AND GENERATION_EXPRESSION <> ''
            UNION ALL
            SELECT t.CONSTRAINT_NAME, IF(t.ENFORCED = 'YES', c.CHECK_CLAUSE, '!')
            FROM information_schema.TABLE_CONSTRAINTS t JOIN information_schema.CHECK_CONSTRAINTS c
              ON t.CONSTRAINT_SCHEMA = c.CONSTRAINT_SCHEMA AND t.CONSTRAINT_NAME = c.CONSTRAINT_NAME
            WHERE t.TABLE_SCHEMA = DATABASE() AND t.TABLE_NAME = ? AND t.CONSTRAINT_TYPE = 'CHECK'
         ) AS expressions ORDER BY BINARY name",
    )
    .bind(shape.name)
    .bind(shape.name)
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| interrupted())?;
    if expressions.len() != shape.expressions.len()
        || !expressions
            .iter()
            .zip(shape.expressions)
            .all(|((name, sql), (wanted, expression))| {
                name.as_str() == *wanted && matches_expression(sql, expression)
            })
    {
        return Err(mismatch(shape, "expressions"));
    }
    let references: Vec<String> = sqlx::query_scalar(
        "SELECT CONCAT_WS(':', k.CONSTRAINT_NAME, k.COLUMN_NAME,
                IF(k.REFERENCED_TABLE_SCHEMA = DATABASE(), k.REFERENCED_TABLE_NAME, '!'),
                k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE)
         FROM information_schema.KEY_COLUMN_USAGE k JOIN information_schema.REFERENTIAL_CONSTRAINTS r
           ON k.CONSTRAINT_SCHEMA = r.CONSTRAINT_SCHEMA AND k.CONSTRAINT_NAME = r.CONSTRAINT_NAME
         WHERE k.TABLE_SCHEMA = DATABASE() AND k.TABLE_NAME = ? AND k.REFERENCED_TABLE_NAME IS NOT NULL
         ORDER BY BINARY k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
    )
    .bind(shape.name)
    .fetch_all(connection)
    .await
    .map_err(|_| interrupted())?;
    if references != shape.references {
        return Err(mismatch(shape, "clés étrangères"));
    }
    Ok(())
}

fn matches_expression(observed: &str, expected: &str) -> bool {
    // MySQL quotes identifiers and annotates string literals with the column charset.
    let mut canonical = String::with_capacity(observed.len());
    let mut chars = observed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if !copy_literal(&mut chars, &mut canonical) {
                return false;
            }
        } else if ch == '`' {
            while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_') {
                canonical.push(c.to_ascii_lowercase());
            }
            if chars.next() != Some('`') {
                return false;
            }
        } else if ch.is_ascii_alphanumeric() || ch == '_' {
            let start = canonical.len();
            canonical.push(ch.to_ascii_lowercase());
            while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_') {
                canonical.push(c.to_ascii_lowercase());
            }
            if canonical.get(start..) == Some("_utf8mb4") && chars.peek() == Some(&'\'') {
                canonical.truncate(start);
            }
        } else if !ch.is_ascii_whitespace() {
            canonical.push(ch.to_ascii_lowercase());
        }
    }
    canonical == expected
        || canonical.strip_prefix('(').and_then(|s| s.strip_suffix(')')) == Some(expected)
}

fn copy_literal(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, output: &mut String) -> bool {
    output.push('\'');
    while let Some(ch) = chars.next() {
        output.push(ch);
        if ch == '\\' {
            let Some(escaped) = chars.next() else {
                return false;
            };
            output.push(escaped);
        } else if ch == '\'' {
            if chars.next_if_eq(&'\'').is_none() {
                return true;
            }
            output.push('\'');
        }
    }
    false
}

fn mismatch(shape: &TableShape, part: &str) -> StoreError {
    StoreError::MigrationInterrupted {
        version: VERSION,
        detail: format!("structure de {} divergente ({part})", shape.name),
    }
}

#[cfg(test)]
mod tests {
    use super::matches_expression;

    #[test]
    fn mysql_expression_preserves_literal_bytes() {
        assert!(matches_expression(
            "if(field(`state`,_utf8mb4'held',_utf8mb4'suspect',_utf8mb4'reconciling'),1,NULL)",
            "if(field(state,'held','suspect','reconciling'),1,null)"
        ));
        let observed = "(`state` = _utf8mb4'held_utf8mb4')";
        assert!(
            !matches_expression(observed, "state='held'"),
            "different SQL literal values must remain different"
        );
        assert!(matches_expression(observed, "state='held_utf8mb4'"));
        assert!(matches_expression(
            r"(`state` = _utf8mb4'Hold\' A'' B_été')",
            r"state='Hold\' A'' B_été'"
        ));
    }
}

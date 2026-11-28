// SPDX-License-Identifier: Apache-2.0
//! Qualify the recovery action and budget projections and their causal journal.

use std::collections::BTreeMap;

use sqlx::MySqlConnection;

use crate::StoreError;

pub(super) const VERSION: i64 = 6;
pub(super) const TABLES: [&str; 3] = ["actions", "budget_accounts", "budget_reservations"];
const DDL: &str = include_str!("v6_recovery_actions.sql");
const LAST_STEP: u8 = 4;

fn divergent(detail: &str) -> StoreError {
    StoreError::MigrationInterrupted {
        version: VERSION,
        detail: detail.to_owned(),
    }
}

pub(super) async fn verify_legacy_events(
    connection: &mut MySqlConnection,
) -> Result<(), StoreError> {
    verify_table(connection, &events_shape(false)).await
}

pub(super) async fn qualify(
    connection: &mut MySqlConnection,
    tables: &[(String, String)],
    version: i64,
    source: &str,
    target: &str,
    epoch: u64,
) -> Result<(), StoreError> {
    let [actions, accounts, reservations] =
        TABLES.map(|name| tables.iter().any(|(table, _)| table == name));
    let changed: i64 = sqlx::query_scalar(
        "SELECT CAST(COUNT(*) AS SIGNED) FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'events' AND COLUMN_NAME = 'ready_slot'",
    )
    .fetch_one(&mut *connection)
    .await
    .map_err(|_| divergent("catalogue du journal"))?;
    let present = [actions, accounts, reservations, changed == 1];
    let physical = u8::try_from(present.iter().take_while(|p| **p).count())
        .map_err(|_| divergent("progression physique V6"))?;
    if present.iter().skip(usize::from(physical)).any(|p| *p) {
        return Err(divergent("étapes physiques V6 hors séquence"));
    }
    let history: Option<(String, String, u8)> = sqlx::query_as(
        "SELECT source_digest, target_digest, completed_steps FROM mysql_schema_migrations WHERE version = ?",
    )
    .bind(VERSION)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|_| divergent("lecture du journal V6"))?;
    let completed = match &history {
        Some((from, to, n)) if from == source && to == target && *n <= LAST_STEP => *n,
        None if version < VERSION && physical == 0 => 0,
        _ => return Err(divergent("historique V6 divergent")),
    };
    if physical < completed
        || physical > completed + 1
        || (version == VERSION && completed != LAST_STEP)
    {
        return Err(divergent("progression V6 divergente"));
    }
    // The ALTER is atomic, including the legacy checks, the new foreign key and
    // the replacement unique index. A single marker never qualifies either layout.
    verify_table(connection, &events_shape(changed == 1)).await?;
    let shapes = [action_shape(), account_shape(), reservation_shape()];
    for shape in shapes.iter().take(usize::from(physical)) {
        verify_table(connection, shape).await?;
    }
    if history.is_none() {
        sqlx::query("INSERT INTO mysql_schema_migrations VALUES (?, ?, ?, 0)")
            .bind(VERSION)
            .bind(source)
            .bind(target)
            .execute(&mut *connection)
            .await
            .map_err(|_| divergent("initialisation du journal V6"))?;
    }
    let statements: Vec<_> = DDL
        .split_terminator(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if statements.len() != usize::from(LAST_STEP) {
        return Err(divergent("définitions V6 incomplètes"));
    }
    for (index, statement) in statements
        .into_iter()
        .enumerate()
        .skip(usize::from(completed))
    {
        let step = u8::try_from(index + 1).map_err(|_| divergent("étape V6 invalide"))?;
        if step > physical {
            sqlx::raw_sql(statement)
                .execute(&mut *connection)
                .await
                .map_err(|_| divergent(&format!("DDL V6 à l'étape {step}")))?;
            match shapes.get(index) {
                Some(shape) => verify_table(connection, shape).await?,
                None => verify_table(connection, &events_shape(true)).await?,
            }
        }
        record_step(connection, source, target, step).await?;
    }
    if version < VERSION {
        let published = sqlx::query(
            "UPDATE mysql_project_ledger SET schema_version = ?, schema_digest = ?
             WHERE singleton = 1 AND schema_version = ? AND schema_digest = ? AND writer_epoch = ?",
        )
        .bind(VERSION)
        .bind(target)
        .bind(super::v5::VERSION)
        .bind(source)
        .bind(epoch)
        .execute(connection)
        .await
        .map_err(|_| divergent("publication de V6"))?;
        if published.rows_affected() != 1 {
            return Err(divergent("publication V6 périmée"));
        }
    }
    Ok(())
}

async fn record_step(
    connection: &mut MySqlConnection,
    source: &str,
    target: &str,
    step: u8,
) -> Result<(), StoreError> {
    let updated = sqlx::query(
        "UPDATE mysql_schema_migrations SET completed_steps = ?
         WHERE version = ? AND source_digest = ? AND target_digest = ? AND completed_steps = ?",
    )
    .bind(step)
    .bind(VERSION)
    .bind(source)
    .bind(target)
    .bind(step - 1)
    .execute(connection)
    .await
    .map_err(|_| divergent("enregistrement de l'étape V6"))?;
    if updated.rows_affected() != 1 {
        return Err(divergent("étape du journal V6 périmée"));
    }
    Ok(())
}

struct Shape {
    name: &'static str,
    columns: Vec<&'static str>,
    keys: Vec<&'static str>,
    references: Vec<&'static str>,
    expressions: Vec<(&'static str, &'static str)>,
}

fn action_shape() -> Shape {
    Shape {
        name: "actions",
        columns: vec![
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
        keys: vec![
            "PRIMARY:0:action_id",
            "action_principal:1:control_principal_id",
            "action_lease:1:resource_lease_id",
            "action_recovery:1:authority_generation,state",
        ],
        references: vec![
            "action_principal:control_principal_id:principals:principal_id",
            "action_lease:resource_lease_id:resource_leases:lease_id",
        ],
        expressions: vec![
            ("action_origin_known", "origin_kind <> ''"),
            ("action_state_known", "state <> ''"),
            ("action_strategy_known", "reconcile_strategy <> ''"),
            (
                "action_pre_authorization",
                "authorization_ref IS NULL OR FIELD(state,'prepared','authorizing','approval_required') = 0",
            ),
        ],
    }
}

fn account_shape() -> Shape {
    Shape {
        name: "budget_accounts",
        columns: vec![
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
        keys: vec![
            "PRIMARY:0:account_id",
            "budget_scope:0:scope_type,scope_digest,currency_digest",
        ],
        references: vec![],
        expressions: vec![
            ("scope_digest", "unhex(sha2(scope_id,256))"),
            ("currency_digest", "unhex(sha2(currency,256))"),
            ("budget_scope_known", "scope_type <> ''"),
        ],
    }
}

fn reservation_shape() -> Shape {
    Shape {
        name: "budget_reservations",
        columns: vec![
            "reservation_id char(36)! ascii_bin",
            "account_id char(36)! ascii_bin",
            "action_id char(36)! ascii_bin",
            "reserved_micros bigint unsigned!",
            "settled_micros bigint unsigned?",
            "state enum('held','unknown','settled','released')! utf8mb4_0900_bin",
            "pricing_version longtext! utf8mb4_0900_bin",
            "max_request_hash char(71)! ascii_bin",
        ],
        keys: vec![
            "PRIMARY:0:reservation_id",
            "reservation_action:1:action_id",
            "reservation_account_action:0:account_id,action_id",
        ],
        references: vec![
            "reservation_account:account_id:budget_accounts:account_id",
            "reservation_action:action_id:actions:action_id",
        ],
        expressions: vec![("reservation_state_known", "state <> ''")],
    }
}

fn events_shape(migrated: bool) -> Shape {
    let mut shape = Shape {
        name: "events",
        columns: vec![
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
            "envelope_json longtext! table_default",
        ],
        keys: vec![
            "PRIMARY:0:stream_id,sequence_number",
            "event_identity:0:event_id",
            "event_in_stream:0:stream_id,event_id",
            "project_creation:0:project_id",
            "event_command:0:actor_key,command_id",
            "events_by_type:1:stream_id,event_type",
            "receipt_fk_index:1:actor_key,command_id,causation_receipt_id",
        ],
        references: vec![
            "events_ibfk_1:project_id:projects:project_id",
            "events_ibfk_2:actor_key:command_receipts:actor_key",
            "events_ibfk_2:command_id:command_receipts:command_id",
            "events_ibfk_2:causation_receipt_id:command_receipts:receipt_id",
            "events_ibfk_3:stream_id:events:stream_id",
            "events_ibfk_3:causation_event_id:events:event_id",
        ],
        expressions: vec![
            (
                "events_chk_1",
                "sequence_number BETWEEN 1 AND 9007199254740991",
            ),
            ("events_chk_2", "json_valid(envelope_json)"),
        ],
    };
    let (ddl, marker, constraint) = if migrated {
        shape.columns.extend([
            "ready_slot tinyint? STORED GENERATED",
            "action_parent_type varchar(64)? ascii_bin STORED GENERATED",
        ]);
        shape.keys.extend([
            "one_ready_per_start:0:stream_id,causation_event_id,ready_slot",
            "typed_event_in_stream:0:stream_id,event_id,event_type",
            "action_recovery_parent:1:stream_id,causation_event_id,action_parent_type",
        ]);
        shape.references.extend([
            "action_recovery_parent:stream_id:events:stream_id",
            "action_recovery_parent:causation_event_id:events:event_id",
            "action_recovery_parent:action_parent_type:events:event_type",
        ]);
        shape.expressions.extend([
            ("ready_slot", "if(field(event_type,'DaemonReady'),1,null)"),
            (
                "action_parent_type",
                "if(field(event_type,'ActionOutcomeUnknown'),'DaemonRecoveryStarted',null)",
            ),
        ]);
        (
            DDL,
            "ADD CONSTRAINT event_causal_shape CHECK (",
            "event_causal_shape",
        )
    } else {
        shape
            .keys
            .push("recovery_completion:0:stream_id,causation_event_id");
        (
            super::V4_SCHEMA,
            "REFERENCES events(stream_id, event_id),\n    CHECK (",
            "events_chk_3",
        )
    };
    // Both immutable DDL files end with this constraint. The outer parentheses
    // differ only because one is CREATE TABLE and the other is ALTER TABLE.
    let expression = ddl
        .split_once(marker)
        .and_then(|(_, tail)| {
            if migrated {
                tail.trim_end().strip_suffix(");")
            } else {
                tail.split_once("\n    )\n) ENGINE").map(|(body, _)| body)
            }
        })
        .unwrap_or("");
    shape.expressions.push((constraint, expression));
    shape
}

async fn verify_table(connection: &mut MySqlConnection, shape: &Shape) -> Result<(), StoreError> {
    let mismatch =
        |part: &str| divergent(&format!("structure de {} divergente ({part})", shape.name));
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT CONCAT(c.COLUMN_NAME, ' ', c.COLUMN_TYPE, IF(c.IS_NULLABLE = 'NO', '!', '?'),
                CASE WHEN c.TABLE_NAME = 'events' AND c.COLUMN_NAME = 'envelope_json'
                          AND c.COLLATION_NAME = t.TABLE_COLLATION THEN ' table_default'
                     ELSE COALESCE(CONCAT(' ', c.COLLATION_NAME), '') END,
                IF(c.EXTRA = '', '', CONCAT(' ', c.EXTRA)), IF(c.COLUMN_DEFAULT IS NULL, '', ' DEFAULT'))
         FROM information_schema.COLUMNS c JOIN information_schema.TABLES t
           ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME
         WHERE c.TABLE_SCHEMA = DATABASE() AND c.TABLE_NAME = ? AND t.ENGINE = 'InnoDB'
           AND ((c.TABLE_NAME = 'events' AND t.TABLE_COLLATION LIKE 'utf8mb4%')
                OR t.TABLE_COLLATION = 'utf8mb4_0900_bin') ORDER BY c.ORDINAL_POSITION",
    )
    .bind(shape.name)
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| mismatch("colonnes"))?;
    if columns != shape.columns {
        return Err(mismatch("colonnes"));
    }
    verify_keys(connection, shape).await?;
    let references: Vec<String> = sqlx::query_scalar(
        "SELECT CONCAT(k.CONSTRAINT_NAME, ':', k.COLUMN_NAME, ':', k.REFERENCED_TABLE_NAME, ':',
                k.REFERENCED_COLUMN_NAME, IF(k.REFERENCED_TABLE_SCHEMA = DATABASE()
                AND r.UPDATE_RULE IN ('NO ACTION','RESTRICT') AND r.DELETE_RULE IN ('NO ACTION','RESTRICT'),
                '', '!')) FROM information_schema.KEY_COLUMN_USAGE k JOIN information_schema.REFERENTIAL_CONSTRAINTS r
                ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME
         WHERE k.TABLE_SCHEMA = DATABASE() AND k.TABLE_NAME = ? AND k.REFERENCED_TABLE_NAME IS NOT NULL
         ORDER BY BINARY k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
    )
    .bind(shape.name)
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| mismatch("clés étrangères"))?;
    let mut expected = shape.references.clone();
    // Keep the declaration order of each composite foreign key.
    expected.sort_by_key(|&line| line.split(':').next());
    if references != expected {
        return Err(mismatch("clés étrangères"));
    }
    let expressions: Vec<(String, String)> = sqlx::query_as(
        "SELECT COLUMN_NAME, GENERATION_EXPRESSION FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND GENERATION_EXPRESSION <> ''
         UNION ALL SELECT t.CONSTRAINT_NAME, IF(t.ENFORCED = 'YES', c.CHECK_CLAUSE, '!')
         FROM information_schema.TABLE_CONSTRAINTS t JOIN information_schema.CHECK_CONSTRAINTS c
           ON c.CONSTRAINT_SCHEMA = t.CONSTRAINT_SCHEMA AND c.CONSTRAINT_NAME = t.CONSTRAINT_NAME
         WHERE t.TABLE_SCHEMA = DATABASE() AND t.TABLE_NAME = ? AND t.CONSTRAINT_TYPE = 'CHECK'",
    )
    .bind(shape.name)
    .bind(shape.name)
    .fetch_all(connection)
    .await
    .map_err(|_| mismatch("expressions"))?;
    if expressions.len() != shape.expressions.len() {
        return Err(mismatch("nombre d'expressions"));
    }
    let expected: BTreeMap<_, _> = shape.expressions.iter().copied().collect();
    let mut observed: BTreeMap<_, _> = expressions.into_iter().collect();
    for (name, definition) in expected {
        if !observed
            .remove(name)
            .is_some_and(|actual| same_expression(&actual, definition))
        {
            return Err(mismatch(name));
        }
    }
    if !observed.is_empty() {
        return Err(mismatch("expressions supplémentaires"));
    }
    Ok(())
}

async fn verify_keys(connection: &mut MySqlConnection, shape: &Shape) -> Result<(), StoreError> {
    let mismatch = || divergent(&format!("structure de {} divergente (index)", shape.name));
    let rows: Vec<(String, u64, u64, Option<String>)> = sqlx::query_as(
        "SELECT INDEX_NAME, CAST(NON_UNIQUE AS UNSIGNED), CAST(SEQ_IN_INDEX AS UNSIGNED),
                IF(EXPRESSION IS NULL AND SUB_PART IS NULL AND COLLATION = 'A' AND INDEX_TYPE = 'BTREE'
                   AND IS_VISIBLE = 'YES', COLUMN_NAME, NULL)
         FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?
         ORDER BY BINARY INDEX_NAME, SEQ_IN_INDEX",
    )
    .bind(shape.name)
    .fetch_all(connection)
    .await
    .map_err(|_| mismatch())?;
    let mut parts = BTreeMap::<_, Vec<_>>::new();
    for (name, non_unique, ordinal, column) in rows {
        let key = parts.entry((name, non_unique)).or_default();
        if u64::try_from(key.len() + 1).ok() != Some(ordinal) {
            return Err(mismatch());
        }
        key.push(column.ok_or_else(mismatch)?);
    }
    let mut actual = Vec::new();
    for ((name, non_unique), columns) in parts {
        let columns = columns.join(",");
        // InnoDB supplies the name of the legacy receipt-FK index.
        let name =
            if shape.name == "events" && columns == "actor_key,command_id,causation_receipt_id" {
                "receipt_fk_index"
            } else {
                &name
            };
        actual.push(format!("{name}:{non_unique}:{columns}"));
    }
    let mut expected = shape.keys.clone();
    expected.sort_unstable();
    actual.sort_unstable();
    if actual != expected {
        return Err(mismatch());
    }
    Ok(())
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

// All literals in these four reviewed definitions are ASCII names or the empty
// string. Preserve their bytes. Reject other literal syntax instead of unescaping it.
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
        if let Some(delimiter) = ["\\'", "'"]
            .into_iter()
            .find(|&delimiter| sql.starts_with(delimiter))
        {
            let (literal, tail) = sql.strip_prefix(delimiter)?.split_once(delimiter)?;
            if !literal
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return None;
            }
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
    use super::{events_shape, same_expression};

    #[test]
    fn v6_catalog_keeps_literal_bytes_and_boolean_groups() {
        assert!(same_expression(
            r"((a = _utf8mb4\'DaemonReady\') or ((b is null) and (c is not null)))",
            "a = 'DaemonReady' OR (b IS NULL AND c IS NOT NULL)"
        ));
        assert!(!same_expression("a = 'daemonready'", "a = 'DaemonReady'"));
        assert!(!same_expression("(a OR b) AND c", "a OR (b AND c)"));
        for migrated in [false, true] {
            let shape = events_shape(migrated);
            let routes = shape.expressions.last().map_or("", |(_, sql)| *sql);
            assert!(routes.contains("ProjectCreated"));
            assert!(routes.contains("DaemonRecoveryStarted"));
            assert_eq!(routes.contains("ActionOutcomeUnknown"), migrated);
        }
    }
}

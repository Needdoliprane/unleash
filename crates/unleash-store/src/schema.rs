// SPDX-License-Identifier: Apache-2.0
//! Schéma courant et qualification des ouvertures `SQLite` (REQ-PERSIST-005).

use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::{CutpointObserver, StoreCutpoint, StoreError};

/// Version du schéma `SQLite` livré par ce binaire.
pub const CURRENT_SCHEMA_VERSION: i64 = 39;

const V37_SCHEMA_VERSION: i64 = 37;
const V38_SCHEMA_VERSION: i64 = 38;
const APPLICATION_ID: i64 = 0x554e_4c53;
const SCHEMA_SQL: &str = include_str!("schema.sql");
const V38_DECISION_CHAIN_TURNS_SQL: &str = "CREATE TABLE decision_chain_turns (\n    decision_chain_id TEXT NOT NULL REFERENCES decision_chains(decision_chain_id),\n    invocation_id TEXT NOT NULL,\n    event_sequence INTEGER NOT NULL REFERENCES events(sequence),\n    cumulative_cost_micros TEXT NOT NULL,\n    PRIMARY KEY (decision_chain_id, invocation_id),\n    UNIQUE (decision_chain_id, event_sequence)\n) STRICT;\n\n";
const V39_SOURCE_EVIDENCE_COLUMN_LINE: &str = "    source_evidence_ids_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(source_evidence_ids_json)),\n";
const REPORT_SNAPSHOTS_CREATE_START: &str = "CREATE TABLE report_snapshots (";
const REPORT_TRIGGERS_START: &str = "CREATE TRIGGER trg_report_snapshots_no_update";
const ADMISSION_CLOCK_COMMENT: &str = "-- Horloges de la preuve";

#[derive(Clone, Copy)]
pub(crate) enum SchemaState {
    Empty,
    Current,
    NeedsUpgradeFromV37,
    NeedsUpgradeFromV38,
}

pub(crate) fn inspect(conn: &Connection) -> Result<SchemaState, StoreError> {
    inspect_with_policy(conn, true)
}

fn verify_upgradeable_version(
    tx: &Transaction<'_>,
    application_id: i64,
    expected_version: i64,
    expected_sql: &str,
) -> Result<(), StoreError> {
    if application_id != APPLICATION_ID {
        return Err(StoreError::SqliteSchemaMismatch(
            "identifiant de format absent ou différent",
        ));
    }
    verify_catalogue_against(tx, expected_sql)?;
    let persisted_version: Option<i64> = tx
        .query_row(
            "SELECT schema_version FROM daemon_state WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if persisted_version != Some(expected_version) {
        return Err(StoreError::SqliteSchemaMismatch(
            "version du registre d’autorité absente ou différente",
        ));
    }
    let integrity: String = tx.pragma_query_value(None, "quick_check", |row| row.get(0))?;
    if !integrity.eq_ignore_ascii_case("ok") {
        return Err(StoreError::StorageCorrupt(format!(
            "PRAGMA quick_check a retourné : {integrity}"
        )));
    }
    Ok(())
}

fn inspect_with_policy(conn: &Connection, allow_upgrade: bool) -> Result<SchemaState, StoreError> {
    let tx = conn.unchecked_transaction()?;
    let version = schema_version(&tx)?;
    let application_id = application_id(&tx)?;
    if version == 0 && application_id == 0 && is_catalogue_empty(&tx)? {
        tx.commit()?;
        return Ok(SchemaState::Empty);
    }
    if allow_upgrade && version == V37_SCHEMA_VERSION {
        verify_upgradeable_version(&tx, application_id, V37_SCHEMA_VERSION, &schema_sql_v37()?)?;
        tx.commit()?;
        return Ok(SchemaState::NeedsUpgradeFromV37);
    }
    if allow_upgrade && version == V38_SCHEMA_VERSION {
        verify_upgradeable_version(&tx, application_id, V38_SCHEMA_VERSION, &schema_sql_v38()?)?;
        tx.commit()?;
        return Ok(SchemaState::NeedsUpgradeFromV38);
    }
    if version != CURRENT_SCHEMA_VERSION {
        return Err(unsupported_version(version));
    }
    if application_id != APPLICATION_ID {
        return Err(StoreError::SqliteSchemaMismatch(
            "identifiant de format absent ou différent",
        ));
    }
    verify_catalogue(&tx)?;

    let persisted_version: Option<i64> = tx
        .query_row(
            "SELECT schema_version FROM daemon_state WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if persisted_version != Some(CURRENT_SCHEMA_VERSION) {
        return Err(StoreError::SqliteSchemaMismatch(
            "version du registre d’autorité absente ou différente",
        ));
    }

    let integrity: String = tx.pragma_query_value(None, "quick_check", |row| row.get(0))?;
    if !integrity.eq_ignore_ascii_case("ok") {
        return Err(StoreError::StorageCorrupt(format!(
            "PRAGMA quick_check a retourné : {integrity}"
        )));
    }
    tx.commit()?;
    Ok(SchemaState::Current)
}

pub(crate) fn require_current(conn: &Connection) -> Result<i64, StoreError> {
    match inspect_with_policy(conn, false)? {
        SchemaState::Empty => Err(unsupported_version(0)),
        SchemaState::Current => Ok(CURRENT_SCHEMA_VERSION),
        SchemaState::NeedsUpgradeFromV37 => Err(unsupported_version(V37_SCHEMA_VERSION)),
        SchemaState::NeedsUpgradeFromV38 => Err(unsupported_version(V38_SCHEMA_VERSION)),
    }
}

/// Migre de manière atomique et rétrocompatible un catalogue v37 authentique (`F_m169`) vers v39
/// (`M213` table `decision_chain_turns` v37→v38 puis `FIAB-1602` v38→v39 dans la même transaction).
pub(crate) fn upgrade_v37_to_v39(tx: &Transaction<'_>) -> Result<(), StoreError> {
    if schema_version(tx)? != V37_SCHEMA_VERSION || application_id(tx)? != APPLICATION_ID {
        return Err(StoreError::SqliteSchemaMismatch(
            "la base v37 a changé après le précontrôle",
        ));
    }
    verify_catalogue_against(tx, &schema_sql_v37()?)?;
    tx.execute_batch(V38_DECISION_CHAIN_TURNS_SQL)?;
    tx.execute(
        "UPDATE daemon_state SET schema_version = ?1 WHERE singleton = 1",
        [V38_SCHEMA_VERSION],
    )?;
    tx.pragma_update(None, "user_version", V38_SCHEMA_VERSION)?;
    upgrade_v38_to_v39(tx)
}

/// Migre de manière atomique et rétrocompatible un catalogue v38 authentique vers v39
/// (`FIAB-1602` : colonne `report_snapshots.source_evidence_ids_json`).
pub(crate) fn upgrade_v38_to_v39(tx: &Transaction<'_>) -> Result<(), StoreError> {
    if schema_version(tx)? != V38_SCHEMA_VERSION || application_id(tx)? != APPLICATION_ID {
        return Err(StoreError::SqliteSchemaMismatch(
            "la base v38 a changé après le précontrôle",
        ));
    }
    verify_catalogue_against(tx, &schema_sql_v38()?)?;

    let create_report_snapshots_sql = extract_report_snapshots_create_sql()?;
    let tail_triggers_sql = extract_tail_triggers_sql()?;

    tx.execute_batch(
        "DROP TRIGGER trg_report_snapshots_no_update;
         DROP TRIGGER trg_report_snapshots_no_delete;
         DROP TRIGGER trg_guided_setup_drafts_applied_immutable;
         DROP TRIGGER trg_guided_setup_drafts_applied_no_delete;
         DROP TRIGGER trg_guided_setup_validations_no_update;
         DROP TRIGGER trg_guided_setup_validations_no_delete;
         DROP TRIGGER trg_guided_setup_applications_no_update;
         DROP TRIGGER trg_guided_setup_applications_no_delete;
         DROP TRIGGER trg_workflow_simulations_no_update;
         DROP TRIGGER trg_workflow_simulations_no_delete;
         DROP TRIGGER trg_automation_data_revisions_immutable;
         DROP TRIGGER trg_automation_data_revisions_no_delete;
         ALTER TABLE report_snapshots RENAME TO report_snapshots__v38_old;",
    )?;
    tx.execute_batch(create_report_snapshots_sql)?;

    tx.execute_batch(
        "INSERT INTO report_snapshots (
             report_id, project_id, subject_kind, subject_id, schema_version,
             boundary, as_of_stream_id, as_of_sequence, access_policy_revision,
             format, sections_json, missing_sources_json, source_evidence_ids_json,
             content_hash, created_by_principal_id, command_receipt_id,
             created_at_ms, data_workspace_id
         )
         SELECT
             r.report_id, r.project_id, r.subject_kind, r.subject_id, r.schema_version,
             r.boundary, r.as_of_stream_id, r.as_of_sequence, r.access_policy_revision,
             r.format, r.sections_json, r.missing_sources_json,
             COALESCE(
                 (SELECT json_group_array(e.evidence_id ORDER BY e.evidence_id)
                    FROM evidence e
                    LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
                    LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
                    LEFT JOIN actions a ON a.action_id = e.action_id
                    LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
                    LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
                   WHERE e.observed_at_ms <= r.created_at_ms
                     AND (r.project_id IS NULL OR COALESCE(wm.project_id, a.project_id, awm.project_id) = r.project_id)
                     AND (
                         (r.subject_kind IN ('run', 'automation') AND COALESCE(e.run_id, a.run_id) = r.subject_id)
                         OR (r.subject_kind = 'mission' AND COALESCE(wr.mission_id, awr.mission_id) = r.subject_id)
                         OR (r.subject_kind = 'goal' AND COALESCE(wm.goal_id, awm.goal_id) = r.subject_id)
                         OR (r.subject_kind = 'project' AND COALESCE(wm.project_id, a.project_id, awm.project_id) = r.subject_id)
                         OR (r.subject_kind = 'action' AND e.action_id = r.subject_id)
                         OR (r.subject_kind IN ('global', 'daemon'))
                         OR (r.subject_kind NOT IN ('run', 'automation', 'mission', 'goal', 'project', 'action', 'global', 'daemon')
                             AND a.subject_kind = r.subject_kind AND a.subject_id = r.subject_id)
                     )),
                 '[]'
             ),
             r.content_hash, r.created_by_principal_id, r.command_receipt_id,
             r.created_at_ms, r.data_workspace_id
         FROM report_snapshots__v38_old r;
         DROP TABLE report_snapshots__v38_old;
         CREATE INDEX idx_report_snapshots_subject ON report_snapshots(subject_kind, subject_id, created_at_ms DESC);
         CREATE INDEX idx_report_snapshots_project ON report_snapshots(project_id, created_at_ms DESC);",
    )?;
    tx.execute_batch(tail_triggers_sql)?;
    tx.execute(
        "UPDATE daemon_state SET schema_version = ?1 WHERE singleton = 1",
        [CURRENT_SCHEMA_VERSION],
    )?;
    tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
    verify_catalogue(tx)?;
    let fk_violation: Option<String> = tx
        .query_row("PRAGMA foreign_key_check", [], |row| row.get(0))
        .optional()?;
    if let Some(table) = fk_violation {
        return Err(StoreError::StorageCorrupt(format!(
            "violation de clé étrangère après migration v38->v39 sur {table}"
        )));
    }
    Ok(())
}

pub(crate) fn initialize(
    tx: &Transaction<'_>,
    cutpoints: &dyn CutpointObserver,
) -> Result<(), StoreError> {
    if schema_version(tx)? != 0 || application_id(tx)? != 0 || !is_catalogue_empty(tx)? {
        return Err(StoreError::SqliteSchemaMismatch(
            "la base a changé après le précontrôle",
        ));
    }
    tx.execute_batch(SCHEMA_SQL)?;
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
    cutpoints.hit(StoreCutpoint::C11SchemaBeforeCommit)?;
    Ok(())
}

pub(crate) const fn unsupported_version(found: i64) -> StoreError {
    StoreError::UnsupportedSchemaVersion {
        found,
        supported_max: CURRENT_SCHEMA_VERSION,
    }
}

fn schema_sql_v37() -> Result<String, StoreError> {
    let v38 = schema_sql_v38()?;
    if !v38.contains(V38_DECISION_CHAIN_TURNS_SQL) {
        return Err(StoreError::SqliteSchemaMismatch(
            "définition v38 de decision_chain_turns introuvable dans schema.sql",
        ));
    }
    Ok(v38.replacen(V38_DECISION_CHAIN_TURNS_SQL, "", 1))
}

fn schema_sql_v38() -> Result<String, StoreError> {
    if !SCHEMA_SQL.contains(V39_SOURCE_EVIDENCE_COLUMN_LINE) {
        return Err(StoreError::SqliteSchemaMismatch(
            "définition v39 de source_evidence_ids_json introuvable dans schema.sql",
        ));
    }
    Ok(SCHEMA_SQL.replacen(V39_SOURCE_EVIDENCE_COLUMN_LINE, "", 1))
}

fn extract_report_snapshots_create_sql() -> Result<&'static str, StoreError> {
    let start =
        SCHEMA_SQL
            .find(REPORT_SNAPSHOTS_CREATE_START)
            .ok_or(StoreError::SqliteSchemaMismatch(
                "table report_snapshots introuvable dans schema.sql",
            ))?;
    let tail = &SCHEMA_SQL[start..];
    let end_rel = tail
        .find(") STRICT;")
        .ok_or(StoreError::SqliteSchemaMismatch(
            "fin de table report_snapshots introuvable dans schema.sql",
        ))?;
    Ok(&tail[..end_rel + ") STRICT;".len()])
}

fn extract_tail_triggers_sql() -> Result<&'static str, StoreError> {
    let start = SCHEMA_SQL
        .find(REPORT_TRIGGERS_START)
        .ok_or(StoreError::SqliteSchemaMismatch(
            "déclencheurs report_snapshots introuvables dans schema.sql",
        ))?;
    let end = SCHEMA_SQL[start..].find(ADMISSION_CLOCK_COMMENT).ok_or(
        StoreError::SqliteSchemaMismatch("fin des déclencheurs introuvable dans schema.sql"),
    )?;
    Ok(&SCHEMA_SQL[start..start + end])
}

fn schema_version(conn: &Connection) -> Result<i64, StoreError> {
    Ok(conn.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

fn application_id(conn: &Connection) -> Result<i64, StoreError> {
    Ok(conn.pragma_query_value(None, "application_id", |row| row.get(0))?)
}

fn is_catalogue_empty(conn: &Connection) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM main.sqlite_schema)",
        [],
        |row| row.get(0),
    )?)
}

fn verify_catalogue(conn: &Connection) -> Result<(), StoreError> {
    verify_catalogue_against(conn, SCHEMA_SQL)
}

fn verify_catalogue_against(conn: &Connection, expected_sql: &str) -> Result<(), StoreError> {
    // SQLite normalise elle-même les définitions fournies par le binaire.
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(expected_sql)?;
    if catalogue(conn)? != catalogue(&expected)? {
        return Err(StoreError::SqliteSchemaMismatch(
            "définitions des tables, index, vues ou déclencheurs différentes",
        ));
    }
    Ok(())
}

type SchemaObject = (String, String, String, String);

fn catalogue(conn: &Connection) -> Result<Vec<SchemaObject>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT type, name, tbl_name, sql FROM main.sqlite_schema
         WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*'
         ORDER BY type, CASE WHEN type = 'trigger' THEN rowid END, name",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

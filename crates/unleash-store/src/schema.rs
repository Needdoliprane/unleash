// SPDX-License-Identifier: Apache-2.0
//! Schéma courant et qualification des ouvertures `SQLite` (REQ-PERSIST-005).

use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::{CutpointObserver, StoreCutpoint, StoreError};

/// Version du schéma `SQLite` livré par ce binaire.
pub const CURRENT_SCHEMA_VERSION: i64 = 34;

const APPLICATION_ID: i64 = 0x554e_4c53;
const SCHEMA_SQL: &str = include_str!("schema.sql");

#[derive(Clone, Copy)]
pub(crate) enum SchemaState {
    Empty,
    Current,
}

pub(crate) fn inspect(conn: &Connection) -> Result<SchemaState, StoreError> {
    let tx = conn.unchecked_transaction()?;
    let version = schema_version(&tx)?;
    let application_id = application_id(&tx)?;
    if version == 0 && application_id == 0 && is_catalogue_empty(&tx)? {
        tx.commit()?;
        return Ok(SchemaState::Empty);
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
    match inspect(conn)? {
        SchemaState::Empty => Err(unsupported_version(0)),
        SchemaState::Current => Ok(CURRENT_SCHEMA_VERSION),
    }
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
    // SQLite normalise elle-même les définitions fournies par le binaire.
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(SCHEMA_SQL)?;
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

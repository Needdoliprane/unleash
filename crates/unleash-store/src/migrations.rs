//! Raccord temporaire des consommateurs du numéro de schéma et de la restauration.

use rusqlite::Connection;
use unleash_domain::{BackupId, TimestampMs};

use crate::schema::{self, SchemaState};
use crate::{CutpointObserver, StoreError};

pub(crate) use crate::schema::CURRENT_SCHEMA_VERSION;
pub(crate) const WORKFLOW_PUBLICATION_SCHEMA_VERSION: i64 = 28;

pub(crate) struct RestoreSchema {
    pub(crate) current_version: i64,
}

/// Vérifie seulement le schéma courant du snapshot copié par la restauration.
pub(crate) fn apply_pending_migrations_for_restore(
    conn: &mut Connection,
    max_supported_version: i64,
    _backup_id: BackupId,
    _now: TimestampMs,
    _cutpoints: &dyn CutpointObserver,
) -> Result<RestoreSchema, StoreError> {
    if max_supported_version != CURRENT_SCHEMA_VERSION {
        return Err(schema::unsupported_version(max_supported_version));
    }
    match schema::inspect(conn)? {
        SchemaState::Empty => Err(schema::unsupported_version(0)),
        SchemaState::Current => Ok(RestoreSchema {
            current_version: CURRENT_SCHEMA_VERSION,
        }),
    }
}

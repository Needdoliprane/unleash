// SPDX-License-Identifier: Apache-2.0
use sqlx::MySqlConnection;
use sqlx::error::DatabaseError;
use unleash_domain::{ClockPort, TimestampMs};

use super::unavailable;
use crate::{CONNECT_OBSERVER_PRINCIPAL, INVENTORY_OBSERVER_PRINCIPAL, StoreError, SystemUtcClock};

pub(super) async fn initialize(
    connection: &mut MySqlConnection,
    owner_uid: u32,
) -> Result<(), StoreError> {
    let local_principal = format!("uid:{owner_uid}");
    let now = SystemUtcClock.now_ms();
    upsert(connection, &local_principal, "user", now).await?;
    for observer in [CONNECT_OBSERVER_PRINCIPAL, INVENTORY_OBSERVER_PRINCIPAL] {
        upsert(connection, observer, "system", now).await?;
    }
    Ok(())
}

async fn upsert(
    connection: &mut MySqlConnection,
    principal: &str,
    kind: &str,
    now: TimestampMs,
) -> Result<(), StoreError> {
    // Select the primary key under the writer lock. A duplicate actor must never
    // select another row as the update target.
    let existing: Option<String> =
        sqlx::query_scalar("SELECT principal_id FROM principals WHERE principal_id = ? FOR UPDATE")
            .bind(principal)
            .fetch_optional(&mut *connection)
            .await
            .map_err(|_| unavailable("lecture du principal"))?;
    let write = if existing.is_some() {
        sqlx::query("UPDATE principals SET principal_kind = ?, actor_id = ? WHERE principal_id = ?")
            .bind(kind)
            .bind(principal)
            .bind(principal)
    } else {
        sqlx::query(
            "INSERT INTO principals (principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES (?, ?, ?, 'active', ?)",
        )
        .bind(principal)
        .bind(kind)
        .bind(principal)
        .bind(now.as_i64())
    };
    write.execute(connection).await.map_err(|error| {
        if error
            .as_database_error()
            .is_some_and(DatabaseError::is_unique_violation)
        {
            StoreError::InvariantViolation("identité de principal MySQL déjà liée".into())
        } else {
            unavailable("initialisation des principaux")
        }
    })?;
    Ok(())
}

// SPDX-License-Identifier: Apache-2.0
//! Résolution du périmètre canonique publié par `AssignMission`.

use super::DirectDelegationCoordinates;
use crate::workflow_run_plan::{ExecutionScope, MissionScopes, scope_field};
use crate::{StoreError, config::StoreConfig, objects::read_verified_object_bytes_conn};
use rusqlite::{Connection, params};
use serde_json::Value;
use unleash_domain::{MissionId, ProjectId, Revision, Sha256Digest};
use unleash_protocol::ReasonCode;

pub(super) fn validate(
    conn: &Connection,
    config: &StoreConfig,
    project: ProjectId,
    coords: &DirectDelegationCoordinates,
) -> Result<(), StoreError> {
    let (revision, settings): (i64, String) = conn.query_row(
        "SELECT revision, settings_json FROM projects WHERE project_id=?1 AND state='active'",
        [project.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let revision = Revision::new(
        u64::try_from(revision)
            .map_err(|_| StoreError::StorageCorrupt("Révision de projet négative".into()))?,
    );
    if retained_scope(conn, config, project, revision, coords)? {
        return Ok(());
    }
    // Une empreinte désigne un manifeste exact, jamais une clé de settings.
    if coords.scope_ref.starts_with("sha256:") {
        return Err(unavailable(coords.mission_id));
    }
    let bound: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM source_bindings
         WHERE source_binding_id=?1 AND project_id=?2 AND state='active')",
        params![coords.scope_ref, project.to_string()],
        |row| row.get(0),
    )?;
    if bound {
        return Ok(());
    }
    if coords.scope_ref == project.to_string() {
        require_revision(revision, coords.scope_revision)?;
        return Ok(());
    }
    let settings: Value = serde_json::from_str(&settings)?;
    let named = match settings.get("scopes") {
        Some(Value::Array(scopes)) => scopes
            .iter()
            .any(|scope| scope.as_str() == Some(coords.scope_ref.as_str())),
        Some(Value::Object(scopes)) => scopes.contains_key(&coords.scope_ref),
        _ => false,
    };
    if named {
        Ok(())
    } else {
        Err(unavailable(coords.mission_id))
    }
}

fn retained_scope(
    conn: &Connection,
    config: &StoreConfig,
    project: ProjectId,
    project_revision: Revision,
    coords: &DirectDelegationCoordinates,
) -> Result<bool, StoreError> {
    let mut statement = conn.prepare(
        "SELECT r.object_hash FROM object_references r
         JOIN object_records o ON o.object_hash=r.object_hash AND o.state='live'
         WHERE r.owner_kind='mission' AND r.owner_id=?1 AND r.source_field=?2 AND r.state='live'",
    )?;
    let hashes = statement
        .query_map(
            params![
                coords.mission_id.to_string(),
                scope_field(coords.mission_revision)
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if hashes.len() > 1 {
        return Err(unavailable(coords.mission_id));
    }
    let Some(hash) = hashes.first() else {
        return Ok(false);
    };
    let hash: Sha256Digest = hash.parse()?;
    let bytes = read_verified_object_bytes_conn(conn, config, hash)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| unavailable(coords.mission_id))?;
    let manifest: MissionScopes = unleash_protocol::from_json_str_strict(text)?;
    if manifest.schema_version != 1
        || manifest.mission_id != coords.mission_id
        || manifest.mission_revision != coords.mission_revision
    {
        return Err(unavailable(coords.mission_id));
    }
    if hash.as_prefixed_str() == coords.scope_ref {
        require_revision(manifest.mission_revision, coords.scope_revision)?;
        if manifest.scopes.is_empty() {
            return Err(unavailable(coords.mission_id));
        }
        for scope in manifest.scopes.values() {
            current_project_scope(scope, project, project_revision, coords.mission_id)?;
        }
        return Ok(true);
    }
    if let Some(scope) = manifest.scopes.get(&coords.scope_ref) {
        require_revision(scope.scope_revision, coords.scope_revision)?;
        current_project_scope(scope, project, project_revision, coords.mission_id)?;
        return Ok(true);
    }
    Ok(false)
}

fn current_project_scope(
    scope: &ExecutionScope,
    project: ProjectId,
    revision: Revision,
    mission: MissionId,
) -> Result<(), StoreError> {
    if scope.scope_id != project.to_string() {
        return Err(unavailable(mission));
    }
    require_revision(revision, Some(scope.scope_revision))
}

fn require_revision(current: Revision, expected: Option<Revision>) -> Result<(), StoreError> {
    if let Some(expected) = expected
        && current != expected
    {
        return Err(StoreError::RevisionConflict {
            current_revision: current,
            expected_revision: expected,
            command_id: None,
        });
    }
    Ok(())
}

fn unavailable(mission: MissionId) -> StoreError {
    StoreError::ContractViolation {
        reason: Some(ReasonCode::ContractRejected),
        message: format!("Périmètre retenu introuvable, ambigu ou étranger à la mission {mission}"),
    }
}

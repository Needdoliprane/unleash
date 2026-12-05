//! Projection d’une version de rôle effectivement attachée à un agent.

use rusqlite::{Connection, params};
use unleash_domain::{AgentId, ProjectId};
use uuid::Uuid;
use crate::StoreError;

/// Rend l’identité publique de la version exacte, si une seule est attestée.
///
/// Une affectation active est prioritaire sur le rôle de bootstrap. Plusieurs
/// rôles actifs distincts ne constituent pas une identité unique de rôle.
///
/// # Errors
/// Retourne les erreurs de lecture du registre et du journal.
pub fn read_agent_role_version(
    conn: &Connection,
    agent: AgentId,
    project: Option<ProjectId>,
) -> Result<Option<Uuid>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT DISTINCT role_version_id FROM mission_assignments
         WHERE agent_id=?1 AND state='active' ORDER BY role_version_id",
    )?;
    let mut roles = statement.query_map([agent.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if roles.is_empty() {
        let mut statement = conn.prepare(
            "SELECT DISTINCT json_extract(payload_json,'$.role_binding_ref')
             FROM events WHERE aggregate_type='agent' AND aggregate_id=?1
               AND event_type='AgentCreated'
               AND json_extract(payload_json,'$.mode')='bootstrap_project_leader'
               AND json_type(payload_json,'$.role_binding_ref')='text'",
        )?;
        roles = statement.query_map([agent.to_string()], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
    }
    let [role] = roles.as_slice() else { return Ok(None); };
    let visible: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM registry_versions WHERE registry_version_id=?1
         AND entry_kind='role' AND ((scope_kind='global' AND scope_owner_key='global')
         OR (scope_kind='project' AND scope_owner_key=?2)))",
        params![role, project.map(|id| id.to_string())], |row| row.get(0),
    )?;
    Ok(visible.then(|| crate::registry_studio::deterministic_version_uuid(role)))
}

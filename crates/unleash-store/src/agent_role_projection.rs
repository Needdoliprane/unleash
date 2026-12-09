// SPDX-License-Identifier: Apache-2.0
//! Lecture du rôle exact durablement attaché à un agent.

use crate::StoreError;
use rusqlite::{Connection, params};
use unleash_domain::{AgentId, ProjectId, Sha256Digest};
use uuid::Uuid;

/// Rôle exact retenu, sans politique modèle inférée ni invocation synthétique.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRoleBinding {
    /// Clé exacte de version dans le registre de l’autorité.
    pub registry_version_id: String,
    /// Identité publique de cette même version.
    pub role_version_id: Uuid,
    /// Namespace réel de publication : projet ou global.
    pub scope_kind: String,
    /// Propriétaire exact de ce namespace.
    pub scope_owner_key: String,
    /// Empreinte du contenu retenu, à vérifier lors de sa lecture CAS.
    pub content_hash: Sha256Digest,
    /// État réel de la version déjà retenue : publiée ou dépréciée.
    pub publication_state: String,
}

/// Lit un rôle unique déjà retenu et visible dans le projet de l’agent.
///
/// Une affectation active est prioritaire sur le pin de bootstrap. Une version
/// manquante, étrangère, révoquée ou ambiguë rend le rôle indisponible.
/// Une version dépréciée conserve son identité déjà engagée ; ce lecteur ne crée aucun binding.
/// L’appelant vérifie la visibilité de l’agent avant cette lecture et vérifie
/// les octets CAS avant de consommer le document. Ce port ne choisit aucun modèle.
///
/// # Errors
/// Retourne les erreurs `SQLite` ou une empreinte retenue corrompue.
pub fn read_agent_role_binding(
    conn: &Connection,
    agent: AgentId,
    project: Option<ProjectId>,
) -> Result<Option<AgentRoleBinding>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT DISTINCT role_version_id FROM mission_assignments
         WHERE agent_id=?1 AND state='active' ORDER BY role_version_id",
    )?;
    let roles = statement
        .query_map([agent.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    match roles.as_slice() {
        [role] => read_live_role(conn, project, Some(role), None),
        [] => {
            let mut statement = conn.prepare(
                "SELECT r.object_hash FROM object_references r
                 JOIN object_records o ON o.object_hash=r.object_hash AND o.state='live'
                 WHERE r.owner_kind='agent' AND r.owner_id=?1
                   AND r.source_field='bootstrap_role' AND r.state='live'",
            )?;
            let hashes = statement
                .query_map([agent.to_string()], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let [hash] = hashes.as_slice() else {
                return Ok(None);
            };
            read_live_role(conn, project, None, Some(hash))
        }
        _ => Ok(None),
    }
}

/// Rend l’identité publique de la version exacte durablement attestée.
///
/// # Errors
/// Retourne les erreurs de lecture du registre et de ses références retenues.
pub fn read_agent_role_version(
    conn: &Connection,
    agent: AgentId,
    project: Option<ProjectId>,
) -> Result<Option<Uuid>, StoreError> {
    Ok(read_agent_role_binding(conn, agent, project)?.map(|role| role.role_version_id))
}

fn read_live_role(
    conn: &Connection,
    project: Option<ProjectId>,
    version: Option<&str>,
    hash: Option<&str>,
) -> Result<Option<AgentRoleBinding>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT v.registry_version_id,v.scope_kind,v.scope_owner_key,v.content_hash,v.publication_state
         FROM registry_versions v
         JOIN object_records o ON o.object_hash=v.content_hash AND o.state='live'
         WHERE (?1 IS NULL OR v.registry_version_id=?1)
           AND (?2 IS NULL OR v.content_hash=?2)
           AND v.entry_kind='role' AND v.publication_state IN ('published','deprecated')
           AND ((v.scope_kind='global' AND v.scope_owner_key='global')
             OR (v.scope_kind='project' AND v.scope_owner_key=?3)
             OR (?3 IS NOT NULL AND v.scope_kind='repository'))
           AND (SELECT COUNT(*) FROM object_references r
             WHERE r.owner_kind='registry_version' AND r.owner_id=v.registry_version_id
               AND r.source_field='content_hash' AND r.object_hash=v.content_hash AND r.state='live')=1",
    )?;
    let raw_rows = statement
        .query_map(
            params![version, hash, project.map(|id| id.to_string())],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let mut rows = Vec::with_capacity(raw_rows.len());
    for row in raw_rows {
        if row.1 == "repository" {
            let Some(pid) = project else {
                continue;
            };
            if !crate::decisions::project_owns_repository_tx(conn, pid, &row.2)? {
                continue;
            }
        }
        rows.push(row);
    }
    let [row] = rows.as_slice() else {
        return Ok(None);
    };
    Ok(Some(AgentRoleBinding {
        registry_version_id: row.0.clone(),
        role_version_id: crate::registry_studio::deterministic_version_uuid(&row.0),
        scope_kind: row.1.clone(),
        scope_owner_key: row.2.clone(),
        content_hash: row
            .3
            .parse()
            .map_err(|_| StoreError::StorageCorrupt("Empreinte du rôle retenu invalide".into()))?,
        publication_state: row.4.clone(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use unleash_domain::Sha256Digest;

    fn fixture() -> (Connection, AgentId, ProjectId) {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE mission_assignments(agent_id TEXT,role_version_id TEXT,state TEXT);
             CREATE TABLE registry_versions(registry_version_id TEXT,entry_kind TEXT,publication_state TEXT,scope_kind TEXT,scope_owner_key TEXT,content_hash TEXT);
             CREATE TABLE object_records(object_hash TEXT,state TEXT);
             CREATE TABLE object_references(owner_kind TEXT,owner_id TEXT,source_field TEXT,object_hash TEXT,state TEXT);"
        ).unwrap();
        let agent = AgentId::from_u128(10);
        let project = ProjectId::from_u128(20);
        let hash = Sha256Digest::from_bytes(b"role").to_string();
        conn.execute("INSERT INTO registry_versions VALUES('pinned-role','role','published','project',?1,?2)",params![project.to_string(),hash]).unwrap();
        conn.execute("INSERT INTO object_records VALUES(?1,'live')", [&hash])
            .unwrap();
        conn.execute("INSERT INTO object_references VALUES('registry_version','pinned-role','content_hash',?1,'live')",[&hash]).unwrap();
        conn.execute(
            "INSERT INTO object_references VALUES('agent',?1,'bootstrap_role',?2,'live')",
            params![agent.to_string(), hash],
        )
        .unwrap();
        (conn, agent, project)
    }

    #[test]
    fn t_v2_bootstrap_role_pin_is_durable_without_event_payload() {
        let (conn, agent, project) = fixture();
        assert_eq!(
            read_agent_role_version(&conn, agent, Some(project)).unwrap(),
            Some(crate::registry_studio::deterministic_version_uuid(
                "pinned-role"
            ))
        );
        let binding = read_agent_role_binding(&conn, agent, Some(project))
            .unwrap()
            .unwrap();
        assert_eq!(binding.registry_version_id, "pinned-role");
        assert_eq!(binding.scope_kind, "project");
        assert_eq!(binding.scope_owner_key, project.to_string());
        assert_eq!(binding.content_hash, Sha256Digest::from_bytes(b"role"));
        assert_eq!(binding.publication_state, "published");
    }

    #[test]
    fn t_v2_bootstrap_role_pin_refuses_foreign_revoked_and_unretained() {
        let (conn, agent, project) = fixture();
        assert!(
            read_agent_role_version(&conn, agent, Some(ProjectId::from_u128(21)))
                .unwrap()
                .is_none()
        );
        conn.execute(
            "UPDATE registry_versions SET publication_state='revoked'",
            [],
        )
        .unwrap();
        assert!(
            read_agent_role_version(&conn, agent, Some(project))
                .unwrap()
                .is_none()
        );
        conn.execute(
            "UPDATE registry_versions SET publication_state='published'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE object_references SET state='tombstone' WHERE owner_kind='registry_version'",
            [],
        )
        .unwrap();
        assert!(
            read_agent_role_version(&conn, agent, Some(project))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn t_v2_bootstrap_role_pin_refuses_ambiguous_live_references() {
        let (conn, agent, project) = fixture();
        conn.execute("INSERT INTO object_references SELECT owner_kind,owner_id,source_field,object_hash,state FROM object_references WHERE owner_kind='agent'",[]).unwrap();
        assert!(
            read_agent_role_version(&conn, agent, Some(project))
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn t_v2_active_assignment_is_authoritative_without_bootstrap_fallback() {
        let (conn, agent, project) = fixture();
        conn.execute(
            "INSERT INTO mission_assignments VALUES(?1,'pinned-role','active')",
            [agent.to_string()],
        )
        .unwrap();
        assert!(
            read_agent_role_binding(&conn, agent, Some(project))
                .unwrap()
                .is_some()
        );
        conn.execute(
            "INSERT INTO mission_assignments VALUES(?1,'other-role','active')",
            [agent.to_string()],
        )
        .unwrap();
        assert!(
            read_agent_role_binding(&conn, agent, Some(project))
                .unwrap()
                .is_none()
        );
        conn.execute(
            "DELETE FROM mission_assignments WHERE role_version_id='other-role'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE mission_assignments SET role_version_id='missing-role'",
            [],
        )
        .unwrap();
        assert!(
            read_agent_role_binding(&conn, agent, Some(project))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn t_v2_deprecated_role_remains_readable_only_through_existing_pin() {
        let (conn, agent, project) = fixture();
        conn.execute(
            "UPDATE registry_versions SET publication_state='deprecated'",
            [],
        )
        .unwrap();
        let bound = read_agent_role_binding(&conn, agent, Some(project)).unwrap();
        assert!(
            bound.is_some(),
            "A deprecated version already pinned to this agent remains readable"
        );
        let bound = bound.unwrap();
        assert_eq!(bound.registry_version_id, "pinned-role");
        assert_eq!(bound.publication_state, "deprecated");
        assert_eq!(
            read_agent_role_version(&conn, agent, Some(project)).unwrap(),
            Some(bound.role_version_id)
        );
    }
}

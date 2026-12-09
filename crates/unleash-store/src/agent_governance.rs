// SPDX-License-Identifier: Apache-2.0
//! Projection transactionnelle des suspensions et révocations d'un agent.

use crate::StoreError;
use rusqlite::{Connection, OptionalExtension, params};
use unleash_domain::{AgentId, ProjectId};
use unleash_protocol::{
    agent_governance::{AgentGovernanceProjection, AgentGovernanceStatus},
    dto::ScopeKind,
};

/// Lit la portée propre de l'agent et son éventuelle gouvernance globale.
///
/// L'appelant vérifie la visibilité de l'agent et conserve la connexion dans
/// la même transaction lectrice que son identité et le watermark.
///
/// # Errors
/// Refuse un statut ou une révision corrompus et les erreurs de lecture `SQLite`.
pub fn read_agent_governance(
    conn: &Connection,
    agent: AgentId,
    project: Option<ProjectId>,
) -> Result<(AgentGovernanceProjection, Option<AgentGovernanceProjection>), StoreError> {
    let (kind, id) = project.map_or((ScopeKind::Global, "global".to_owned()), |id| {
        (ScopeKind::Project, id.to_string())
    });
    let own = read_scope(conn, agent, kind, &id)?.unwrap_or(AgentGovernanceProjection {
        scope_kind: kind,
        scope_id: id,
        status: AgentGovernanceStatus::Active,
        revision: 0,
        reason: None,
        guard_propagation_state: None,
    });
    let global = if project.is_some() {
        read_scope(conn, agent, ScopeKind::Global, "global")?
    } else {
        None
    };
    Ok((own, global))
}

fn read_scope(
    conn: &Connection,
    agent: AgentId,
    kind: ScopeKind,
    id: &str,
) -> Result<Option<AgentGovernanceProjection>, StoreError> {
    let kind_text = match kind {
        ScopeKind::Project => "project",
        ScopeKind::Global => "global",
        _ => {
            return Err(StoreError::InvariantViolation(
                "Portée d'agent inconnue".into(),
            ));
        }
    };
    let row: Option<(String, i64, String, String)> = conn
        .query_row(
            "SELECT status,revision,reason,guard_propagation_state FROM subject_suspensions
         WHERE subject_kind='agent' AND subject_id=?1 AND scope_kind=?2 AND scope_id=?3",
            params![agent.to_string(), kind_text, id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    row.map(|(status, revision, reason, guard)| {
        let status = match status.as_str() {
            "active" => AgentGovernanceStatus::Active,
            "suspended" => AgentGovernanceStatus::Suspended,
            "revoked" => AgentGovernanceStatus::Revoked,
            _ => {
                return Err(StoreError::StorageCorrupt(
                    "Statut de gouvernance d'agent inconnu".into(),
                ));
            }
        };
        Ok(AgentGovernanceProjection {
            scope_kind: kind,
            scope_id: id.to_owned(),
            status,
            revision: u64::try_from(revision).map_err(|_| {
                StoreError::StorageCorrupt("Révision de gouvernance négative".into())
            })?,
            reason: Some(reason),
            guard_propagation_state: Some(guard),
        })
    })
    .transpose()
}

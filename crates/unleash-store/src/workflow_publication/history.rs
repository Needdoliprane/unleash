// SPDX-License-Identifier: Apache-2.0
//! Contrôle de séquence logique d'une publication sur `workflow_publication_versions`.

use rusqlite::{Connection, OptionalExtension};
use unleash_domain::ProjectId;
use unleash_protocol::PublishWorkflowVersionPayload;

use crate::StoreError;

use super::publication_conflict;

pub(super) fn require_previous_version(
    conn: &Connection,
    project: ProjectId,
    payload: &PublishWorkflowVersionPayload,
) -> Result<(), StoreError> {
    let indexed: Option<(u32, String)> = conn
        .query_row(
            "SELECT p.version, v.publication_project_id
               FROM workflow_publication_versions p
               JOIN workflow_versions v USING (workflow_version_id)
              WHERE p.workflow_id=?1
              ORDER BY p.version DESC
              LIMIT 1",
            [payload.workflow_id()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let latest = match indexed {
        Some((version, owner)) => {
            check_lineage_owner(project, owner.parse()?)?;
            version
        }
        None => 0,
    };
    if latest != payload.expected_previous_version() {
        return Err(publication_conflict(
            "Le dernier numéro publié diffère du numéro attendu",
        ));
    }
    Ok(())
}

fn check_lineage_owner(project: ProjectId, owner: ProjectId) -> Result<(), StoreError> {
    if project != owner {
        return Err(StoreError::NotFound(
            "Lignée de publication introuvable dans le projet demandé".to_owned(),
        ));
    }
    Ok(())
}

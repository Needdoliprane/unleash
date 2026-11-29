// SPDX-License-Identifier: Apache-2.0
//! Relit la numérotation publiée sans interpréter une ancienne clé opaque comme numéro.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use unleash_domain::{ProjectId, Sha256Digest};
use unleash_protocol::PublishWorkflowVersionPayload;

use crate::workflow_run_plan::{parse_hash, read_document, require_reference};
use crate::{StoreConfig, StoreError};

use super::{VERSION_FIELD, VERSION_OWNER, publication_conflict};

#[derive(Debug, Clone, PartialEq, Eq)]
struct LegacyVersion {
    key: String,
    project: Option<ProjectId>,
    digest: Sha256Digest,
}

#[derive(Debug, Clone)]
pub(super) struct LegacyHistory {
    entries: Vec<LegacyVersion>,
    latest: u32,
}

#[derive(Deserialize)]
struct Identity {
    workflow_id: String,
    version: u32,
}

impl LegacyHistory {
    pub(super) fn read(
        conn: &Connection,
        config: &StoreConfig,
        project: ProjectId,
        workflow_id: &str,
    ) -> Result<Self, StoreError> {
        let entries = legacy_versions(conn)?;
        let mut versions = BTreeSet::new();
        for entry in &entries {
            require_reference(conn, VERSION_OWNER, &entry.key, VERSION_FIELD, entry.digest)
                .map_err(legacy_identity_error)?;
            let identity: Identity =
                read_document(conn, config, entry.digest).map_err(legacy_identity_error)?;
            if identity.version == 0 || identity.workflow_id.is_empty() {
                return Err(unknown_legacy_identity());
            }
            if identity.workflow_id != workflow_id {
                continue;
            }
            let owner = entry.project.ok_or_else(|| {
                StoreError::EvidenceUnavailable(
                    "Projet de publication de la version historique indéterminé".to_owned(),
                )
            })?;
            check_lineage_owner(project, owner)?;
            if !versions.insert(identity.version) {
                return Err(StoreError::EvidenceUnavailable(
                    "Numéro de version historique ambigu".to_owned(),
                ));
            }
        }
        let latest = versions.last().copied().unwrap_or_default();
        Ok(Self { entries, latest })
    }

    pub(super) fn require_unchanged(&self, conn: &Connection) -> Result<(), StoreError> {
        // Les octets anciens sont résolus hors du writer. Les métadonnées qui les
        // identifient doivent toujours décrire le même historique à l'engagement.
        if self.entries != legacy_versions(conn)? {
            return Err(publication_conflict("Historique de publication modifié"));
        }
        Ok(())
    }

    pub(super) fn require_previous_version(
        &self,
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
        let mut latest = self.latest;
        if let Some((version, owner)) = indexed {
            check_lineage_owner(project, owner.parse()?)?;
            latest = latest.max(version);
        }
        if latest != payload.expected_previous_version() {
            return Err(publication_conflict(
                "Le dernier numéro publié diffère du numéro attendu",
            ));
        }
        Ok(())
    }
}

fn legacy_versions(conn: &Connection) -> Result<Vec<LegacyVersion>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT v.workflow_version_id, v.publication_project_id, v.content_hash
           FROM workflow_versions v
           LEFT JOIN workflow_publication_versions p USING (workflow_version_id)
          WHERE p.workflow_version_id IS NULL
            AND v.visibility IN ('published','deprecated','revoked')
          ORDER BY v.workflow_version_id",
    )?;
    let mut rows = statement.query([])?;
    let mut versions = Vec::new();
    while let Some(row) = rows.next()? {
        let project: Option<String> = row.get(1)?;
        let hash: String = row.get(2)?;
        versions.push(LegacyVersion {
            key: row.get(0)?,
            project: project.as_deref().map(str::parse).transpose()?,
            digest: parse_hash(&hash).map_err(legacy_identity_error)?,
        });
    }
    Ok(versions)
}

fn check_lineage_owner(project: ProjectId, owner: ProjectId) -> Result<(), StoreError> {
    if project != owner {
        return Err(StoreError::NotFound(
            "Lignée de publication introuvable dans le projet demandé".to_owned(),
        ));
    }
    Ok(())
}

fn legacy_identity_error(error: StoreError) -> StoreError {
    match error {
        StoreError::EvidenceUnavailable(_)
        | StoreError::IdValidation(_)
        | StoreError::InvariantViolation(_)
        | StoreError::InvalidArgument { .. }
        | StoreError::Json(_)
        | StoreError::NotFound(_)
        | StoreError::Protocol(_) => unknown_legacy_identity(),
        other => other,
    }
}

fn unknown_legacy_identity() -> StoreError {
    StoreError::EvidenceUnavailable(
        "Impossible d'établir l'identité logique d'une version historique de workflow".to_owned(),
    )
}

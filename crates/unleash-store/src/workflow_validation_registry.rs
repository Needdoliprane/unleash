//! Published registry versions available to workflow validation.

use unleash_domain::{ProjectId, Sha256Digest};

use crate::{StoreError, UnleashStore, workflow_run_plan::parse_hash};

/// One published version with its qualified registry identity and content digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowValidationRegistryEntry {
    /// Registry namespace of the entry, such as role or skill.
    pub entry_kind: String,
    /// Scope kind of the entry.
    pub scope_kind: String,
    /// Exact owner key of the scope. The global owner key is `global`.
    pub scope_owner_key: String,
    /// Logical identifier within the qualified namespace.
    pub entry_id: String,
    /// Numeric version of that entry.
    pub version: u64,
    /// Durable identity of the published version.
    pub registry_version_id: String,
    /// SHA-256 digest of the retained bundle.
    pub content_hash: Sha256Digest,
}

impl UnleashStore {
    /// Read the published global and project registry versions in a single snapshot.
    ///
    /// The caller must authorize the project before reading. Each result has a live object
    /// record and its exact live content reference. Results are ordered by qualified identity
    /// and numeric version.
    ///
    /// # Errors
    /// Returns a store error on snapshot failure or invalid persisted metadata.
    pub fn read_workflow_validation_registry_entries(
        &self,
        project: ProjectId,
    ) -> Result<Vec<WorkflowValidationRegistryEntry>, StoreError> {
        self.read_snapshot(|conn, _| {
            let mut statement = conn.prepare(
                "SELECT v.entry_kind, v.scope_kind, v.scope_owner_key, v.entry_id, v.version,
                        v.registry_version_id, v.content_hash
                   FROM registry_versions v
                   JOIN object_records o ON o.object_hash=v.content_hash AND o.state='live'
                   JOIN object_references rr ON rr.object_hash=o.object_hash
                    AND rr.owner_kind='registry_version' AND rr.owner_id=v.registry_version_id
                    AND rr.source_field='content_hash' AND rr.state='live'
                  WHERE v.publication_state='published'
                    AND ((v.scope_kind='global' AND v.scope_owner_key='global')
                        OR (v.scope_kind='project' AND v.scope_owner_key=?1))
                  ORDER BY v.entry_kind, v.scope_kind, v.scope_owner_key, v.entry_id, v.version",
            )?;
            let mut rows = statement.query([project.to_string()])?;
            let mut entries = Vec::new();
            while let Some(row) = rows.next()? {
                let version = u64::try_from(row.get::<_, i64>(4)?).map_err(|_| {
                    StoreError::InvariantViolation("invalid published registry version".to_owned())
                })?;
                let content_hash: String = row.get(6)?;
                entries.push(WorkflowValidationRegistryEntry {
                    entry_kind: row.get(0)?,
                    scope_kind: row.get(1)?,
                    scope_owner_key: row.get(2)?,
                    entry_id: row.get(3)?,
                    version,
                    registry_version_id: row.get(5)?,
                    content_hash: parse_hash(&content_hash)?,
                });
            }
            Ok(entries)
        })
    }
}

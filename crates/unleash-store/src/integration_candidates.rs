// SPDX-License-Identifier: Apache-2.0
//! Persistance des coordonnées Git préparées, liée au rattachement de projet observé.

use std::{fmt, sync::Arc};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use unleash_domain::{IdGeneratorPort, ProjectId, Revision, Sha256Digest};
use unleash_protocol::{GitObjectId, is_worktree_branch_ref};
use uuid::Uuid;

use crate::commands::{ensure_command_write_mode, read_daemon_state_tx};
use crate::projects_settings::get_project_conn;
use crate::{StoreError, UnleashStore, WriteCriticality};

/// Identifiant durable d'un candidat d'intégration alloué par le Store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IntegrationCandidateId(Uuid);

impl IntegrationCandidateId {
    /// Convertit un UUID déjà résolu en identifiant de candidat.
    #[must_use]
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }

    /// Retourne l'identifiant UUID du candidat.
    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl fmt::Display for IntegrationCandidateId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Précondition constatée par le préparateur sur la branche cible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntegrationTargetPrecondition {
    /// La branche directe pointe vers ce commit.
    ObservedOid(GitObjectId),
    /// La branche est absente et sa création reste conditionnelle.
    RefAbsent,
}

impl IntegrationTargetPrecondition {
    const fn observed_oid(&self) -> Option<&GitObjectId> {
        match self {
            Self::ObservedOid(oid) => Some(oid),
            Self::RefAbsent => None,
        }
    }
}

/// Branche directe résolue par le préparateur sous un profil Git épinglé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectIntegrationTarget {
    /// Nom complet dans le namespace des branches locales.
    pub ref_name: String,
    /// État attendu pour le CAS de publication.
    pub precondition: IntegrationTargetPrecondition,
    /// Empreinte du profil Git qui a produit l'observation.
    pub git_profile_digest: Sha256Digest,
}

/// Résultat de la préparation Git remis au writer interne.
#[derive(Debug)]
pub struct PreparedIntegrationCandidateInput {
    /// Projet dont le dépôt a été résolu par le préparateur.
    pub project_id: ProjectId,
    /// Révision du projet à la résolution du rattachement.
    pub expected_project_revision: Revision,
    /// Identifiant du dépôt dans le projet.
    pub repo_id: String,
    /// Cible et précondition observées.
    pub target: DirectIntegrationTarget,
    /// Commit source de la préparation.
    pub source_oid: GitObjectId,
    /// Commit candidat à publier.
    pub new_oid: GitObjectId,
}

/// Coordonnées immuables d'un candidat conservé par le Store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationCandidateRecord {
    /// Identifiant généré lors de l'écriture.
    pub candidate_id: IntegrationCandidateId,
    /// Révision du candidat.
    pub revision: Revision,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Révision du rattachement au moment de l'écriture.
    pub project_revision: Revision,
    /// Identifiant du dépôt dans ce projet.
    pub repo_id: String,
    /// Chemin du dépôt provenant du rattachement confirmé par le writer.
    pub repository_root_path: String,
    /// Ref directe, précondition et profil d'origine.
    pub target: DirectIntegrationTarget,
    /// Commit source retenu.
    pub source_oid: GitObjectId,
    /// Commit candidat retenu.
    pub new_oid: GitObjectId,
}

impl UnleashStore {
    /// Conserve les coordonnées du candidat préparé et le rattachement résolu à cette révision.
    ///
    /// Le producteur porte la preuve de la préparation Git. Ce port effectue les contrôles de
    /// forme et confirme le rattachement dans la transaction d'insertion.
    ///
    /// # Errors
    /// Refuse la récupération en lecture seule, une révision périmée, un dépôt absent ou ambigu,
    /// des coordonnées Git invalides ou un échec de stockage.
    pub fn record_prepared_integration_candidate(
        &self,
        input: PreparedIntegrationCandidateInput,
    ) -> Result<IntegrationCandidateRecord, StoreError> {
        let id_generator = Arc::clone(&self.config().id_generator);
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            record_prepared_integration_candidate_tx(tx, input, id_generator.as_ref())
        })
    }

    /// Relit les coordonnées conservées dans le projet demandé.
    ///
    /// La publication doit comparer le rattachement et la précondition retenus à ses
    /// observations courantes avant l'effet.
    ///
    /// # Errors
    /// Retourne `NotFound` si le candidat manque dans le projet, ou une erreur de lecture.
    pub fn get_integration_candidate(
        &self,
        project_id: ProjectId,
        candidate_id: IntegrationCandidateId,
    ) -> Result<IntegrationCandidateRecord, StoreError> {
        self.project_snapshot(|conn| {
            read_integration_candidate_conn(conn, project_id, candidate_id)
        })
        .map(|snapshot| snapshot.value)
    }
}

pub(crate) fn record_prepared_integration_candidate_tx(
    tx: &Transaction<'_>,
    input: PreparedIntegrationCandidateInput,
    id_generator: &dyn IdGeneratorPort,
) -> Result<IntegrationCandidateRecord, StoreError> {
    record_candidate_with_id_tx(tx, input, || {
        IntegrationCandidateId::from_uuid(id_generator.new_uuid())
    })
}

pub(crate) fn record_candidate_with_id_tx(
    tx: &Transaction<'_>,
    input: PreparedIntegrationCandidateInput,
    allocate_id: impl FnOnce() -> IntegrationCandidateId,
) -> Result<IntegrationCandidateRecord, StoreError> {
    ensure_command_write_mode(&read_daemon_state_tx(tx)?)?;
    validate_git_coordinates(&input.target, &input.source_oid, &input.new_oid).map_err(invalid)?;
    let project = get_project_conn(tx, input.project_id)?;
    if project.revision != input.expected_project_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: project.revision,
            expected_revision: input.expected_project_revision,
            command_id: None,
        });
    }
    let mut repositories = project
        .repositories
        .into_iter()
        .filter(|repo| repo.repo_id == input.repo_id);
    let repository = repositories
        .next()
        .ok_or_else(|| StoreError::NotFound("dépôt rattaché au projet".to_owned()))?;
    if repositories.next().is_some() {
        return Err(invalid("identifiant de dépôt ambigu dans le projet"));
    }
    let record = IntegrationCandidateRecord {
        candidate_id: allocate_id(),
        revision: Revision::INITIAL,
        project_id: input.project_id,
        project_revision: project.revision,
        repo_id: repository.repo_id,
        repository_root_path: repository.root_path,
        target: input.target,
        source_oid: input.source_oid,
        new_oid: input.new_oid,
    };
    insert_candidate(tx, &record)?;
    Ok(record)
}

fn validate_git_coordinates(
    target: &DirectIntegrationTarget,
    source_oid: &GitObjectId,
    new_oid: &GitObjectId,
) -> Result<(), &'static str> {
    if !is_worktree_branch_ref(&target.ref_name) {
        return Err("la cible doit être une branche locale complète");
    }
    let old_oid = target.precondition.observed_oid();
    for oid in [old_oid, Some(source_oid), Some(new_oid)]
        .into_iter()
        .flatten()
    {
        if oid.format != new_oid.format
            || oid.is_null()
            || GitObjectId::parse(oid.format, &oid.hex).is_err()
        {
            return Err("les OID Git doivent être non nuls et au même format");
        }
    }
    Ok(())
}

fn insert_candidate(
    conn: &Connection,
    record: &IntegrationCandidateRecord,
) -> Result<(), StoreError> {
    let old_oid = record
        .target
        .precondition
        .observed_oid()
        .map(serde_json::to_string)
        .transpose()?;
    conn.execute(
        "INSERT INTO integration_candidates (
             candidate_id, project_id, project_revision, revision, repo_id, repository_root_path,
             target_ref, git_profile_digest, old_oid_json, source_oid_json, new_oid_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            record.candidate_id.to_string(),
            record.project_id.to_string(),
            revision_to_sql(record.project_revision)?,
            revision_to_sql(record.revision)?,
            record.repo_id,
            record.repository_root_path,
            record.target.ref_name,
            record.target.git_profile_digest.as_prefixed_str(),
            old_oid,
            serde_json::to_string(&record.source_oid)?,
            serde_json::to_string(&record.new_oid)?,
        ],
    )?;
    Ok(())
}

struct CandidateRow {
    project_revision: i64,
    revision: i64,
    repo_id: String,
    repository_root_path: String,
    target_ref: String,
    profile_digest: String,
    old_oid: Option<String>,
    source_oid: String,
    new_oid: String,
}

pub(crate) fn read_integration_candidate_conn(
    conn: &Connection,
    project_id: ProjectId,
    candidate_id: IntegrationCandidateId,
) -> Result<IntegrationCandidateRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT project_revision, revision, repo_id, repository_root_path, target_ref,
                    git_profile_digest, old_oid_json, source_oid_json, new_oid_json
             FROM integration_candidates WHERE project_id = ?1 AND candidate_id = ?2",
            params![project_id.to_string(), candidate_id.to_string()],
            |row| {
                Ok(CandidateRow {
                    project_revision: row.get("project_revision")?,
                    revision: row.get("revision")?,
                    repo_id: row.get("repo_id")?,
                    repository_root_path: row.get("repository_root_path")?,
                    target_ref: row.get("target_ref")?,
                    profile_digest: row.get("git_profile_digest")?,
                    old_oid: row.get("old_oid_json")?,
                    source_oid: row.get("source_oid_json")?,
                    new_oid: row.get("new_oid_json")?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound("candidat d'intégration".to_owned()))?;
    let old_oid = row.old_oid.as_deref().map(decode_oid).transpose()?;
    let target = DirectIntegrationTarget {
        ref_name: row.target_ref,
        precondition: old_oid.map_or(
            IntegrationTargetPrecondition::RefAbsent,
            IntegrationTargetPrecondition::ObservedOid,
        ),
        git_profile_digest: row
            .profile_digest
            .parse()
            .map_err(|_| corrupt("empreinte de profil Git illisible"))?,
    };
    let source_oid = decode_oid(&row.source_oid)?;
    let new_oid = decode_oid(&row.new_oid)?;
    validate_git_coordinates(&target, &source_oid, &new_oid).map_err(corrupt)?;
    Ok(IntegrationCandidateRecord {
        candidate_id,
        revision: revision_from_sql(row.revision)?,
        project_id,
        project_revision: revision_from_sql(row.project_revision)?,
        repo_id: row.repo_id,
        repository_root_path: row.repository_root_path,
        target,
        source_oid,
        new_oid,
    })
}

fn decode_oid(value: &str) -> Result<GitObjectId, StoreError> {
    serde_json::from_str(value).map_err(|_| corrupt("OID Git conservé illisible"))
}

fn revision_to_sql(revision: Revision) -> Result<i64, StoreError> {
    i64::try_from(revision.as_u64())
        .map_err(|_| StoreError::InvariantViolation("révision du candidat hors plage".to_owned()))
}

fn revision_from_sql(revision: i64) -> Result<Revision, StoreError> {
    u64::try_from(revision)
        .map(Revision::new)
        .map_err(|_| corrupt("révision du candidat hors plage"))
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}

fn corrupt(message: &str) -> StoreError {
    StoreError::StorageCorrupt(format!("candidat d'intégration : {message}"))
}

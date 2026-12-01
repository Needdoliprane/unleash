// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle de la publication d'intégration Git et du cycle de vie des
//! worktrees F010 (`integration_publications`, `worktrees`, `workspaces`).
//!
//! Garanti par construction :
//! - aucune issue `outcome_unknown` (sur l'action, la publication existante ou le statut de
//!   réconciliation) n'est jamais promue en succès (`published`) ;
//! - toute publication vérifie le candidat immuable, sa révision, le bail `resource_leases` et
//!   son epoch (`StaleFence` si obsolète) ;
//! - le retrait d'un worktree (`RetireWorktree`) vérifie la révision optimiste, l'idempotence,
//!   l'absence de processus actif (`ACTIVE_PROCESS`) et l'absence de travail non committé
//!   (`DIRTY_WORKTREE`), puis retire atomiquement les `workspaces` rattachés.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, EvidenceId, LeaseId, ProjectId, ReceiptId,
    RequestId, Revision, TimestampMs, WorktreeId,
};
use unleash_protocol::{EventCursor, GitObjectId, ReasonCode, canonical_sha256};

use crate::commands::{ensure_command_write_mode, read_daemon_state_tx};
use crate::integration_candidates::{
    IntegrationCandidateId, IntegrationTargetPrecondition, read_integration_candidate_conn,
};
use crate::{StoreConfig, StoreError, UnleashStore, WriteCriticality};

/// Contexte d'autorité et d'idempotence d'une commande F010.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationCommandContext {
    /// Acteur authentifié résolu par le daemon.
    pub actor_id: ActorId,
    /// Identifiant de commande idempotent (`PRIMARY KEY (actor_id, command_id)`).
    pub command_id: CommandId,
    /// Identifiant de requête IPC de transport.
    pub request_id: RequestId,
    /// Lignée d'autorité active exigée pour la mutation.
    pub authority_generation: AuthorityGeneration,
}

/// État durable d'une publication d'intégration (`integration_publications.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationPublicationState {
    /// Intention de publication engagée avant dispatch.
    Intended,
    /// Effet de publication en cours d'exécution.
    InFlight,
    /// Publication confirmée avec succès.
    Published,
    /// Publication en échec avéré.
    Failed,
    /// Issue de publication inconnue (jamais promue en succès sans réconciliation).
    OutcomeUnknown,
    /// Issue précédemment incertaine réconciliée par observation probante.
    Reconciled,
}

impl IntegrationPublicationState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Intended => "intended",
            Self::InFlight => "in_flight",
            Self::Published => "published",
            Self::Failed => "failed",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::Reconciled => "reconciled",
        }
    }

    const fn event_type(self) -> &'static str {
        match self {
            Self::Intended | Self::InFlight => "IntegrationPublishIntended",
            Self::Published | Self::Failed | Self::OutcomeUnknown => "IntegrationEffectObserved",
            Self::Reconciled => "GitActionReconciled",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "intended" => Ok(Self::Intended),
            "in_flight" => Ok(Self::InFlight),
            "published" => Ok(Self::Published),
            "failed" => Ok(Self::Failed),
            "outcome_unknown" => Ok(Self::OutcomeUnknown),
            "reconciled" => Ok(Self::Reconciled),
            other => Err(StoreError::StorageCorrupt(format!(
                "integration_publications.state inconnu : {other}"
            ))),
        }
    }
}

/// Statut métier fermé de réconciliation Git (`integration_publications.reconciliation_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitReconciliationStatus {
    /// L'effet exact a été observé sur la cible.
    EffectObserved,
    /// L'état cible souhaité est déjà présent.
    DesiredStatePresent,
    /// Le commit candidat est déjà inclus dans la cible.
    CandidateIncluded,
    /// La cible a divergé par rapport au candidat.
    TargetDiverged,
    /// L'observation du dépôt est indisponible.
    ObservationUnavailable,
    /// Issue toujours inconnue (interdit toute promotion en succès).
    OutcomeUnknown,
}

impl GitReconciliationStatus {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::EffectObserved => "effect_observed",
            Self::DesiredStatePresent => "desired_state_present",
            Self::CandidateIncluded => "candidate_included",
            Self::TargetDiverged => "target_diverged",
            Self::ObservationUnavailable => "observation_unavailable",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }

    const fn is_conclusive_for_reconciliation(self) -> bool {
        matches!(
            self,
            Self::EffectObserved
                | Self::DesiredStatePresent
                | Self::CandidateIncluded
                | Self::TargetDiverged
        )
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "effect_observed" => Ok(Self::EffectObserved),
            "desired_state_present" => Ok(Self::DesiredStatePresent),
            "candidate_included" => Ok(Self::CandidateIncluded),
            "target_diverged" => Ok(Self::TargetDiverged),
            "observation_unavailable" => Ok(Self::ObservationUnavailable),
            "outcome_unknown" => Ok(Self::OutcomeUnknown),
            other => Err(StoreError::StorageCorrupt(format!(
                "integration_publications.reconciliation_status inconnu : {other}"
            ))),
        }
    }
}

/// Enregistrement durable d'une publication d'intégration (`integration_publications`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationPublicationRecord {
    /// Identifiant unique de la publication.
    pub publication_id: String,
    /// Candidat immuable publié.
    #[serde(with = "serde_candidate_id")]
    pub candidate_id: IntegrationCandidateId,
    /// Révision du candidat vérifiée à l'engagement.
    pub candidate_revision: Revision,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant du dépôt dans le projet.
    pub repo_id: String,
    /// Référence cible complète (`refs/heads/...`).
    pub target_ref: String,
    /// Action broker unique liée à cette publication.
    pub action_id: ActionId,
    /// Bail de cible détenu pour la publication.
    pub lease_id: LeaseId,
    /// Époque/fence vérifiée du bail.
    pub lease_epoch: u64,
    /// Scope d'autorisation de l'intégration.
    pub scope_id: String,
    /// État courant de la publication.
    pub state: IntegrationPublicationState,
    /// Statut de réconciliation Git éventuel.
    pub reconciliation_status: Option<GitReconciliationStatus>,
    /// Ancien OID observé sur la cible éventuel.
    pub observed_old_oid: Option<GitObjectId>,
    /// Nouvel OID observé sur la cible éventuel.
    pub observed_new_oid: Option<GitObjectId>,
    /// Preuve durable éventuellement rattachée dans `evidence`.
    pub evidence_id: Option<EvidenceId>,
    /// Reçu de commande ayant engagé la dernière transition.
    pub command_receipt_id: ReceiptId,
    /// Révision optimiste de la publication.
    pub revision: Revision,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Requête de création ou mise à jour d'une publication d'intégration (`PublishIntegration`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishIntegrationRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: IntegrationCommandContext,
    /// Identifiant de la publication.
    pub publication_id: String,
    /// Projet propriétaire du candidat.
    pub project_id: ProjectId,
    /// Candidat immuable à publier.
    #[serde(with = "serde_candidate_id")]
    pub candidate_id: IntegrationCandidateId,
    /// Révision attendue du candidat.
    pub expected_candidate_revision: Revision,
    /// Identifiant du dépôt (doit correspondre au candidat).
    pub repo_id: String,
    /// Référence cible complète (doit correspondre au candidat).
    pub target_ref: String,
    /// Action broker durable portant l'effet externe.
    pub action_id: ActionId,
    /// Bail actif détenu sur la cible.
    pub lease_id: LeaseId,
    /// Époque/fence attendue du bail.
    pub lease_epoch: u64,
    /// Scope d'intégration autorisé.
    pub scope_id: String,
    /// État cible de la publication.
    pub state: IntegrationPublicationState,
    /// Statut de réconciliation Git éventuel.
    pub reconciliation_status: Option<GitReconciliationStatus>,
    /// Ancien OID observé éventuel.
    pub observed_old_oid: Option<GitObjectId>,
    /// Nouvel OID observé éventuel.
    pub observed_new_oid: Option<GitObjectId>,
    /// Preuve durable éventuelle dans `evidence`.
    pub evidence_id: Option<EvidenceId>,
    /// Révision attendue de la publication (`0` à la création).
    pub expected_revision: Revision,
}

/// Résultat d'une commande `PublishIntegration`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationPublicationResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// Enregistrement engagé dans `integration_publications`.
    pub publication: IntegrationPublicationRecord,
}

/// Requête de retrait contrôlé d'un worktree (`RetireWorktree`, F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetireWorktreeRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: IntegrationCommandContext,
    /// Projet propriétaire du worktree.
    pub project_id: ProjectId,
    /// Identifiant du worktree à retirer.
    pub worktree_id: WorktreeId,
    /// Révision optimiste attendue dans `worktrees`.
    pub expected_revision: Revision,
    /// Motif explicite du retrait.
    pub reason: String,
    /// Politique de rétention appliquée (ex. `standard_q12`, `immediate_operator`).
    pub retention_policy: String,
    /// Indique si le worktree porte du travail non committé ou non atteignable (`DIRTY_WORKTREE`).
    pub is_dirty: bool,
}

/// Enregistrement durable d'un worktree dans `worktrees`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeRecord {
    /// Identifiant du worktree.
    pub worktree_id: WorktreeId,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant du dépôt dans le projet.
    pub repo_id: String,
    /// Chemin canonique du worktree.
    pub canonical_path: String,
    /// État du worktree (`active`, `retired`, etc.).
    pub state: String,
    /// Révision optimiste.
    pub revision: Revision,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
}

/// Résultat d'une commande `RetireWorktree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetireWorktreeResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// Worktree passé à l'état `retired`.
    pub worktree: WorktreeRecord,
    /// Identifiants des `workspaces` rattachés passés atomiquement à l'état `retired`.
    pub retired_workspace_ids: Vec<String>,
}

/// Projection détaillée d'un worktree (`GetWorktree`, F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeProjection {
    /// Enregistrement du worktree.
    pub worktree: WorktreeRecord,
    /// Identifiants des espaces de travail (`workspaces`) rattachés à ce worktree.
    pub linked_workspace_ids: Vec<String>,
    /// Nombre de processus actifs encore rattachés à ce worktree.
    pub active_process_count: u64,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

/// Requête de projection d'état/révision/diff référencé (`GetWorkspaceDiff`, F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorkspaceDiffQuery {
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Espace de travail demandé (au moins l'un de `workspace_id` ou `worktree_id` est requis).
    pub workspace_id: Option<String>,
    /// Worktree demandé.
    pub worktree_id: Option<WorktreeId>,
    /// Candidat d'intégration spécifique à projeter (sinon dernier candidat du dépôt).
    #[serde(default, with = "serde_opt_candidate_id")]
    pub candidate_id: Option<IntegrationCandidateId>,
    /// Snapshot de base de comparaison optionnel dans `source_snapshots`.
    pub base_snapshot_id: Option<String>,
}

/// Référence de snapshot projetée dans `GetWorkspaceDiff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotDiffRef {
    /// Identifiant du snapshot.
    pub snapshot_id: String,
    /// Référence de source.
    pub source_ref: String,
    /// Empreinte de contenu.
    pub content_digest: String,
    /// Génération de source.
    pub generation: u64,
    /// Cohérence de capture.
    pub consistency: String,
    /// État (`live` ou `tombstone`).
    pub state: String,
}

/// Coordonnées Git référencées par le diff de l'espace de travail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateDiffRef {
    /// Identifiant du candidat.
    #[serde(with = "serde_candidate_id")]
    pub candidate_id: IntegrationCandidateId,
    /// Révision du candidat.
    pub candidate_revision: Revision,
    /// Branche cible complète.
    pub target_ref: String,
    /// Ancien OID de précondition (absent si `ref_absent`).
    pub expected_old_oid: Option<GitObjectId>,
    /// OID source du candidat.
    pub source_oid: GitObjectId,
    /// Nouvel OID candidat.
    pub new_oid: GitObjectId,
    /// Identifiant de la dernière publication rattachée s'il en existe une.
    pub publication_id: Option<String>,
    /// État de la publication rattachée.
    pub publication_state: Option<IntegrationPublicationState>,
    /// Statut de réconciliation Git éventuel.
    pub reconciliation_status: Option<GitReconciliationStatus>,
    /// Ancien OID observé lors de la publication.
    pub observed_old_oid: Option<GitObjectId>,
    /// Nouvel OID observé lors de la publication.
    pub observed_new_oid: Option<GitObjectId>,
}

/// Projection complète retournée par `GetWorkspaceDiff` (F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceDiffProjection {
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant d'espace de travail résolu éventuel.
    pub workspace_id: Option<String>,
    /// État courant de l'espace de travail.
    pub workspace_state: Option<String>,
    /// Révision courante de l'espace de travail.
    pub workspace_revision: Option<Revision>,
    /// Chemin racine canonique de l'espace de travail ou du worktree.
    pub root_path: String,
    /// Worktree rattaché résolu éventuel.
    pub worktree: Option<WorktreeRecord>,
    /// Snapshot de base de comparaison éventuel.
    pub base_snapshot: Option<SnapshotDiffRef>,
    /// Snapshot actif courant de l'espace de travail éventuel.
    pub active_snapshot: Option<SnapshotDiffRef>,
    /// Candidat et publication Git référencés pour le dépôt.
    pub candidate_diff: Option<CandidateDiffRef>,
    /// Indique si une différence est référencée entre base et actif ou entre `source_oid` et `new_oid`.
    pub has_diff_reference: bool,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

impl UnleashStore {
    /// Enregistre ou met à jour une publication d'intégration dans `integration_publications`
    /// (`PublishIntegration`, F010).
    ///
    /// Ne promeut jamais une issue `outcome_unknown` en succès (`published`).
    ///
    /// # Errors
    /// Refuse un candidat absent ou de révision divergente, une cible/dépôt incompatible, un bail
    /// absent/inactif ou d'epoch obsolète (`StaleFence`), une tentative de promotion d'une issue
    /// `outcome_unknown` en succès (`ActionOutcomeUnknown`), une preuve absente ou un conflit
    /// d'idempotence/révision.
    pub fn publish_integration(
        &self,
        request: PublishIntegrationRequest,
    ) -> Result<IntegrationPublicationResult, StoreError> {
        validate_publish_request(&request)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("PublishIntegration", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "PublishIntegration", digest)?
            {
                return Ok(replayed);
            }
            tx_publish_integration(tx, &config, now, &request, digest)
        })
    }

    /// Retire un worktree (`RetireWorktree`, F010) et marque atomiquement ses `workspaces`
    /// rattachés comme `retired`.
    ///
    /// # Errors
    /// Refuse un worktree absent, déjà retiré, une révision obsolète, un processus actif
    /// (`ResourceBusy/ACTIVE_PROCESS`), un worktree sale (`ResourceBusy/DIRTY_WORKTREE`) ou un
    /// conflit d'idempotence.
    pub fn retire_worktree(
        &self,
        request: RetireWorktreeRequest,
    ) -> Result<RetireWorktreeResult, StoreError> {
        validate_non_empty(&request.reason, "reason")?;
        validate_non_empty(&request.retention_policy, "retention_policy")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("RetireWorktree", &request)?;
            if let Some(replayed) = check_replay_tx(tx, &request.command, "RetireWorktree", digest)?
            {
                return Ok(replayed);
            }
            tx_retire_worktree(tx, &config, now, &request, digest)
        })
    }

    /// Lit l'état durable d'un worktree, ses espaces de travail et ses processus actifs
    /// (`GetWorktree`, F010).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le worktree n'appartient pas au projet ou est absent.
    pub fn get_worktree(
        &self,
        project_id: ProjectId,
        worktree_id: WorktreeId,
    ) -> Result<WorktreeProjection, StoreError> {
        let snapshot = self.project_snapshot(move |conn| {
            let worktree = read_worktree_conn(conn, project_id, worktree_id)?;
            let wt_str = worktree_id.to_string();
            let mut ws_stmt = conn.prepare(
                "SELECT workspace_id FROM workspaces WHERE worktree_id = ?1 ORDER BY workspace_id ASC",
            )?;
            let linked_workspace_ids: Vec<String> = ws_stmt
                .query_map([&wt_str], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let active_count_i64: i64 = conn.query_row(
                "SELECT COUNT(*) FROM processes
                  WHERE worktree_id = ?1
                    AND state IN ('prepared', 'live', 'suspect', 'unknown')",
                [&wt_str],
                |row| row.get(0),
            )?;
            let active_process_count = i64_to_u64(active_count_i64, "active_process_count")?;
            Ok((worktree, linked_workspace_ids, active_process_count))
        })?;
        Ok(WorktreeProjection {
            worktree: snapshot.value.0,
            linked_workspace_ids: snapshot.value.1,
            active_process_count: snapshot.value.2,
            watermark: snapshot.cursor,
        })
    }

    /// Projette l'état, les révisions de snapshots et les références Git de diff pour un
    /// workspace ou worktree (`GetWorkspaceDiff`, F010).
    ///
    /// # Errors
    /// Refuse une requête sans `workspace_id` ni `worktree_id`, ou un workspace, worktree,
    /// snapshot ou candidat absent/hors projet.
    pub fn get_workspace_diff(
        &self,
        query: GetWorkspaceDiffQuery,
    ) -> Result<WorkspaceDiffProjection, StoreError> {
        if query.workspace_id.is_none() && query.worktree_id.is_none() {
            return Err(invalid_arg(
                "GetWorkspaceDiff exige au moins workspace_id ou worktree_id",
            ));
        }
        if let Some(ws_id) = &query.workspace_id {
            validate_non_empty(ws_id, "workspace_id")?;
        }
        if let Some(base_id) = &query.base_snapshot_id {
            validate_non_empty(base_id, "base_snapshot_id")?;
        }
        let snapshot = self.project_snapshot(move |conn| read_workspace_diff_conn(conn, &query))?;
        let mut projection = snapshot.value;
        projection.watermark = snapshot.cursor;
        Ok(projection)
    }
}

// ============================================================================
// Implémentations transactionnelles d'écriture
// ============================================================================

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique PublishIntegration (vérification candidat/bail/outcome_unknown, upsert, événement et reçu)"
)]
fn tx_publish_integration(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &PublishIntegrationRequest,
    digest: unleash_domain::Sha256Digest,
) -> Result<IntegrationPublicationResult, StoreError> {
    let candidate = read_integration_candidate_conn(tx, req.project_id, req.candidate_id)?;
    ensure_revision(
        candidate.revision,
        req.expected_candidate_revision,
        req.command.command_id,
    )?;
    if candidate.repo_id != req.repo_id || candidate.target.ref_name != req.target_ref {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "repo_id ou target_ref diverge du candidat d'intégration immuable".to_owned(),
        });
    }

    validate_lease_for_publish_tx(tx, req.lease_id, req.lease_epoch)?;
    let action_state = read_action_state_tx(tx, req.action_id)?;
    validate_outcome_unknown_invariants(
        req.action_id,
        &action_state,
        req.state,
        req.reconciliation_status,
        req.evidence_id,
    )?;

    if let Some(evidence_id) = req.evidence_id {
        let ev_available: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM evidence WHERE evidence_id = ?1 AND availability = 'available')",
            [evidence_id.to_string()],
            |row| row.get(0),
        )?;
        if !ev_available {
            return Err(StoreError::EvidenceUnavailable(format!(
                "preuve '{evidence_id}' absente ou indisponible"
            )));
        }
    }

    let old_oid_json = req
        .observed_old_oid
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let new_oid_json = req
        .observed_new_oid
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let project_str = req.project_id.to_string();

    let (next_rev, created_at_ms) = if let Some(current) =
        read_publication_conn(tx, &req.publication_id)?
    {
        ensure_revision(
            current.revision,
            req.expected_revision,
            req.command.command_id,
        )?;
        if current.candidate_id != req.candidate_id
            || current.project_id != req.project_id
            || current.action_id != req.action_id
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "candidat, projet et action d'une publication sont immuables".to_owned(),
            });
        }
        if current.state == IntegrationPublicationState::OutcomeUnknown
            && req.state == IntegrationPublicationState::Published
        {
            return Err(StoreError::ActionOutcomeUnknown {
                action_id: req.action_id,
                detail: "une publication en outcome_unknown ne peut jamais être promue directement en published ; réconciliation obligatoire".to_owned(),
            });
        }
        if current.state == IntegrationPublicationState::OutcomeUnknown
            && req.state == IntegrationPublicationState::Reconciled
            && (req.evidence_id.is_none()
                || !req
                    .reconciliation_status
                    .is_some_and(GitReconciliationStatus::is_conclusive_for_reconciliation))
        {
            return Err(StoreError::ActionOutcomeUnknown {
                action_id: req.action_id,
                detail: "la réconciliation d'une issue outcome_unknown exige un statut conclusif et une preuve durable".to_owned(),
            });
        }
        let rev = current.revision.next();
        tx.execute(
            "UPDATE integration_publications
                SET lease_id = ?1,
                    lease_epoch = ?2,
                    scope_id = ?3,
                    state = ?4,
                    reconciliation_status = ?5,
                    observed_old_oid_json = ?6,
                    observed_new_oid_json = ?7,
                    evidence_id = ?8,
                    command_receipt_id = ?9,
                    revision = ?10,
                    updated_at_ms = ?11
              WHERE publication_id = ?12",
            params![
                req.lease_id.to_string(),
                u64_to_i64(req.lease_epoch, "lease_epoch")?,
                req.scope_id,
                req.state.as_str(),
                req.reconciliation_status.map(|s| s.as_str().to_owned()),
                old_oid_json,
                new_oid_json,
                req.evidence_id.map(|id| id.to_string()),
                receipt_id.to_string(),
                rev_to_i64(rev)?,
                now.as_i64(),
                req.publication_id,
            ],
        )?;
        (rev, current.created_at_ms)
    } else {
        ensure_revision(
            Revision::INITIAL,
            req.expected_revision,
            req.command.command_id,
        )?;
        let rev = Revision::new(1);
        tx.execute(
            "INSERT INTO integration_publications(
                publication_id, candidate_id, candidate_revision, project_id, repo_id, target_ref,
                action_id, lease_id, lease_epoch, scope_id, state, reconciliation_status,
                observed_old_oid_json, observed_new_oid_json, evidence_id, command_receipt_id,
                revision, created_at_ms, updated_at_ms
             ) VALUES(
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16,
                ?17, ?18, ?18
             )",
            params![
                req.publication_id,
                req.candidate_id.to_string(),
                rev_to_i64(candidate.revision)?,
                project_str,
                candidate.repo_id,
                candidate.target.ref_name,
                req.action_id.to_string(),
                req.lease_id.to_string(),
                u64_to_i64(req.lease_epoch, "lease_epoch")?,
                req.scope_id,
                req.state.as_str(),
                req.reconciliation_status.map(|s| s.as_str().to_owned()),
                old_oid_json,
                new_oid_json,
                req.evidence_id.map(|id| id.to_string()),
                receipt_id.to_string(),
                rev_to_i64(rev)?,
                now.as_i64(),
            ],
        )?;
        (rev, now)
    };

    let publication = IntegrationPublicationRecord {
        publication_id: req.publication_id.clone(),
        candidate_id: req.candidate_id,
        candidate_revision: candidate.revision,
        project_id: req.project_id,
        repo_id: candidate.repo_id,
        target_ref: candidate.target.ref_name,
        action_id: req.action_id,
        lease_id: req.lease_id,
        lease_epoch: req.lease_epoch,
        scope_id: req.scope_id.clone(),
        state: req.state,
        reconciliation_status: req.reconciliation_status,
        observed_old_oid: req.observed_old_oid.clone(),
        observed_new_oid: req.observed_new_oid.clone(),
        evidence_id: req.evidence_id,
        command_receipt_id: receipt_id,
        revision: next_rev,
        created_at_ms,
        updated_at_ms: now,
    };
    let result = IntegrationPublicationResult {
        receipt_id,
        publication,
    };
    let payload = json!({
        "publication_id": req.publication_id,
        "candidate_id": req.candidate_id.to_string(),
        "action_id": req.action_id.to_string(),
        "lease_id": req.lease_id.to_string(),
        "lease_epoch": req.lease_epoch,
        "state": req.state.as_str(),
        "reconciliation_status": req.reconciliation_status.map(|s| s.as_str()),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "integration_publication",
        &req.publication_id,
        next_rev,
        req.state.event_type(),
        Some(&project_str),
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "PublishIntegration",
        digest,
        &req.publication_id,
        Some(seq),
        &result,
    )?;
    Ok(result)
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RetireWorktree (gardes dirty/processus actif, retrait worktree+workspaces, événement et reçu)"
)]
fn tx_retire_worktree(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RetireWorktreeRequest,
    digest: unleash_domain::Sha256Digest,
) -> Result<RetireWorktreeResult, StoreError> {
    let mut worktree = read_worktree_conn(tx, req.project_id, req.worktree_id)?;
    ensure_revision(
        worktree.revision,
        req.expected_revision,
        req.command.command_id,
    )?;
    if worktree.state == "retired" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("worktree '{}' déjà retiré", req.worktree_id),
        });
    }
    if req.is_dirty {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DirtyWorktree),
            message: format!(
                "worktree '{}' contient du travail non committé ou non atteignable",
                req.worktree_id
            ),
        });
    }
    let wt_str = req.worktree_id.to_string();
    let active_processes: i64 = tx.query_row(
        "SELECT COUNT(*) FROM processes
          WHERE worktree_id = ?1
            AND state IN ('prepared', 'live', 'suspect', 'unknown')",
        [&wt_str],
        |row| row.get(0),
    )?;
    if active_processes > 0 {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ActiveProcess),
            message: format!(
                "worktree '{}' encore utilisé par {active_processes} processus actif(s)",
                req.worktree_id
            ),
        });
    }

    let next_rev = worktree.revision.next();
    tx.execute(
        "UPDATE worktrees SET state = 'retired', revision = ?1 WHERE worktree_id = ?2",
        params![rev_to_i64(next_rev)?, wt_str],
    )?;

    let mut ws_stmt = tx.prepare(
        "SELECT workspace_id FROM workspaces
          WHERE worktree_id = ?1 AND state != 'retired'
          ORDER BY workspace_id ASC",
    )?;
    let retired_workspace_ids: Vec<String> = ws_stmt
        .query_map([&wt_str], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    drop(ws_stmt);

    if !retired_workspace_ids.is_empty() {
        tx.execute(
            "UPDATE workspaces
                SET state = 'retired',
                    revision = revision + 1,
                    updated_at_ms = ?1
              WHERE worktree_id = ?2 AND state != 'retired'",
            params![now.as_i64(), wt_str],
        )?;
    }

    "retired".clone_into(&mut worktree.state);
    worktree.revision = next_rev;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let project_str = req.project_id.to_string();

    let result = RetireWorktreeResult {
        receipt_id,
        worktree,
        retired_workspace_ids: retired_workspace_ids.clone(),
    };
    let payload = json!({
        "worktree_id": wt_str,
        "reason": req.reason,
        "retention_policy": req.retention_policy,
        "retired_workspace_ids": retired_workspace_ids,
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "worktree",
        &wt_str,
        next_rev,
        "WorktreeRetired",
        Some(&project_str),
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "RetireWorktree",
        digest,
        &wt_str,
        Some(seq),
        &result,
    )?;
    Ok(result)
}

// ============================================================================
// Lectures SQLite
// ============================================================================

struct WorkspaceRowLite {
    workspace_id: String,
    project_id: ProjectId,
    worktree_id: Option<String>,
    root_path: String,
    active_snapshot_id: Option<String>,
    state: String,
    revision: Revision,
}

fn read_workspace_diff_conn(
    conn: &Connection,
    query: &GetWorkspaceDiffQuery,
) -> Result<WorkspaceDiffProjection, StoreError> {
    let workspace = if let Some(ws_id) = &query.workspace_id {
        let found = read_workspace_lite_conn(conn, ws_id)?
            .ok_or_else(|| StoreError::NotFound("espace de travail".to_owned()))?;
        if found.project_id != query.project_id {
            return Err(StoreError::NotFound("espace de travail".to_owned()));
        }
        Some(found)
    } else if let Some(wt_id) = query.worktree_id {
        find_workspace_by_worktree_conn(conn, query.project_id, wt_id)?
    } else {
        None
    };

    let resolved_wt_id = match (
        query.worktree_id,
        workspace.as_ref().and_then(|w| w.worktree_id.as_deref()),
    ) {
        (Some(explicit), Some(ws_wt)) => {
            if explicit.to_string() != ws_wt {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: "workspace_id et worktree_id ne correspondent pas".to_owned(),
                });
            }
            Some(explicit)
        }
        (Some(explicit), None) => Some(explicit),
        (None, Some(ws_wt)) => Some(ws_wt.parse::<WorktreeId>()?),
        (None, None) => None,
    };

    let worktree = resolved_wt_id
        .map(|wt_id| read_worktree_conn(conn, query.project_id, wt_id))
        .transpose()?;

    let root_path = workspace
        .as_ref()
        .map(|w| w.root_path.clone())
        .or_else(|| worktree.as_ref().map(|wt| wt.canonical_path.clone()))
        .ok_or_else(|| StoreError::NotFound("espace de travail ou worktree".to_owned()))?;

    let active_snapshot = workspace
        .as_ref()
        .and_then(|w| w.active_snapshot_id.as_deref())
        .map(|id| read_snapshot_diff_ref_conn(conn, query.project_id, id))
        .transpose()?;
    let base_snapshot = query
        .base_snapshot_id
        .as_deref()
        .map(|id| read_snapshot_diff_ref_conn(conn, query.project_id, id))
        .transpose()?;

    let candidate_diff = read_candidate_diff_ref_conn(
        conn,
        query.project_id,
        worktree.as_ref().map(|wt| wt.repo_id.as_str()),
        query.candidate_id,
    )?;

    let snapshot_changed = match (&base_snapshot, &active_snapshot) {
        (Some(base), Some(active)) => base.content_digest != active.content_digest,
        _ => false,
    };
    let candidate_changed = candidate_diff
        .as_ref()
        .is_some_and(|c| c.source_oid != c.new_oid);

    Ok(WorkspaceDiffProjection {
        project_id: query.project_id,
        workspace_id: workspace.as_ref().map(|w| w.workspace_id.clone()),
        workspace_state: workspace.as_ref().map(|w| w.state.clone()),
        workspace_revision: workspace.as_ref().map(|w| w.revision),
        root_path,
        worktree,
        base_snapshot,
        active_snapshot,
        candidate_diff,
        has_diff_reference: snapshot_changed || candidate_changed,
        watermark: EventCursor::new(
            unleash_domain::StreamId::from_u128(0),
            unleash_domain::Sequence::new(0),
        ),
    })
}

fn read_workspace_lite_conn(
    conn: &Connection,
    workspace_id: &str,
) -> Result<Option<WorkspaceRowLite>, StoreError> {
    conn.query_row(
        "SELECT workspace_id, project_id, worktree_id, root_path, active_snapshot_id, state,
                revision
           FROM workspaces
          WHERE workspace_id = ?1",
        [workspace_id],
        |row| {
            let workspace_id: String = row.get(0)?;
            let proj_raw: String = row.get(1)?;
            let worktree_id: Option<String> = row.get(2)?;
            let root_path: String = row.get(3)?;
            let active_snap: Option<String> = row.get(4)?;
            let state: String = row.get(5)?;
            let rev_i64: i64 = row.get(6)?;
            Ok((
                workspace_id,
                proj_raw,
                worktree_id,
                root_path,
                active_snap,
                state,
                rev_i64,
            ))
        },
    )
    .optional()?
    .map(
        |(workspace_id, proj_raw, worktree_id, root_path, active_snap, state, rev_i64)| {
            Ok(WorkspaceRowLite {
                workspace_id,
                project_id: proj_raw.parse()?,
                worktree_id,
                root_path,
                active_snapshot_id: active_snap,
                state,
                revision: i64_to_rev(rev_i64)?,
            })
        },
    )
    .transpose()
}

fn find_workspace_by_worktree_conn(
    conn: &Connection,
    project_id: ProjectId,
    worktree_id: WorktreeId,
) -> Result<Option<WorkspaceRowLite>, StoreError> {
    let ws_id: Option<String> = conn
        .query_row(
            "SELECT workspace_id FROM workspaces
              WHERE project_id = ?1 AND worktree_id = ?2
              ORDER BY updated_at_ms DESC, workspace_id ASC
              LIMIT 1",
            params![project_id.to_string(), worktree_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    ws_id
        .as_deref()
        .map(|id| read_workspace_lite_conn(conn, id))
        .transpose()
        .map(Option::flatten)
}

fn read_snapshot_diff_ref_conn(
    conn: &Connection,
    project_id: ProjectId,
    snapshot_id: &str,
) -> Result<SnapshotDiffRef, StoreError> {
    let row = conn
        .query_row(
            "SELECT snapshot_id, source_ref, content_digest, generation, consistency, state
               FROM source_snapshots
              WHERE snapshot_id = ?1 AND project_id = ?2",
            params![snapshot_id, project_id.to_string()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound("snapshot de source".to_owned()))?;
    Ok(SnapshotDiffRef {
        snapshot_id: row.0,
        source_ref: row.1,
        content_digest: row.2,
        generation: i64_to_u64(row.3, "generation")?,
        consistency: row.4,
        state: row.5,
    })
}

fn read_candidate_diff_ref_conn(
    conn: &Connection,
    project_id: ProjectId,
    repo_id: Option<&str>,
    explicit_candidate_id: Option<IntegrationCandidateId>,
) -> Result<Option<CandidateDiffRef>, StoreError> {
    let candidate = if let Some(cand_id) = explicit_candidate_id {
        Some(read_integration_candidate_conn(conn, project_id, cand_id)?)
    } else if let Some(repo) = repo_id {
        let latest_id: Option<String> = conn
            .query_row(
                "SELECT candidate_id FROM integration_candidates
                  WHERE project_id = ?1 AND repo_id = ?2
                  ORDER BY revision DESC, candidate_id DESC
                  LIMIT 1",
                params![project_id.to_string(), repo],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id_str) = latest_id {
            let parsed = id_str
                .parse::<uuid::Uuid>()
                .map_err(|_| StoreError::StorageCorrupt("candidate_id UUID invalide".to_owned()))?;
            Some(read_integration_candidate_conn(
                conn,
                project_id,
                IntegrationCandidateId::from_uuid(parsed),
            )?)
        } else {
            None
        }
    } else {
        None
    };

    let Some(cand) = candidate else {
        return Ok(None);
    };
    let latest_pub = read_latest_publication_for_candidate_conn(conn, cand.candidate_id)?;
    let expected_old_oid = match cand.target.precondition {
        IntegrationTargetPrecondition::ObservedOid(oid) => Some(oid),
        IntegrationTargetPrecondition::RefAbsent => None,
    };
    Ok(Some(CandidateDiffRef {
        candidate_id: cand.candidate_id,
        candidate_revision: cand.revision,
        target_ref: cand.target.ref_name,
        expected_old_oid,
        source_oid: cand.source_oid,
        new_oid: cand.new_oid,
        publication_id: latest_pub.as_ref().map(|p| p.publication_id.clone()),
        publication_state: latest_pub.as_ref().map(|p| p.state),
        reconciliation_status: latest_pub.as_ref().and_then(|p| p.reconciliation_status),
        observed_old_oid: latest_pub.as_ref().and_then(|p| p.observed_old_oid.clone()),
        observed_new_oid: latest_pub.as_ref().and_then(|p| p.observed_new_oid.clone()),
    }))
}

fn read_worktree_conn(
    conn: &Connection,
    project_id: ProjectId,
    worktree_id: WorktreeId,
) -> Result<WorktreeRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT repo_id, canonical_path, state, revision, created_at_ms
               FROM worktrees
              WHERE project_id = ?1 AND worktree_id = ?2",
            params![project_id.to_string(), worktree_id.to_string()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound("worktree".to_owned()))?;
    Ok(WorktreeRecord {
        worktree_id,
        project_id,
        repo_id: row.0,
        canonical_path: row.1,
        state: row.2,
        revision: i64_to_rev(row.3)?,
        created_at_ms: TimestampMs::new(row.4),
    })
}

fn read_publication_conn(
    conn: &Connection,
    publication_id: &str,
) -> Result<Option<IntegrationPublicationRecord>, StoreError> {
    conn.query_row(
        "SELECT publication_id, candidate_id, candidate_revision, project_id, repo_id, target_ref,
                action_id, lease_id, lease_epoch, scope_id, state, reconciliation_status,
                observed_old_oid_json, observed_new_oid_json, evidence_id, command_receipt_id,
                revision, created_at_ms, updated_at_ms
           FROM integration_publications
          WHERE publication_id = ?1",
        [publication_id],
        map_publication_row,
    )
    .optional()?
    .transpose()
}

fn read_latest_publication_for_candidate_conn(
    conn: &Connection,
    candidate_id: IntegrationCandidateId,
) -> Result<Option<IntegrationPublicationRecord>, StoreError> {
    conn.query_row(
        "SELECT publication_id, candidate_id, candidate_revision, project_id, repo_id, target_ref,
                action_id, lease_id, lease_epoch, scope_id, state, reconciliation_status,
                observed_old_oid_json, observed_new_oid_json, evidence_id, command_receipt_id,
                revision, created_at_ms, updated_at_ms
           FROM integration_publications
          WHERE candidate_id = ?1
          ORDER BY updated_at_ms DESC, publication_id DESC
          LIMIT 1",
        [candidate_id.to_string()],
        map_publication_row,
    )
    .optional()?
    .transpose()
}

fn map_publication_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<IntegrationPublicationRecord, StoreError>> {
    let publication_id: String = row.get(0)?;
    let cand_raw: String = row.get(1)?;
    let cand_rev_i64: i64 = row.get(2)?;
    let proj_raw: String = row.get(3)?;
    let repo_id: String = row.get(4)?;
    let target_ref: String = row.get(5)?;
    let action_raw: String = row.get(6)?;
    let lease_raw: String = row.get(7)?;
    let lease_epoch_i64: i64 = row.get(8)?;
    let scope_id: String = row.get(9)?;
    let state_raw: String = row.get(10)?;
    let recon_raw: Option<String> = row.get(11)?;
    let old_oid_raw: Option<String> = row.get(12)?;
    let new_oid_raw: Option<String> = row.get(13)?;
    let evidence_raw: Option<String> = row.get(14)?;
    let receipt_raw: String = row.get(15)?;
    let rev_i64: i64 = row.get(16)?;
    let created_ms: i64 = row.get(17)?;
    let updated_ms: i64 = row.get(18)?;

    Ok((|| {
        let cand_uuid = cand_raw
            .parse::<uuid::Uuid>()
            .map_err(|_| StoreError::StorageCorrupt("candidate_id UUID invalide".to_owned()))?;
        let reconciliation_status = recon_raw
            .as_deref()
            .map(GitReconciliationStatus::parse)
            .transpose()?;
        let observed_old_oid = old_oid_raw
            .as_deref()
            .map(serde_json::from_str::<GitObjectId>)
            .transpose()?;
        let observed_new_oid = new_oid_raw
            .as_deref()
            .map(serde_json::from_str::<GitObjectId>)
            .transpose()?;
        let evidence_id = evidence_raw
            .as_deref()
            .map(str::parse::<EvidenceId>)
            .transpose()?;
        Ok(IntegrationPublicationRecord {
            publication_id,
            candidate_id: IntegrationCandidateId::from_uuid(cand_uuid),
            candidate_revision: i64_to_rev(cand_rev_i64)?,
            project_id: proj_raw.parse()?,
            repo_id,
            target_ref,
            action_id: action_raw.parse()?,
            lease_id: lease_raw.parse()?,
            lease_epoch: i64_to_u64(lease_epoch_i64, "lease_epoch")?,
            scope_id,
            state: IntegrationPublicationState::parse(&state_raw)?,
            reconciliation_status,
            observed_old_oid,
            observed_new_oid,
            evidence_id,
            command_receipt_id: receipt_raw.parse()?,
            revision: i64_to_rev(rev_i64)?,
            created_at_ms: TimestampMs::new(created_ms),
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

// ============================================================================
// Gardes F010, idempotence, événements et helpers serde
// ============================================================================

fn validate_publish_request(req: &PublishIntegrationRequest) -> Result<(), StoreError> {
    validate_non_empty(&req.publication_id, "publication_id")?;
    validate_non_empty(&req.repo_id, "repo_id")?;
    validate_non_empty(&req.target_ref, "target_ref")?;
    validate_non_empty(&req.scope_id, "scope_id")?;
    for oid in [req.observed_old_oid.as_ref(), req.observed_new_oid.as_ref()]
        .into_iter()
        .flatten()
    {
        if oid.is_null() || GitObjectId::parse(oid.format, &oid.hex).is_err() {
            return Err(invalid_arg("OID Git observé invalide ou nul"));
        }
    }
    Ok(())
}

fn validate_lease_for_publish_tx(
    tx: &Transaction<'_>,
    lease_id: LeaseId,
    expected_epoch: u64,
) -> Result<(), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let row: Option<(String, i64, String)> = tx
        .query_row(
            "SELECT authority_generation, fence, state FROM resource_leases WHERE lease_id = ?1",
            [lease_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((auth_gen, fence_i64, state)) = row else {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' introuvable"),
        });
    };
    if auth_gen != daemon.authority_generation.to_string() {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' issu d'une autre lignée d'autorité"),
        });
    }
    if state != "held" {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' n'est pas détenu (état '{state}')"),
        });
    }
    let current_fence = i64_to_u64(fence_i64, "resource_leases.fence")?;
    if current_fence != expected_epoch {
        return Err(StoreError::StaleFence {
            message: format!(
                "epoch du bail '{lease_id}' obsolète : attendu {expected_epoch}, courant {current_fence}"
            ),
        });
    }
    Ok(())
}

fn read_action_state_tx(tx: &Transaction<'_>, action_id: ActionId) -> Result<String, StoreError> {
    tx.query_row(
        "SELECT state FROM actions WHERE action_id = ?1",
        [action_id.to_string()],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| StoreError::NotFound("action de publication".to_owned()))
}

fn validate_outcome_unknown_invariants(
    action_id: ActionId,
    action_state: &str,
    requested_state: IntegrationPublicationState,
    reconciliation_status: Option<GitReconciliationStatus>,
    evidence_id: Option<EvidenceId>,
) -> Result<(), StoreError> {
    if reconciliation_status == Some(GitReconciliationStatus::OutcomeUnknown)
        && matches!(
            requested_state,
            IntegrationPublicationState::Published | IntegrationPublicationState::Reconciled
        )
    {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id,
            detail: "reconciliation_status=outcome_unknown interdit les états published/reconciled"
                .to_owned(),
        });
    }
    if matches!(
        reconciliation_status,
        Some(
            GitReconciliationStatus::TargetDiverged
                | GitReconciliationStatus::ObservationUnavailable
        )
    ) && requested_state == IntegrationPublicationState::Published
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "reconciliation_status non concluant interdit l'état published".to_owned(),
        });
    }
    if action_state == "outcome_unknown" {
        if requested_state == IntegrationPublicationState::Published {
            return Err(StoreError::ActionOutcomeUnknown {
                action_id,
                detail: "une action en outcome_unknown ne peut jamais être promue en published"
                    .to_owned(),
            });
        }
        if requested_state == IntegrationPublicationState::Reconciled
            && (evidence_id.is_none()
                || !reconciliation_status
                    .is_some_and(GitReconciliationStatus::is_conclusive_for_reconciliation))
        {
            return Err(StoreError::ActionOutcomeUnknown {
                action_id,
                detail: "réconciliation requise avec preuve durable et statut conclusif pour une action outcome_unknown".to_owned(),
            });
        }
    }
    Ok(())
}

fn check_replay_tx<T: DeserializeOwned>(
    tx: &Transaction<'_>,
    cmd: &IntegrationCommandContext,
    command_type: &str,
    digest: unleash_domain::Sha256Digest,
) -> Result<Option<T>, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    ensure_command_write_mode(&daemon)?;
    if cmd.authority_generation != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }
    let existing: Option<(String, String, String, String, Option<String>, String)> = tx
        .query_row(
            "SELECT receipt_id, command_type, command_digest, response_state, response_json,
                    authority_generation
               FROM command_receipts
              WHERE actor_id = ?1 AND command_id = ?2",
            params![cmd.actor_id.as_str(), cmd.command_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((receipt_id, existing_type, existing_digest, response_state, response_json, auth_gen)) =
        existing
    else {
        return Ok(None);
    };
    if auth_gen != daemon.authority_generation.to_string()
        || existing_type != command_type
        || existing_digest != digest.as_prefixed_str()
    {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    if response_state == "tombstone" {
        return Err(StoreError::IdempotencyWindowExpired {
            command_id: cmd.command_id,
            receipt_id: receipt_id.parse()?,
        });
    }
    let raw = response_json
        .ok_or_else(|| StoreError::InvariantViolation("reçu full sans response_json".to_owned()))?;
    let parsed: T = serde_json::from_str(&raw)?;
    Ok(Some(parsed))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture canonique d'un événement lié à sa commande et son reçu dans events"
)]
fn append_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &IntegrationCommandContext,
    receipt_id: ReceiptId,
    aggregate_type: &str,
    aggregate_id: &str,
    aggregate_revision: Revision,
    event_type: &str,
    project_id: Option<&str>,
    payload: &Value,
) -> Result<i64, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let event_id = config.id_generator.new_uuid();
    let payload_json = serde_json::to_string(payload)?;
    let payload_hash = canonical_sha256(payload)?.as_prefixed_str();
    let receipt_str = receipt_id.to_string();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
            correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5, 0,
            ?6, 1, ?7, ?8, ?8, ?9,
            ?9, ?10, 'full', ?11, 'project',
            ?8, ?12, 'command', ?13, ?13, ?14
         )",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            aggregate_type,
            aggregate_id,
            rev_to_i64(aggregate_revision)?,
            event_type,
            project_id,
            cmd.actor_id.as_str(),
            now.as_i64(),
            payload_json,
            payload_hash,
            cmd.command_id.to_string(),
            receipt_str,
            cmd.request_id.to_string(),
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique du reçu de commande avec métadonnées d'idempotence et rétention"
)]
fn record_receipt_tx<T: Serialize>(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &IntegrationCommandContext,
    receipt_id: ReceiptId,
    command_type: &str,
    digest: unleash_domain::Sha256Digest,
    aggregate_id: &str,
    event_seq: Option<i64>,
    response: &T,
) -> Result<(), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let response_json = serde_json::to_string(response)?;
    let retained_until_ms = now.as_i64().saturating_add(
        i64::from(config.default_receipt_retention_days).saturating_mul(86_400_000),
    );
    tx.execute(
        "INSERT INTO command_receipts(
            actor_id, command_id, authority_generation, receipt_id, request_id, command_type,
            command_digest, aggregate_id, state, response_state, response_json,
            response_retained_until_ms, first_event_seq, last_event_seq, committed_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'completed', 'full', ?9, ?10, ?11, ?11, ?12)",
        params![
            cmd.actor_id.as_str(),
            cmd.command_id.to_string(),
            daemon.authority_generation.to_string(),
            receipt_id.to_string(),
            cmd.request_id.to_string(),
            command_type,
            digest.as_prefixed_str(),
            aggregate_id,
            response_json,
            retained_until_ms,
            event_seq,
            now.as_i64(),
        ],
    )?;
    Ok(())
}

fn compute_digest<T: Serialize>(
    command_type: &str,
    request: &T,
) -> Result<unleash_domain::Sha256Digest, StoreError> {
    let value = json!({
        "command_type": command_type,
        "request": serde_json::to_value(request)?,
    });
    Ok(canonical_sha256(&value)?)
}

fn ensure_revision(
    current: Revision,
    expected: Revision,
    command_id: CommandId,
) -> Result<(), StoreError> {
    if current != expected {
        return Err(StoreError::RevisionConflict {
            current_revision: current,
            expected_revision: expected,
            command_id: Some(command_id),
        });
    }
    Ok(())
}

fn validate_non_empty(value: &str, field: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(invalid_arg(format!(
            "le champ '{field}' ne peut pas être vide"
        )));
    }
    Ok(())
}

fn rev_to_i64(rev: Revision) -> Result<i64, StoreError> {
    i64::try_from(rev.as_u64())
        .map_err(|_| StoreError::InvariantViolation("révision hors plage SQLite".to_owned()))
}

fn i64_to_rev(raw: i64) -> Result<Revision, StoreError> {
    u64::try_from(raw)
        .map(Revision::new)
        .map_err(|_| StoreError::StorageCorrupt("révision négative en base".to_owned()))
}

fn u64_to_i64(val: u64, field: &str) -> Result<i64, StoreError> {
    i64::try_from(val)
        .map_err(|_| StoreError::InvariantViolation(format!("{field} hors plage SQLite")))
}

fn i64_to_u64(raw: i64, field: &str) -> Result<u64, StoreError> {
    u64::try_from(raw).map_err(|_| StoreError::StorageCorrupt(format!("{field} négatif en base")))
}

fn invalid_arg(message: impl Into<String>) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.into(),
    }
}

mod serde_candidate_id {
    use serde::{Deserialize, Deserializer, Serializer};
    use uuid::Uuid;

    use crate::IntegrationCandidateId;

    pub(super) fn serialize<S>(
        value: &IntegrationCandidateId,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&value.as_uuid().to_string())
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<IntegrationCandidateId, D::Error>
    where
        D: Deserializer<'de>,
    {
        let uuid = Uuid::deserialize(deserializer)?;
        Ok(IntegrationCandidateId::from_uuid(uuid))
    }
}

mod serde_opt_candidate_id {
    use serde::{Deserialize, Deserializer, Serializer};
    use uuid::Uuid;

    use crate::IntegrationCandidateId;

    #[expect(
        clippy::ref_option,
        reason = "Signature imposée par serde(with) pour sérialiser Option<IntegrationCandidateId>"
    )]
    pub(super) fn serialize<S>(
        value: &Option<IntegrationCandidateId>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(id) => serializer.serialize_some(&id.as_uuid().to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<Option<IntegrationCandidateId>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt = Option::<Uuid>::deserialize(deserializer)?;
        Ok(opt.map(IntegrationCandidateId::from_uuid))
    }
}

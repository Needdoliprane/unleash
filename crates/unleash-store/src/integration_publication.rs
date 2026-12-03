// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle de la publication d'intégration Git et du cycle de vie des
//! worktrees F010 (`integration_publications`, `worktrees`, `workspaces`).
//!
//! Garanti par construction :
//! - l'idempotence via `command_receipts` stocke un [`CommandReceipt`] canonique inspectable par
//!   `inspect_command_receipt` et exclut `request_id` du digest canonique ;
//! - machine d'états stricte : les états terminaux (`published`, `failed`, `reconciled`) sont
//!   immuables ; une issue `outcome_unknown` n'autorise que `outcome_unknown` ou `reconciled`
//!   avec preuve disponible et statut conclusif (jamais `published`, `failed`, `intended` ou
//!   `in_flight`) ; `published` exige `effect_observed` (ou `None`), `action.state = observed_success`
//!   et `observed_new_oid == candidate.new_oid` ;
//! - toute publication vérifie le candidat immuable, sa révision, le bail `resource_leases`
//!   (`authority_generation`, `daemon_epoch`, `expires_at_ms`, `fence`, `resource_fences.last_fence`,
//!   `resource_key`) et la cohérence exacte de la ligne `actions` ;
//! - le retrait d'un worktree (`RetireWorktree`) vérifie la révision optimiste, l'idempotence,
//!   l'état non `needs_reconciliation`, l'absence de tout processus non `exited` (`ACTIVE_PROCESS`)
//!   et l'absence de travail sale (`DIRTY_WORKTREE`), puis retire atomiquement les `workspaces` liés.

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, EvidenceId, LeaseId, ProjectId, ReceiptId,
    RequestId, Revision, Sequence, Sha256Digest, TimestampMs, WorktreeId,
};
use unleash_protocol::{
    CommandReceipt, EventCursor, GitObjectId, ReasonCode, ReceiptState, canonical_sha256,
};
use uuid::Uuid;

use crate::commands::{ensure_command_write_mode, read_daemon_state_conn, read_daemon_state_tx};
use crate::integration_candidates::{
    IntegrationCandidateId, IntegrationCandidateRecord, IntegrationTargetPrecondition,
    read_integration_candidate_conn,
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
    /// Identifiant de requête IPC de transport (exclu du digest d'idempotence).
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
    /// Publication confirmée avec succès (état terminal immuable).
    Published,
    /// Publication en échec avéré (état terminal immuable).
    Failed,
    /// Issue de publication inconnue (seule issue permise ensuite : `outcome_unknown` ou `reconciled`).
    OutcomeUnknown,
    /// Issue précédemment incertaine réconciliée par observation probante (état terminal immuable).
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

    const fn is_terminal(self) -> bool {
        matches!(self, Self::Published | Self::Failed | Self::Reconciled)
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
    /// L'effet exact a été observé sur la cible (seul statut compatible avec `published`).
    EffectObserved,
    /// L'état cible souhaité est déjà présent (admissible en réconciliation, jamais pour `published`).
    DesiredStatePresent,
    /// Le commit candidat est déjà inclus dans la cible (admissible en réconciliation, jamais pour `published`).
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
    /// Nouvel OID observé éventuel (obligatoire et égal à `candidate.new_oid` pour `published`).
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
    /// État du worktree (`active`, `needs_reconciliation`, `retired`, etc.).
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

/// Intention durable enregistrée avant le retrait Git/disque d'un worktree (`GIT-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRetireWorktreeIntent {
    /// Identifiant de l'action durable ouverte pour le retrait physique.
    pub action_id: ActionId,
    /// Worktree verrouillé en transition `retiring` (ou déjà rejoué).
    pub worktree: WorktreeRecord,
    /// Reçu déjà engagé s'il s'agit d'un rejeu idempotent.
    pub replayed: Option<RetireWorktreeResult>,
}

/// Issue physique observée après exécution de `git worktree remove` (`GIT-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetireWorktreePhysicalOutcome {
    /// Disparition vérifiée à la fois dans `git worktree list` et sur disque (`!exists`).
    VerifiedRemoved {
        /// Détail JSON factuel de l'observation pré/post-retrait.
        observation_json: Value,
    },
    /// Échec ou incertitude après tentative de retrait : le worktree passe en `needs_reconciliation`.
    FailedOrUncertain {
        /// Statut de réconciliation (`target_diverged`, `observation_unavailable` ou `outcome_unknown`).
        reconciliation_status: &'static str,
        /// Détail non sensible de l'anomalie observée.
        detail: String,
        /// Détail JSON factuel de l'observation.
        observation_json: Value,
    },
}

/// Requête de finalisation du retrait physique d'un worktree (`RetireWorktree`, `GIT-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizeRetireWorktreeRequest {
    /// Paramètres d'origine de la commande (identiques à la phase d'intention).
    pub request: RetireWorktreeRequest,
    /// Identifiant de l'action créée en phase 1.
    pub action_id: ActionId,
    /// Identifiant éventuel de la preuve CAS enregistrée pour cette observation.
    pub evidence_id: Option<EvidenceId>,
    /// Issue physique vérifiée dans Git et sur disque.
    pub outcome: RetireWorktreePhysicalOutcome,
}

/// Résultat durable engagé lors de la phase 3 d'un retrait physique de worktree (`GIT-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalizeRetireWorktreeOutcome {
    /// Retrait physique vérifié : worktree et workspaces retirés avec reçu terminal.
    Retired(RetireWorktreeResult),
    /// Retrait échoué ou incertain : transition durable en `needs_reconciliation` sans `WorktreeRetired`.
    NeedsReconciliation {
        /// État mis à jour du worktree (`needs_reconciliation`).
        worktree: WorktreeRecord,
        /// Statut de réconciliation durable (`target_diverged`, `observation_unavailable`, etc.).
        reconciliation_status: &'static str,
        /// Détail non sensible destiné à l'appelant.
        detail: String,
    },
}

/// Projection détaillée d'un worktree (`GetWorktree`, F010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeProjection {
    /// Enregistrement du worktree.
    pub worktree: WorktreeRecord,
    /// Identifiants des espaces de travail (`workspaces`) rattachés à ce worktree.
    pub linked_workspace_ids: Vec<String>,
    /// Nombre de processus non `exited` encore rattachés à ce worktree.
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

struct ReplayedReceipt {
    receipt: CommandReceipt,
    aggregate_id: String,
}

impl UnleashStore {
    /// Enregistre ou met à jour une publication d'intégration dans `integration_publications`
    /// (`PublishIntegration`, F010).
    ///
    /// Ne promeut jamais une issue `outcome_unknown` en succès (`published`), verrouille les états
    /// terminaux et vérifie l'intégralité du bail (`daemon_epoch`, `expires_at_ms`, `last_fence`,
    /// `resource_key`) et de l'action broker.
    ///
    /// # Errors
    /// Refuse un candidat absent ou de révision divergente, une cible/dépôt incompatible, un bail
    /// absent/inactif/expiré ou d'epoch obsolète (`StaleFence`), une action incompatible, une
    /// mutation d'état terminal (`TerminalImmutable`), une violation des gardes `outcome_unknown`
    /// (`ActionOutcomeUnknown`), une preuve absente ou un conflit d'idempotence/révision.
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
                let publication =
                    read_publication_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("publication absente au rejeu".to_owned())
                    })?;
                return Ok(IntegrationPublicationResult {
                    receipt_id: replayed.receipt.receipt_id,
                    publication,
                });
            }
            tx_publish_integration(tx, &config, now, &request, digest)
        })
    }

    /// Retire un worktree (`RetireWorktree`, F010) et marque atomiquement ses `workspaces`
    /// rattachés comme `retired`.
    ///
    /// # Errors
    /// Refuse un worktree absent, déjà retiré, en `needs_reconciliation` (`GitOutcomeUnknown`),
    /// une révision obsolète, tout processus non `exited` (`ResourceBusy/ACTIVE_PROCESS`), un
    /// worktree sale (`ResourceBusy/DIRTY_WORKTREE`) ou un conflit d'idempotence.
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
                return replay_retire_worktree_tx(tx, request.project_id, &replayed);
            }
            tx_retire_worktree(tx, &config, now, &request, digest)
        })
    }

    /// Vérifie en lecture seule que le worktree et ses processus permettent un retrait physique.
    ///
    /// # Errors
    /// Refuse révision obsolète, état terminal/`needs_reconciliation`/`retiring`, travail `dirty`
    /// ou processus actif non `exited`.
    pub fn check_retire_worktree_preconditions(
        &self,
        request: &RetireWorktreeRequest,
    ) -> Result<WorktreeRecord, StoreError> {
        validate_non_empty(&request.reason, "reason")?;
        validate_non_empty(&request.retention_policy, "retention_policy")?;
        let req_owned = request.clone();
        self.read_snapshot(move |conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            if req_owned.command.authority_generation != daemon.authority_generation {
                return Err(StoreError::StaleAuthorityGeneration {
                    expected: daemon.authority_generation,
                    actual: req_owned.command.authority_generation,
                    command_id: Some(req_owned.command.command_id),
                });
            }
            ensure_retire_guards_conn(conn, &req_owned)
        })
    }

    /// Phase 1 durable de `RetireWorktree` (`GIT-03`) : journalise l'intention (`actions` +
    /// transition `worktrees.state = 'retiring'`) avant toute mutation Git/disque.
    ///
    /// # Errors
    /// Refuse révision obsolète, `dirty`, processus actif, état incompatible ou conflit d'idempotence.
    pub fn prepare_retire_worktree_intent(
        &self,
        request: RetireWorktreeRequest,
        principal_id: String,
    ) -> Result<PreparedRetireWorktreeIntent, StoreError> {
        validate_non_empty(&request.reason, "reason")?;
        validate_non_empty(&request.retention_policy, "retention_policy")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("RetireWorktree", &request)?;
            if let Some(replayed) = check_replay_tx(tx, &request.command, "RetireWorktree", digest)?
            {
                let res = replay_retire_worktree_tx(tx, request.project_id, &replayed)?;
                let action_id = ActionId::from_uuid(config.id_generator.new_uuid());
                return Ok(PreparedRetireWorktreeIntent {
                    action_id,
                    worktree: res.worktree.clone(),
                    replayed: Some(res),
                });
            }
            tx_prepare_retire_worktree_intent(tx, &config, now, &request, &principal_id)
        })
    }

    /// Marque explicitement un worktree en `needs_reconciliation` lorsque son observation pré-retrait
    /// révèle une absence sur disque, un `.git` manquant ou un inventaire incomplet (`GIT-03`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la transaction ou l'enregistrement d'audit échoue.
    pub fn mark_worktree_needs_reconciliation(
        &self,
        project_id: ProjectId,
        worktree_id: WorktreeId,
        expected_revision: Revision,
        command: &IntegrationCommandContext,
        reason: &str,
    ) -> Result<(), StoreError> {
        let config = self.config().clone();
        let cmd_owned = command.clone();
        let reason_owned = reason.to_owned();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            ensure_command_write_mode(&daemon)?;
            let wt = read_worktree_conn(tx, project_id, worktree_id)?;
            ensure_revision(wt.revision, expected_revision, cmd_owned.command_id)?;
            if wt.state == "retired" {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::TerminalImmutable),
                    message: format!("worktree '{worktree_id}' déjà retiré"),
                });
            }
            if wt.state != "needs_reconciliation" {
                let next_rev = wt.revision.next();
                let wt_str = worktree_id.to_string();
                tx.execute(
                    "UPDATE worktrees SET state = 'needs_reconciliation', revision = ?1
                      WHERE worktree_id = ?2",
                    params![rev_to_i64(next_rev)?, wt_str],
                )?;
                let proj_str = project_id.to_string();
                let _ = append_action_lifecycle_event_tx(
                    tx,
                    &config,
                    now,
                    &cmd_owned,
                    &wt_str,
                    "worktree",
                    &wt_str,
                    next_rev,
                    "WorktreeReconciliationRequired",
                    Some(&proj_str),
                    &json!({
                        "worktree_id": wt_str,
                        "state": "needs_reconciliation",
                        "reason": reason_owned,
                    }),
                )?;
            }
            Ok(())
        })
    }

    /// Phase 3 durable de `RetireWorktree` (`GIT-03`) : finalise `retired` uniquement si la
    /// disparition du worktree dans Git et sur disque a été vérifiée ; sinon engage
    /// `needs_reconciliation` en base sans marquer les workspaces ni émettre `WorktreeRetired`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] sur erreur de stockage, de révision ou d'idempotence.
    pub fn finalize_retire_worktree_outcome(
        &self,
        finalize: FinalizeRetireWorktreeRequest,
    ) -> Result<FinalizeRetireWorktreeOutcome, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let req = &finalize.request;
            let digest = compute_digest("RetireWorktree", req)?;
            if let Some(replayed) = check_replay_tx(tx, &req.command, "RetireWorktree", digest)? {
                return replay_retire_worktree_tx(tx, req.project_id, &replayed)
                    .map(FinalizeRetireWorktreeOutcome::Retired);
            }
            tx_finalize_retire_worktree_outcome(tx, &config, now, &finalize, digest)
        })
    }

    /// Lit l'état durable d'un worktree, ses espaces de travail et ses processus non `exited`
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
                    AND state != 'exited'",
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
    reason = "Transaction atomique PublishIntegration (vérifications candidat/bail/action/machine d'états/outcome_unknown, upsert, événement et reçu)"
)]
fn tx_publish_integration(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &PublishIntegrationRequest,
    digest: Sha256Digest,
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

    validate_lease_for_publish_tx(tx, now, &candidate, req.lease_id, req.lease_epoch)?;
    let action_state = validate_action_for_publish_tx(
        tx,
        req.action_id,
        req.project_id,
        req.lease_id,
        req.lease_epoch,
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

    let current = read_publication_conn(tx, &req.publication_id)?;
    validate_publication_state_machine(current.as_ref(), &candidate, &action_state, req)?;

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

    let (next_rev, created_at_ms) = if let Some(existing) = current {
        let rev = existing.revision.next();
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
        (rev, existing.created_at_ms)
    } else {
        ensure_candidate_has_no_blocking_publication_tx(tx, req.candidate_id, req.action_id)?;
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
        next_rev,
        Some(seq),
        Some(format!("integration-publication:{}", req.publication_id)),
    )?;
    Ok(IntegrationPublicationResult {
        receipt_id,
        publication,
    })
}

fn ensure_retire_guards_conn(
    conn: &Connection,
    req: &RetireWorktreeRequest,
) -> Result<WorktreeRecord, StoreError> {
    let worktree = read_worktree_conn(conn, req.project_id, req.worktree_id)?;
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
    if matches!(worktree.state.as_str(), "needs_reconciliation" | "retiring") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::GitOutcomeUnknown),
            message: format!(
                "worktree '{}' en état '{}' ; réconciliation obligatoire avant retrait",
                req.worktree_id, worktree.state
            ),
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
    let active_processes: i64 = conn.query_row(
        "SELECT COUNT(*) FROM processes
          WHERE worktree_id = ?1
            AND state != 'exited'",
        [&wt_str],
        |row| row.get(0),
    )?;
    if active_processes > 0 {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ActiveProcess),
            message: format!(
                "worktree '{}' encore lié à {active_processes} processus non terminé(s)",
                req.worktree_id
            ),
        });
    }
    Ok(worktree)
}

fn commit_worktree_retired_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RetireWorktreeRequest,
    digest: Sha256Digest,
    mut worktree: WorktreeRecord,
    git_observation: Option<&Value>,
) -> Result<RetireWorktreeResult, StoreError> {
    let wt_str = req.worktree_id.to_string();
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

    let mut payload = json!({
        "worktree_id": wt_str,
        "reason": req.reason,
        "retention_policy": req.retention_policy,
        "retired_workspace_ids": retired_workspace_ids,
    });
    if let (Some(obs), Some(obj)) = (git_observation, payload.as_object_mut()) {
        obj.insert("git_observation".to_owned(), obs.clone());
    }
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
        next_rev,
        Some(seq),
        Some(format!("worktree:{wt_str}")),
    )?;
    Ok(RetireWorktreeResult {
        receipt_id,
        worktree,
        retired_workspace_ids,
    })
}

fn tx_retire_worktree(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RetireWorktreeRequest,
    digest: Sha256Digest,
) -> Result<RetireWorktreeResult, StoreError> {
    let worktree = ensure_retire_guards_conn(tx, req)?;
    commit_worktree_retired_tx(tx, config, now, req, digest, worktree, None)
}

fn tx_prepare_retire_worktree_intent(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RetireWorktreeRequest,
    principal_id: &str,
) -> Result<PreparedRetireWorktreeIntent, StoreError> {
    let mut worktree = ensure_retire_guards_conn(tx, req)?;
    let daemon = read_daemon_state_tx(tx)?;
    let action_id = ActionId::from_uuid(config.id_generator.new_uuid());
    let wt_str = req.worktree_id.to_string();
    let payload_hash = canonical_sha256(&json!({
        "worktree_id": wt_str,
        "canonical_path": worktree.canonical_path,
        "retention_policy": req.retention_policy,
        "reason": req.reason,
    }))?
    .as_prefixed_str();
    let scope_id = format!("repo:{}", worktree.repo_id);
    tx.execute(
        "INSERT INTO actions(
            action_id, origin_kind, control_principal_id, run_id, step_id,
            invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
            authorization_ref, policy_revision, resource_lease_id, authority_generation,
            daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
            revision, created_at_ms, project_id, scope_key, subject_kind, subject_id,
            updated_at_ms
         ) VALUES(
            ?1, 'control_plane', ?2, NULL, NULL,
            NULL, NULL, NULL, 'RetireWorktree', ?3,
            NULL, 0, NULL, ?4,
            ?5, 0, 'dispatching', 'observe_then_decide', NULL,
            1, ?6, ?7, ?8, 'worktree', ?9,
            ?6
         )",
        params![
            action_id.to_string(),
            principal_id,
            payload_hash,
            daemon.authority_generation.to_string(),
            i64::try_from(daemon.daemon_epoch.as_u64()).unwrap_or(0),
            now.as_i64(),
            req.project_id.to_string(),
            scope_id,
            wt_str,
        ],
    )?;
    tx.execute(
        "UPDATE worktrees SET state = 'retiring' WHERE worktree_id = ?1",
        [&wt_str],
    )?;
    "retiring".clone_into(&mut worktree.state);
    let proj_str = req.project_id.to_string();
    let act_str = action_id.to_string();
    let _ = append_action_lifecycle_event_tx(
        tx,
        config,
        now,
        &req.command,
        &act_str,
        "worktree",
        &wt_str,
        worktree.revision,
        "WorktreeRetireIntended",
        Some(&proj_str),
        &json!({
            "worktree_id": wt_str,
            "action_id": act_str,
            "retention_policy": req.retention_policy,
            "reason": req.reason,
        }),
    )?;
    Ok(PreparedRetireWorktreeIntent {
        action_id,
        worktree,
        replayed: None,
    })
}

fn tx_finalize_retire_worktree_outcome(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    finalize: &FinalizeRetireWorktreeRequest,
    digest: Sha256Digest,
) -> Result<FinalizeRetireWorktreeOutcome, StoreError> {
    let req = &finalize.request;
    let mut worktree = read_worktree_conn(tx, req.project_id, req.worktree_id)?;
    ensure_revision(
        worktree.revision,
        req.expected_revision,
        req.command.command_id,
    )?;
    if worktree.state != "retiring" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::GitOutcomeUnknown),
            message: format!(
                "worktree '{}' inattendu en phase 3 ({})",
                req.worktree_id, worktree.state
            ),
        });
    }
    let act_str = finalize.action_id.to_string();
    let ev_ref = finalize.evidence_id.map(|id| id.to_string());
    match &finalize.outcome {
        RetireWorktreePhysicalOutcome::VerifiedRemoved { observation_json } => {
            tx.execute(
                "UPDATE actions
                    SET state = 'observed_success',
                        reconciliation_status = 'effect_observed',
                        disposition_evidence_ref = COALESCE(?1, disposition_evidence_ref),
                        revision = revision + 1,
                        updated_at_ms = ?2
                  WHERE action_id = ?3",
                params![ev_ref, now.as_i64(), act_str],
            )?;
            commit_worktree_retired_tx(
                tx,
                config,
                now,
                req,
                digest,
                worktree,
                Some(observation_json),
            )
            .map(FinalizeRetireWorktreeOutcome::Retired)
        }
        RetireWorktreePhysicalOutcome::FailedOrUncertain {
            reconciliation_status,
            detail,
            observation_json,
        } => {
            tx.execute(
                "UPDATE actions
                    SET state = 'outcome_unknown',
                        reconciliation_status = ?1,
                        disposition_evidence_ref = COALESCE(?2, disposition_evidence_ref),
                        revision = revision + 1,
                        updated_at_ms = ?3
                  WHERE action_id = ?4",
                params![*reconciliation_status, ev_ref, now.as_i64(), act_str],
            )?;
            let wt_str = req.worktree_id.to_string();
            let next_rev = worktree.revision.next();
            tx.execute(
                "UPDATE worktrees SET state = 'needs_reconciliation', revision = ?1 WHERE worktree_id = ?2",
                params![rev_to_i64(next_rev)?, wt_str],
            )?;
            "needs_reconciliation".clone_into(&mut worktree.state);
            worktree.revision = next_rev;
            let proj_str = req.project_id.to_string();
            let _ = append_action_lifecycle_event_tx(
                tx,
                config,
                now,
                &req.command,
                &act_str,
                "worktree",
                &wt_str,
                next_rev,
                "WorktreeReconciliationRequired",
                Some(&proj_str),
                &json!({
                    "worktree_id": wt_str,
                    "action_id": act_str,
                    "state": "needs_reconciliation",
                    "reconciliation_status": *reconciliation_status,
                    "detail": detail,
                    "git_observation": observation_json,
                }),
            )?;
            Ok(FinalizeRetireWorktreeOutcome::NeedsReconciliation {
                worktree,
                reconciliation_status,
                detail: detail.clone(),
            })
        }
    }
}

fn replay_retire_worktree_tx(
    tx: &Transaction<'_>,
    project_id: ProjectId,
    replayed: &ReplayedReceipt,
) -> Result<RetireWorktreeResult, StoreError> {
    let worktree_id: WorktreeId = replayed.aggregate_id.parse()?;
    let worktree = read_worktree_conn(tx, project_id, worktree_id)?;
    let event_payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM events
              WHERE causation_receipt_id = ?1
                AND event_type = 'WorktreeRetired'
              LIMIT 1",
            [replayed.receipt.receipt_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let retired_workspace_ids = event_payload
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()?
        .and_then(|v| {
            v.get("retired_workspace_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
        })
        .unwrap_or_default();
    Ok(RetireWorktreeResult {
        receipt_id: replayed.receipt.receipt_id,
        worktree,
        retired_workspace_ids,
    })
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
        watermark: EventCursor::new(unleash_domain::StreamId::from_u128(0), Sequence::new(0)),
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
                .parse::<Uuid>()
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
            .parse::<Uuid>()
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
// Gardes F010, machine d'états, idempotence, événements et helpers serde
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
    now: TimestampMs,
    candidate: &IntegrationCandidateRecord,
    lease_id: LeaseId,
    expected_epoch: u64,
) -> Result<(), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let row: Option<(String, String, String, i64, i64, i64, String)> = tx
        .query_row(
            "SELECT authority_generation, resource_kind, resource_key, daemon_epoch, fence,
                    expires_at_ms, state
               FROM resource_leases
              WHERE lease_id = ?1",
            [lease_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((
        auth_gen,
        resource_kind,
        resource_key,
        daemon_epoch_i64,
        fence_i64,
        expires_ms,
        state,
    )) = row
    else {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' introuvable"),
        });
    };
    if auth_gen != daemon.authority_generation.to_string() {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' issu d'une autre lignée d'autorité"),
        });
    }
    let lease_daemon_epoch = i64_to_u64(daemon_epoch_i64, "resource_leases.daemon_epoch")?;
    if lease_daemon_epoch != daemon.daemon_epoch.as_u64() {
        return Err(StoreError::StaleFence {
            message: format!(
                "bail '{lease_id}' d'une époque daemon obsolète ({lease_daemon_epoch} != {})",
                daemon.daemon_epoch.as_u64()
            ),
        });
    }
    if state != "held" {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' n'est pas détenu (état '{state}')"),
        });
    }
    if expires_ms <= now.as_i64() {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' expiré"),
        });
    }
    let expected_resource_key = format!("{}:{}", candidate.repo_id, candidate.target.ref_name);
    if resource_key != expected_resource_key {
        return Err(StoreError::StaleFence {
            message: format!(
                "bail '{lease_id}' couvre '{resource_key}' au lieu de '{expected_resource_key}'"
            ),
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
    let last_fence_i64: i64 = tx.query_row(
        "SELECT last_fence FROM resource_fences
          WHERE authority_generation = ?1 AND resource_kind = ?2 AND resource_key = ?3",
        params![auth_gen, resource_kind, resource_key],
        |r| r.get(0),
    )?;
    let last_fence = i64_to_u64(last_fence_i64, "resource_fences.last_fence")?;
    if current_fence < last_fence {
        return Err(StoreError::StaleFence {
            message: format!(
                "fence du bail '{lease_id}' ({current_fence}) inférieur à last_fence ({last_fence})"
            ),
        });
    }
    Ok(())
}

fn validate_action_for_publish_tx(
    tx: &Transaction<'_>,
    action_id: ActionId,
    project_id: ProjectId,
    lease_id: LeaseId,
    lease_epoch: u64,
) -> Result<String, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let row: Option<(String, String, Option<String>, i64, Option<String>)> = tx
        .query_row(
            "SELECT state, authority_generation, resource_lease_id, fence, project_id
               FROM actions
              WHERE action_id = ?1",
            [action_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((state, act_auth, act_lease, act_fence_i64, act_project)) = row else {
        return Err(StoreError::NotFound("action de publication".to_owned()));
    };
    if act_auth != daemon.authority_generation.to_string() {
        return Err(StoreError::StaleFence {
            message: format!("action '{action_id}' hors lignée d'autorité active"),
        });
    }
    if act_lease.as_deref() != Some(lease_id.to_string().as_str()) {
        return Err(StoreError::StaleFence {
            message: format!("action '{action_id}' non liée au bail '{lease_id}'"),
        });
    }
    let act_fence = i64_to_u64(act_fence_i64, "actions.fence")?;
    if act_fence != lease_epoch {
        return Err(StoreError::StaleFence {
            message: format!(
                "fence d'action '{action_id}' ({act_fence}) différent de lease_epoch ({lease_epoch})"
            ),
        });
    }
    if act_project.as_deref() != Some(project_id.to_string().as_str()) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("action '{action_id}' n'appartient pas au projet '{project_id}'"),
        });
    }
    Ok(state)
}

fn ensure_candidate_has_no_blocking_publication_tx(
    tx: &Transaction<'_>,
    candidate_id: IntegrationCandidateId,
    action_id: ActionId,
) -> Result<(), StoreError> {
    let blocking_state: Option<String> = tx
        .query_row(
            "SELECT state FROM integration_publications
              WHERE candidate_id = ?1 AND state IN ('outcome_unknown', 'published')
              LIMIT 1",
            [candidate_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    match blocking_state.as_deref() {
        Some("outcome_unknown") => Err(StoreError::ActionOutcomeUnknown {
            action_id,
            detail: format!(
                "le candidat '{candidate_id}' possède déjà une publication outcome_unknown à réconcilier"
            ),
        }),
        Some("published") => Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("le candidat '{candidate_id}' a déjà été publié"),
        }),
        _ => Ok(()),
    }
}

fn validate_publication_state_machine(
    current: Option<&IntegrationPublicationRecord>,
    candidate: &IntegrationCandidateRecord,
    action_state: &str,
    req: &PublishIntegrationRequest,
) -> Result<(), StoreError> {
    if let Some(existing) = current {
        ensure_revision(
            existing.revision,
            req.expected_revision,
            req.command.command_id,
        )?;
        if existing.state.is_terminal() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!(
                    "publication '{}' déjà terminale ({})",
                    req.publication_id,
                    existing.state.as_str()
                ),
            });
        }
        if existing.candidate_id != req.candidate_id
            || existing.project_id != req.project_id
            || existing.action_id != req.action_id
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "candidat, projet et action d'une publication sont immuables".to_owned(),
            });
        }
    } else {
        ensure_revision(
            Revision::INITIAL,
            req.expected_revision,
            req.command.command_id,
        )?;
    }

    let in_outcome_unknown = current
        .is_some_and(|c| c.state == IntegrationPublicationState::OutcomeUnknown)
        || action_state == "outcome_unknown"
        || req.reconciliation_status == Some(GitReconciliationStatus::OutcomeUnknown);

    if in_outcome_unknown {
        let valid_stay_unknown = req.state == IntegrationPublicationState::OutcomeUnknown
            && matches!(
                req.reconciliation_status,
                None | Some(GitReconciliationStatus::OutcomeUnknown)
            );
        let valid_reconcile = req.state == IntegrationPublicationState::Reconciled
            && req.evidence_id.is_some()
            && req
                .reconciliation_status
                .is_some_and(GitReconciliationStatus::is_conclusive_for_reconciliation);
        if !valid_stay_unknown && !valid_reconcile {
            return Err(StoreError::ActionOutcomeUnknown {
                action_id: req.action_id,
                detail: "une issue outcome_unknown n'autorise que outcome_unknown ou reconciled avec preuve durable et statut conclusif".to_owned(),
            });
        }
    }

    if req.state == IntegrationPublicationState::Published {
        if !matches!(
            req.reconciliation_status,
            None | Some(GitReconciliationStatus::EffectObserved)
        ) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "l'état published n'est admis qu'avec reconciliation_status=effect_observed (ou absent)".to_owned(),
            });
        }
        if action_state != "observed_success" {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: format!(
                    "l'état published exige une action en observed_success (actuel : '{action_state}')"
                ),
            });
        }
        if req.observed_new_oid.as_ref() != Some(&candidate.new_oid) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "l'état published exige observed_new_oid égal à candidate.new_oid"
                    .to_owned(),
            });
        }
    }

    Ok(())
}

fn check_replay_tx(
    tx: &Transaction<'_>,
    cmd: &IntegrationCommandContext,
    command_type: &str,
    digest: Sha256Digest,
) -> Result<Option<ReplayedReceipt>, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    ensure_command_write_mode(&daemon)?;
    if cmd.authority_generation != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }
    let existing: Option<(
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
    )> = tx
        .query_row(
            "SELECT receipt_id, command_type, command_digest, response_state, response_json,
                    authority_generation, aggregate_id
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
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((
        receipt_id,
        existing_type,
        existing_digest,
        response_state,
        response_json,
        auth_gen,
        aggregate_id,
    )) = existing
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
    let receipt: CommandReceipt = serde_json::from_str(&raw)?;
    Ok(Some(ReplayedReceipt {
        receipt,
        aggregate_id,
    }))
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
    reason = "Écriture canonique d'un événement de cycle de vie sans reçu terminal de commande"
)]
fn append_action_lifecycle_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &IntegrationCommandContext,
    causation_action_id: &str,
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
    let rev_i64 = rev_to_i64(aggregate_revision)?;
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
            correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5,
            (SELECT COALESCE(MAX(event_ordinal) + 1, 0) FROM events
              WHERE aggregate_type = ?3 AND aggregate_id = ?4 AND aggregate_revision = ?5),
            ?6, 1, ?7, ?8, ?8, ?9,
            ?9, ?10, 'full', ?11, 'project',
            NULL, NULL, 'action', ?12, NULL, ?13
         )",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            aggregate_type,
            aggregate_id,
            rev_i64,
            event_type,
            project_id,
            cmd.actor_id.as_str(),
            now.as_i64(),
            payload_json,
            payload_hash,
            causation_action_id,
            cmd.request_id.to_string(),
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique du reçu CommandReceipt canonique compatible inspect_command_receipt"
)]
fn record_receipt_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &IntegrationCommandContext,
    receipt_id: ReceiptId,
    command_type: &str,
    digest: Sha256Digest,
    aggregate_id: &str,
    new_revision: Revision,
    event_seq: Option<i64>,
    result_ref: Option<String>,
) -> Result<(), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let cursor_seq = if let Some(seq) = event_seq {
        i64_to_u64(seq, "events.sequence")?
    } else {
        let max_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [daemon.stream_id.to_string()],
            |row| row.get(0),
        )?;
        i64_to_u64(max_seq, "events.sequence")?
    };
    let receipt = CommandReceipt {
        receipt_id,
        command_id: cmd.command_id,
        accepted_at: DateTime::<Utc>::from_timestamp_millis(now.as_i64())
            .unwrap_or(DateTime::UNIX_EPOCH),
        aggregate_id: aggregate_uuid(aggregate_id),
        new_revision,
        operation_id: None,
        state: ReceiptState::Completed,
        event_cursor: EventCursor::new(daemon.stream_id, Sequence::new(cursor_seq)),
        result_ref,
    };
    let response_json = serde_json::to_string(&receipt)?;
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

fn aggregate_uuid(aggregate_id: &str) -> Uuid {
    if let Ok(parsed) = Uuid::parse_str(aggregate_id) {
        return parsed;
    }
    let raw = Sha256Digest::from_bytes(aggregate_id.as_bytes());
    let mut out = [0_u8; 16];
    for (dst, src) in out.iter_mut().zip(raw.as_raw_bytes().iter()) {
        *dst = *src;
    }
    Uuid::from_bytes(out)
}

fn compute_digest<T: Serialize>(
    command_type: &str,
    request: &T,
) -> Result<Sha256Digest, StoreError> {
    let mut req_val = serde_json::to_value(request)?;
    if let Some(cmd_obj) = req_val.get_mut("command").and_then(Value::as_object_mut) {
        cmd_obj.remove("request_id");
    }
    let value = json!({
        "command_type": command_type,
        "request": req_val,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge_index::WorkspaceState;
    use unleash_testkit::local_test_dir;

    fn seed_worktree_store(name: &str) -> (tempfile::TempDir, UnleashStore, ProjectId, WorktreeId) {
        let dir = local_test_dir(name).unwrap();
        let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        let auth = store.daemon_state().unwrap().authority_generation;
        let pid = ProjectId::from_u128(0x6173_0001);
        let wt_id = WorktreeId::from_u128(0x6173_0002);
        let actor_str = "user:git03-test";
        store
            .register_principal(actor_str, "user", actor_str)
            .unwrap();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let ts = now.as_i64();
                tx.execute(
                    "INSERT INTO projects(project_id, name, state, repositories_json, created_at_ms, revision)
                     VALUES(?1, 'GIT-03 Test', 'active', '[]', ?2, 1)",
                    params![pid.to_string(), ts],
                )?;
                tx.execute(
                    "INSERT INTO worktrees(worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms)
                     VALUES(?1, ?2, 'repo-1', '/tmp/git03-wt', 'active', 1, ?3)",
                    params![wt_id.to_string(), pid.to_string(), ts],
                )?;
                tx.execute(
                    "INSERT INTO workspaces(workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms)
                     VALUES('ws-git03', ?1, 'git_worktree', ?2, '/tmp/git03-wt', NULL, 'active', 1, ?3, ?3)",
                    params![pid.to_string(), wt_id.to_string(), ts],
                )?;
                let _ = auth;
                Ok(())
            })
            .unwrap();
        (dir, store, pid, wt_id)
    }

    #[test]
    fn t_git03_two_phase_retire_transitions_and_blocks_uncertain_outcome() {
        let (_dir, store, pid, wt_id) = seed_worktree_store("git03-store");
        let auth = store.daemon_state().unwrap().authority_generation;
        let actor = ActorId::new("user:git03-test").unwrap();
        let req = RetireWorktreeRequest {
            command: IntegrationCommandContext {
                actor_id: actor.clone(),
                command_id: CommandId::from_u128(0x6173_1001),
                request_id: RequestId::from_u128(0x6173_1002),
                authority_generation: auth,
            },
            project_id: pid,
            worktree_id: wt_id,
            expected_revision: Revision::new(1),
            reason: "cleanup verified".to_owned(),
            retention_policy: "keep_branch".to_owned(),
            is_dirty: false,
        };

        let intent = store
            .prepare_retire_worktree_intent(req.clone(), "user:git03-test".to_owned())
            .unwrap();
        assert!(intent.replayed.is_none());
        assert_eq!(intent.worktree.state, "retiring");

        let blocked = store
            .finalize_retire_worktree_outcome(FinalizeRetireWorktreeRequest {
                request: req.clone(),
                action_id: intent.action_id,
                evidence_id: None,
                outcome: RetireWorktreePhysicalOutcome::FailedOrUncertain {
                    reconciliation_status: "observation_unavailable",
                    detail: "git worktree remove exited non-zero".to_owned(),
                    observation_json: json!({"removed_from_disk": false}),
                },
            })
            .unwrap();
        assert!(matches!(
            blocked,
            FinalizeRetireWorktreeOutcome::NeedsReconciliation {
                reconciliation_status: "observation_unavailable",
                ..
            }
        ));

        let proj = store.get_worktree(pid, wt_id).unwrap();
        assert_eq!(proj.worktree.state, "needs_reconciliation");
        assert_eq!(proj.worktree.revision, Revision::new(2));
        let ws = store.get_workspace("ws-git03").unwrap();
        assert_eq!(ws.state, WorkspaceState::Active);

        // Next call must see needs_reconciliation and refuse with GitOutcomeUnknown.
        let retry_req = RetireWorktreeRequest {
            command: IntegrationCommandContext {
                actor_id: actor,
                command_id: CommandId::from_u128(0x6173_2001),
                request_id: RequestId::from_u128(0x6173_2002),
                authority_generation: auth,
            },
            expected_revision: Revision::new(2),
            ..req
        };
        let err = store
            .prepare_retire_worktree_intent(retry_req, "user:git03-test".to_owned())
            .unwrap_err();
        assert_eq!(err.reason_code(), Some(ReasonCode::GitOutcomeUnknown));
    }

    #[test]
    fn t_git03_two_phase_retire_verified_removed_retires_worktree_and_replays() {
        let (_dir, store, pid, wt_id) = seed_worktree_store("git03-store-ok");
        let auth = store.daemon_state().unwrap().authority_generation;
        let actor = ActorId::new("user:git03-test").unwrap();
        let req = RetireWorktreeRequest {
            command: IntegrationCommandContext {
                actor_id: actor,
                command_id: CommandId::from_u128(0x6173_3001),
                request_id: RequestId::from_u128(0x6173_3002),
                authority_generation: auth,
            },
            project_id: pid,
            worktree_id: wt_id,
            expected_revision: Revision::new(1),
            reason: "cleanup verified".to_owned(),
            retention_policy: "keep_branch".to_owned(),
            is_dirty: false,
        };

        let intent = store
            .prepare_retire_worktree_intent(req.clone(), "user:git03-test".to_owned())
            .unwrap();
        assert!(intent.replayed.is_none());
        assert_eq!(intent.worktree.state, "retiring");

        let done = store
            .finalize_retire_worktree_outcome(FinalizeRetireWorktreeRequest {
                request: req.clone(),
                action_id: intent.action_id,
                evidence_id: None,
                outcome: RetireWorktreePhysicalOutcome::VerifiedRemoved {
                    observation_json: json!({
                        "removed_from_disk": true,
                        "removed_from_git": true,
                    }),
                },
            })
            .unwrap();
        let FinalizeRetireWorktreeOutcome::Retired(retired) = done else {
            panic!("retrait vérifié attendu");
        };
        assert_eq!(retired.worktree.state, "retired");
        assert_eq!(retired.worktree.revision, Revision::new(2));
        assert_eq!(retired.retired_workspace_ids, vec!["ws-git03".to_owned()]);

        let ws = store.get_workspace("ws-git03").unwrap();
        assert_eq!(ws.state, WorkspaceState::Retired);

        // Idempotent replay with a new request_id still resolves the same receipt_id.
        let mut replay_req = req;
        replay_req.command.request_id = RequestId::from_u128(0x6173_3099);
        let replayed = store
            .prepare_retire_worktree_intent(replay_req, "user:git03-test".to_owned())
            .unwrap()
            .replayed
            .expect("rejeu attendu");
        assert_eq!(replayed.receipt_id, retired.receipt_id);
        assert_eq!(
            replayed.retired_workspace_ids,
            retired.retired_workspace_ids
        );
    }
}

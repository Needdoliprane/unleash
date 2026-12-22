// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle du moteur de connaissances et d'indexation F009
//! (`discovery_uses`, `dependency_edges`, `source_snapshots`, `index_generations`, `workspaces`).
//!
//! Les commandes passent par le writer unique `SQLite`, garantissent l'idempotence via
//! `command_receipts` (au format canonique [`CommandReceipt`] avec digest excluant `request_id`),
//! la révision optimiste et l'émission atomique dans `events`.
//! `discovery_uses` est strictement append-only et fail-closed vis-à-vis de
//! `discovery_receipt_details` ; `rebuild_index` rétrograde les anciennes générations `previous`
//! en `obsolete` et l'ancienne `active` en `previous` dans la même transaction afin de satisfaire
//! `idx_index_generations_one_active`.

use std::collections::{HashSet, VecDeque};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, EvidenceId, MissionId, ProjectId, ReceiptId,
    RequestId, Revision, Sequence, Sha256Digest, TimestampMs,
};
use unleash_protocol::{CommandReceipt, EventCursor, ReasonCode, ReceiptState, canonical_sha256};
use uuid::Uuid;

use crate::commands::{ensure_command_write_mode, read_daemon_state_conn, read_daemon_state_tx};
use crate::{StoreConfig, StoreError, UnleashStore, WriteCriticality};

/// Plafond maximal d'éléments par page de lecture F009.
pub const MAX_KNOWLEDGE_PAGE_SIZE: u32 = 100;
/// Taille de page par défaut F009.
pub const DEFAULT_KNOWLEDGE_PAGE_SIZE: u32 = 50;

/// Contexte d'autorité et d'idempotence d'une commande F009.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeCommandContext {
    /// Acteur authentifié résolu par le daemon.
    pub actor_id: ActorId,
    /// Identifiant de commande idempotent (`PRIMARY KEY (actor_id, command_id)`).
    pub command_id: CommandId,
    /// Identifiant de requête IPC de transport (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité active exigée pour la mutation.
    pub authority_generation: AuthorityGeneration,
}

/// Nature d'usage durable d'un reçu de découverte (`discovery_uses.use_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryUseKind {
    /// Autorisation durable avant effet (au plus une par reçu de découverte).
    Authorization,
    /// Observation d'un effet de création.
    CreationObservation,
    /// Revalidation lors de la clôture.
    CompletionRevalidation,
}

impl DiscoveryUseKind {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Authorization => "authorization",
            Self::CreationObservation => "creation_observation",
            Self::CompletionRevalidation => "completion_revalidation",
        }
    }

    const fn event_type(self) -> &'static str {
        match self {
            Self::Authorization => "DiscoveryUseAuthorized",
            Self::CreationObservation => "DiscoveryUseObserved",
            Self::CompletionRevalidation => "DiscoveryClosureChecked",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "authorization" => Ok(Self::Authorization),
            "creation_observation" => Ok(Self::CreationObservation),
            "completion_revalidation" => Ok(Self::CompletionRevalidation),
            other => Err(StoreError::StorageCorrupt(format!(
                "discovery_uses.use_kind inconnu : {other}"
            ))),
        }
    }
}

/// État d'une arête de dépendance entre missions (`dependency_edges.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyEdgeState {
    /// En attente de satisfaction par la mission productrice.
    Pending,
    /// Condition satisfaite et prouvée (état terminal).
    Satisfied,
    /// Dépendance bloquée.
    Blocked,
    /// Dépendance annulée (état terminal).
    Cancelled,
}

impl DependencyEdgeState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Satisfied => "satisfied",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
        }
    }

    const fn is_terminal(self) -> bool {
        matches!(self, Self::Satisfied | Self::Cancelled)
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "satisfied" => Ok(Self::Satisfied),
            "blocked" => Ok(Self::Blocked),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(StoreError::StorageCorrupt(format!(
                "dependency_edges.state inconnu : {other}"
            ))),
        }
    }
}

/// Type de source capturée dans `source_snapshots`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceSnapshotKind {
    /// Snapshot d'arbre Git.
    GitSnapshot,
    /// Snapshot de ressource connecteur.
    ResourceSnapshot,
    /// Snapshot de système de fichiers.
    FileSnapshot,
    /// Version publiée du registre.
    RegistryVersion,
}

impl SourceSnapshotKind {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::GitSnapshot => "git_snapshot",
            Self::ResourceSnapshot => "resource_snapshot",
            Self::FileSnapshot => "file_snapshot",
            Self::RegistryVersion => "registry_version",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "git_snapshot" => Ok(Self::GitSnapshot),
            "resource_snapshot" => Ok(Self::ResourceSnapshot),
            "file_snapshot" => Ok(Self::FileSnapshot),
            "registry_version" => Ok(Self::RegistryVersion),
            other => Err(StoreError::StorageCorrupt(format!(
                "source_snapshots.source_kind inconnu : {other}"
            ))),
        }
    }
}

/// Cohérence de capture dans `source_snapshots`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceSnapshotConsistency {
    /// Arbre Git cohérent.
    GitTreeCoherent,
    /// Capture système de fichiers atomique cohérente.
    AtomicFsCoherent,
    /// Version immuable cohérente.
    ImmutableVersionCoherent,
    /// Cohérence non vérifiée.
    Unverified,
    /// Mutation détectée pendant la capture.
    Inconsistent,
}

impl SourceSnapshotConsistency {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::GitTreeCoherent => "git_tree_coherent",
            Self::AtomicFsCoherent => "atomic_fs_coherent",
            Self::ImmutableVersionCoherent => "immutable_version_coherent",
            Self::Unverified => "unverified",
            Self::Inconsistent => "inconsistent",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "git_tree_coherent" => Ok(Self::GitTreeCoherent),
            "atomic_fs_coherent" => Ok(Self::AtomicFsCoherent),
            "immutable_version_coherent" => Ok(Self::ImmutableVersionCoherent),
            "unverified" => Ok(Self::Unverified),
            "inconsistent" => Ok(Self::Inconsistent),
            other => Err(StoreError::StorageCorrupt(format!(
                "source_snapshots.consistency inconnu : {other}"
            ))),
        }
    }
}

/// État de rétention d'un snapshot dans `source_snapshots`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceSnapshotState {
    /// Snapshot vivant et lisible.
    Live,
    /// Snapshot tombstoné par rétention.
    Tombstone,
}

impl SourceSnapshotState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Tombstone => "tombstone",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "live" => Ok(Self::Live),
            "tombstone" => Ok(Self::Tombstone),
            other => Err(StoreError::StorageCorrupt(format!(
                "source_snapshots.state inconnu : {other}"
            ))),
        }
    }
}

/// État d'une génération d'index local (`index_generations.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexGenerationState {
    /// Index en cours de construction.
    Building,
    /// Unique génération active pour ce projet.
    Active,
    /// Génération précédente conservée après bascule.
    Previous,
    /// Génération obsolète.
    Obsolete,
    /// Construction en échec.
    Failed,
}

impl IndexGenerationState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Building => "building",
            Self::Active => "active",
            Self::Previous => "previous",
            Self::Obsolete => "obsolete",
            Self::Failed => "failed",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "building" => Ok(Self::Building),
            "active" => Ok(Self::Active),
            "previous" => Ok(Self::Previous),
            "obsolete" => Ok(Self::Obsolete),
            "failed" => Ok(Self::Failed),
            other => Err(StoreError::StorageCorrupt(format!(
                "index_generations.state inconnu : {other}"
            ))),
        }
    }
}

/// Nature d'un espace de travail logique (`workspaces.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    /// Worktree Git géré.
    GitWorktree,
    /// Répertoire local hors Git.
    Directory,
    /// Portée documentaire issue d'un connecteur.
    DocumentScope,
}

impl WorkspaceKind {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::GitWorktree => "git_worktree",
            Self::Directory => "directory",
            Self::DocumentScope => "document_scope",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "git_worktree" => Ok(Self::GitWorktree),
            "directory" => Ok(Self::Directory),
            "document_scope" => Ok(Self::DocumentScope),
            other => Err(StoreError::StorageCorrupt(format!(
                "workspaces.kind inconnu : {other}"
            ))),
        }
    }
}

/// État d'un espace de travail logique (`workspaces.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceState {
    /// Espace actif.
    Active,
    /// Espace périmé à rafraîchir.
    Stale,
    /// Espace retiré.
    Retired,
}

impl WorkspaceState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Stale => "stale",
            Self::Retired => "retired",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "active" => Ok(Self::Active),
            "stale" => Ok(Self::Stale),
            "retired" => Ok(Self::Retired),
            other => Err(StoreError::StorageCorrupt(format!(
                "workspaces.state inconnu : {other}"
            ))),
        }
    }
}

/// Catégorie d'objet consulté lors de `SearchKnowledge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeEntityKind {
    /// Instantané de source (`source_snapshots`).
    SourceSnapshot,
    /// Espace de travail (`workspaces`).
    Workspace,
    /// Reçu de découverte (`discovery_receipts`).
    DiscoveryReceipt,
    /// Entrée de registre (`registry_entries`).
    RegistryEntry,
}

/// Exigence de fraîcheur d'index formulée par `SearchKnowledge` (F009).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequiredFreshness {
    /// Exige une génération d'index `active` alignée sur le dernier snapshot vivant et le flux courant.
    Current,
    /// Autorise une réponse partielle/périmée avec limites explicites.
    CurrentOrExplicitlyPartial,
}

/// État de fraîcheur observé de la génération d'index active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeFreshnessStatus {
    /// Index actif aligné sur le dernier snapshot vivant du projet et sur le flux courant.
    Current,
    /// Index actif en retard, snapshot tombstoné ou flux différent.
    Stale,
    /// Aucune génération d'index active pour ce projet.
    Unavailable,
}

/// Couverture retournée par `SearchKnowledge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeCoverageStatus {
    /// Couverture complète à l'index courant.
    Complete,
    /// Couverture partielle explicitement bornée.
    Partial,
    /// Index périmé.
    Stale,
    /// Index indisponible.
    Unavailable,
}

/// Enregistrement append-only d'un usage de reçu de découverte (`discovery_uses`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryUseRecord {
    /// Identifiant unique de l'usage.
    pub use_id: String,
    /// Reçu de découverte rattaché.
    pub discovery_receipt_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Nature de l'usage (`authorization`, `creation_observation`, `completion_revalidation`).
    pub use_kind: DiscoveryUseKind,
    /// Usage précédent dans la chaîne causale éventuelle.
    pub predecessor_use_id: Option<String>,
    /// Action broker éventuellement liée.
    pub action_id: Option<ActionId>,
    /// Nature de la cible logique.
    pub target_kind: String,
    /// Identifiant de la cible logique.
    pub target_id: String,
    /// Version de la cible si connue.
    pub target_version: Option<String>,
    /// Digest de la cible si connu.
    pub target_digest: Option<String>,
    /// Curseur observé avant effet (`JSON` objet).
    pub before_cursor: Option<Value>,
    /// Curseur observé après effet (`JSON` objet).
    pub after_cursor: Option<Value>,
    /// Reçu de commande ayant engagé cet usage.
    pub command_receipt_id: ReceiptId,
    /// Horodatage d'enregistrement (ms UTC).
    pub recorded_at_ms: TimestampMs,
}

/// Arête de dépendance entre deux missions (`dependency_edges`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyEdgeRecord {
    /// Identifiant unique de la dépendance.
    pub dependency_id: String,
    /// Projet commun aux deux missions.
    pub project_id: ProjectId,
    /// Mission productrice attendue.
    pub producer_mission_id: MissionId,
    /// Mission consommatrice en attente.
    pub consumer_mission_id: MissionId,
    /// Référence de ressource ou livrable attendu.
    pub expected_resource_ref: String,
    /// Condition structurée (`JSON` objet).
    pub condition: Value,
    /// État courant de la dépendance.
    pub state: DependencyEdgeState,
    /// Preuve de satisfaction éventuelle dans `evidence`.
    pub satisfied_evidence_id: Option<EvidenceId>,
    /// Révision optimiste.
    pub revision: Revision,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Instantané durable d'une source de connaissances (`source_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSnapshotRecord {
    /// Identifiant unique du snapshot.
    pub snapshot_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Nature de source.
    pub source_kind: SourceSnapshotKind,
    /// Référence de la source capturée.
    pub source_ref: String,
    /// Empreinte de contenu.
    pub content_digest: String,
    /// Numéro de génération monotone (`>= 1`).
    pub generation: u64,
    /// Cohérence de capture.
    pub consistency: SourceSnapshotConsistency,
    /// Objet manifeste éventuel dans `object_records`.
    pub manifest_object_hash: Option<Sha256Digest>,
    /// Révision de politique d'accès au moment de la capture.
    pub policy_revision: Revision,
    /// Révision optimiste du snapshot.
    pub revision: Revision,
    /// Horodatage d'observation (ms UTC).
    pub observed_at_ms: TimestampMs,
    /// Horizon de rétention éventuel (ms UTC).
    pub retained_until_ms: Option<TimestampMs>,
    /// État (`live` ou `tombstone`).
    pub state: SourceSnapshotState,
}

/// Génération d'index local F009 (`index_generations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexGenerationRecord {
    /// Identifiant unique de la génération d'index.
    pub generation_id: String,
    /// Projet indexé.
    pub project_id: ProjectId,
    /// Snapshot de source indexé.
    pub snapshot_id: String,
    /// Chemin relatif de la base d'index locale.
    pub index_db_relpath: String,
    /// Profil d'analyseurs utilisé (`JSON` objet).
    pub analyzer_profile: Value,
    /// Flux d'événements du watermark.
    pub watermark_stream_id: String,
    /// Séquence d'événement du watermark.
    pub watermark_sequence: u64,
    /// État de la génération (`active`, `previous`, etc.).
    pub state: IndexGenerationState,
    /// Révision optimiste.
    pub revision: Revision,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Horodatage d'activation éventuel (ms UTC).
    pub activated_at_ms: Option<TimestampMs>,
    /// Horodatage de dernière mise à jour (ms UTC).
    pub updated_at_ms: TimestampMs,
    /// Reçu de commande ayant engagé cette génération.
    pub command_receipt_id: Option<ReceiptId>,
}

/// Espace de travail logique (`workspaces`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRecord {
    /// Identifiant unique de l'espace de travail.
    pub workspace_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Nature (`git_worktree`, `directory`, `document_scope`).
    pub kind: WorkspaceKind,
    /// Worktree Git associé éventuel.
    pub worktree_id: Option<String>,
    /// Chemin racine canonique ou descripteur.
    pub root_path: String,
    /// Snapshot actif rattaché éventuel.
    pub active_snapshot_id: Option<String>,
    /// État courant de l'espace de travail.
    pub state: WorkspaceState,
    /// Révision optimiste.
    pub revision: Revision,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Requête d'attachement append-only d'un reçu de découverte (`AttachDiscoveryReceipt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachDiscoveryReceiptRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: KnowledgeCommandContext,
    /// Identifiant unique attribué à cet usage.
    pub use_id: String,
    /// Reçu de découverte existant dans `discovery_receipts` et `discovery_receipt_details`.
    pub discovery_receipt_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Nature de l'usage.
    pub use_kind: DiscoveryUseKind,
    /// Usage prédécesseur optionnel (doit appartenir au même reçu et au même projet).
    pub predecessor_use_id: Option<String>,
    /// Action broker éventuellement rattachée (même projet et même lignée d'autorité).
    pub action_id: Option<ActionId>,
    /// Nature de la cible logique.
    pub target_kind: String,
    /// Identifiant de la cible logique.
    pub target_id: String,
    /// Version de cible éventuelle.
    pub target_version: Option<String>,
    /// Digest de cible éventuel.
    pub target_digest: Option<String>,
    /// Curseur avant effet (`JSON` objet optionnel).
    pub before_cursor: Option<Value>,
    /// Curseur après effet (`JSON` objet optionnel).
    pub after_cursor: Option<Value>,
}

/// Résultat d'une commande `AttachDiscoveryReceipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryUseResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// Enregistrement append-only créé dans `discovery_uses`.
    pub discovery_use: DiscoveryUseRecord,
}

/// Requête de création ou mise à jour d'une dépendance entre missions (`RequestDependency`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestDependencyRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: KnowledgeCommandContext,
    /// Identifiant de la dépendance.
    pub dependency_id: String,
    /// Projet commun aux deux missions.
    pub project_id: ProjectId,
    /// Mission productrice.
    pub producer_mission_id: MissionId,
    /// Mission consommatrice (doit différer de `producer_mission_id` et ne créer aucun cycle).
    pub consumer_mission_id: MissionId,
    /// Référence de ressource attendue.
    pub expected_resource_ref: String,
    /// Condition structurée (`JSON` objet).
    pub condition: Value,
    /// État cible (`pending`, `satisfied`, `blocked`, `cancelled`).
    pub state: DependencyEdgeState,
    /// Preuve de satisfaction disponible dans `evidence` (obligatoire pour `state = satisfied`).
    pub satisfied_evidence_id: Option<EvidenceId>,
    /// Révision attendue (`0` lors de la création).
    pub expected_revision: Revision,
}

/// Résultat d'une commande `RequestDependency`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyEdgeResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// État engagé de l'arête de dépendance.
    pub dependency: DependencyEdgeRecord,
}

/// Requête de reconstruction atomique d'un snapshot et d'une génération d'index (`RebuildIndex`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebuildIndexRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: KnowledgeCommandContext,
    /// Projet indexé.
    pub project_id: ProjectId,
    /// Identifiant du nouveau snapshot dans `source_snapshots`.
    pub snapshot_id: String,
    /// Nature de source capturée.
    pub source_kind: SourceSnapshotKind,
    /// Référence de source.
    pub source_ref: String,
    /// Digest de contenu du snapshot.
    pub content_digest: String,
    /// Numéro de génération de source (`>= 1`).
    pub source_generation: u64,
    /// Cohérence de capture.
    pub consistency: SourceSnapshotConsistency,
    /// Objet manifeste `live` éventuel déjà présent dans `object_records`.
    pub manifest_object_hash: Option<Sha256Digest>,
    /// Révision de politique observée.
    pub policy_revision: Revision,
    /// Horizon de rétention éventuel (ms UTC).
    pub retained_until_ms: Option<TimestampMs>,
    /// Identifiant de la nouvelle génération dans `index_generations`.
    pub generation_id: String,
    /// Chemin relatif du fichier d'index local.
    pub index_db_relpath: String,
    /// Profil d'analyseurs utilisé (`JSON` objet).
    pub analyzer_profile: Value,
    /// Espace de travail optionnel à relier au nouveau `snapshot_id`.
    pub workspace_id: Option<String>,
    /// Révision attendue de la génération active actuelle (`0` s'il n'en existe aucune).
    pub expected_active_generation_revision: Option<Revision>,
}

/// Résultat d'une commande `RebuildIndex`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebuildIndexResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// Nouveau snapshot créé dans `source_snapshots`.
    pub snapshot: SourceSnapshotRecord,
    /// Nouvelle génération activée dans `index_generations`.
    pub generation: IndexGenerationRecord,
    /// Ancienne génération passée atomiquement en `previous` s'il y en avait une.
    pub previous_generation_id: Option<String>,
}

/// Filtre de liste des dépendances (`ListDependencies`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDependenciesQuery {
    /// Projet ciblé.
    pub project_id: ProjectId,
    /// Filtre optionnel sur la mission productrice.
    pub producer_mission_id: Option<MissionId>,
    /// Filtre optionnel sur la mission consommatrice.
    pub consumer_mission_id: Option<MissionId>,
    /// Filtre optionnel sur l'état.
    pub state: Option<DependencyEdgeState>,
    /// Nombre maximal d'éléments (`1..=100`).
    pub limit: Option<u32>,
    /// Curseur opaque de pagination.
    pub opaque_cursor: Option<String>,
}

/// Page de dépendances retournée par `ListDependencies`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyEdgePage {
    /// Arêtes de la page.
    pub items: Vec<DependencyEdgeRecord>,
    /// Curseur opaque de la page suivante éventuelle.
    pub opaque_next_cursor: Option<String>,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

/// Filtre de liste des espaces de travail (`ListWorkspaces`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListWorkspacesQuery {
    /// Projet ciblé.
    pub project_id: ProjectId,
    /// Filtre optionnel sur la nature de l'espace.
    pub kind: Option<WorkspaceKind>,
    /// Filtre optionnel sur l'état de l'espace.
    pub state: Option<WorkspaceState>,
    /// Nombre maximal d'éléments (`1..=100`).
    pub limit: Option<u32>,
    /// Curseur opaque de pagination.
    pub opaque_cursor: Option<String>,
}

/// Page d'espaces de travail retournée par `ListWorkspaces`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePage {
    /// Espaces de travail de la page.
    pub items: Vec<WorkspaceRecord>,
    /// Curseur opaque de la page suivante éventuelle.
    pub opaque_next_cursor: Option<String>,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

/// Requête structurée de recherche de connaissances (`SearchKnowledge`, F009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchKnowledgeQuery {
    /// Projet autorisé dans lequel s'effectue la recherche.
    pub project_id: ProjectId,
    /// Terme de recherche textuel (insensible à la casse ; vide = tout le scope autorisé).
    pub query: String,
    /// Catégories filtrées (vide = toutes les catégories F009).
    pub entity_kinds: Vec<KnowledgeEntityKind>,
    /// Exigence de fraîcheur vis-à-vis de la génération d'index active.
    pub required_freshness: RequiredFreshness,
    /// Nombre maximal d'éléments (`1..=100`).
    pub limit: Option<u32>,
    /// Curseur opaque de pagination.
    pub opaque_cursor: Option<String>,
}

/// Métadonnées de fraîcheur de la génération d'index active pour un projet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeIndexFreshness {
    /// État de fraîcheur calculé (`current`, `stale`, `unavailable`).
    pub status: KnowledgeFreshnessStatus,
    /// Identifiant de la génération d'index active éventuelle.
    pub active_generation_id: Option<String>,
    /// Snapshot couvert par la génération active éventuelle.
    pub active_snapshot_id: Option<String>,
    /// Dernier snapshot vivant observé pour le projet.
    pub latest_live_snapshot_id: Option<String>,
    /// Flux watermark de la génération active éventuelle.
    pub watermark_stream_id: Option<String>,
    /// Séquence watermark de la génération active éventuelle.
    pub watermark_sequence: Option<u64>,
}

/// Résultat unitaire d'une recherche `SearchKnowledge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeSearchItem {
    /// Catégorie d'entité retournée.
    pub entity_kind: KnowledgeEntityKind,
    /// Identifiant canonique de l'entité.
    pub entity_id: String,
    /// Libellé ou référence structurée de l'entité.
    pub reference: String,
    /// État courant de l'entité.
    pub state: String,
    /// Digest propre de l'entité lorsqu'il est observé.
    pub digest: Option<String>,
    /// Horodatage d'observation éventuel (ms UTC).
    pub observed_at_ms: Option<TimestampMs>,
    /// Catégorie de source de provenance (`source_snapshot`, `workspace`, `discovery_receipt`, `registry_entry`).
    pub provenance_kind: String,
    /// Référence typée de provenance.
    pub provenance_ref: String,
    /// Cohérence propre de l'observation si vérifiée.
    pub consistency: Option<String>,
    /// Méthode ou génération d'analyse ayant produit cette entrée si disponible.
    pub method: Option<String>,
    /// Portée d'accès observée (`project:<id>` ou `global`).
    pub access_scope: String,
}

/// Résultat complet d'une requête `SearchKnowledge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeSearchResult {
    /// Projet interrogé.
    pub project_id: ProjectId,
    /// Résultats de la page courante.
    pub items: Vec<KnowledgeSearchItem>,
    /// Métadonnées de fraîcheur de la génération d'index active.
    pub freshness: KnowledgeIndexFreshness,
    /// Couverture globale de la recherche.
    pub coverage_status: KnowledgeCoverageStatus,
    /// Limites explicites lorsque la couverture n'est pas complète.
    pub limitations: Vec<String>,
    /// Curseur opaque de la page suivante éventuelle.
    pub opaque_next_cursor: Option<String>,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

struct ReplayedReceipt {
    receipt: CommandReceipt,
    aggregate_id: String,
}

impl UnleashStore {
    /// Enregistre en mode append-only un usage de reçu dans `discovery_uses` (`AttachDiscoveryReceipt`, F009).
    ///
    /// Fail-closed : exige la ligne autoritative correspondante dans `discovery_receipt_details`
    /// pour le même projet et non expirée (`valid_until_ms >= now`), vérifie l'appartenance exacte
    /// de `predecessor_use_id` et `action_id`, et impose l'unicité de `use_kind = authorization`
    /// par reçu.
    ///
    /// # Errors
    /// Refuse un reçu, détail ou projet absent, une incohérence de projet/lignée, un reçu expiré
    /// (`ReceiptValidationExpired`), un double `Authorization`, un prédécesseur ou une action
    /// incompatibles, une collision sur `use_id` ou un conflit d'idempotence.
    pub fn attach_discovery_receipt(
        &self,
        request: AttachDiscoveryReceiptRequest,
    ) -> Result<DiscoveryUseResult, StoreError> {
        validate_attach_discovery_request(&request)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("AttachDiscoveryReceipt", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "AttachDiscoveryReceipt", digest)?
            {
                let discovery_use = read_discovery_use_conn(tx, &replayed.aggregate_id)?
                    .ok_or_else(|| {
                        StoreError::StorageCorrupt("discovery_uses absent au rejeu".to_owned())
                    })?;
                return Ok(DiscoveryUseResult {
                    receipt_id: replayed.receipt.receipt_id,
                    discovery_use,
                });
            }
            tx_attach_discovery_receipt(tx, &config, now, &request, digest)
        })
    }

    /// Crée ou met à jour une arête dans `dependency_edges` (`RequestDependency`, F009).
    ///
    /// Rejette toute auto-dépendance (`producer == consumer`) ainsi que tout cycle transitif avec
    /// `ContractViolation/DEPENDENCY_CYCLE`, exige une preuve disponible pour `Satisfied` et
    /// verrouille les états terminaux `Satisfied`/`Cancelled`.
    ///
    /// # Errors
    /// Refuse une auto-dépendance ou un cycle (`DependencyCycle`), un conflit de révision, une
    /// transition depuis un état terminal (`TerminalImmutable`), `Satisfied` sans preuve
    /// disponible, des missions absentes/hors projet ou un conflit d'idempotence.
    pub fn request_dependency(
        &self,
        request: RequestDependencyRequest,
    ) -> Result<DependencyEdgeResult, StoreError> {
        validate_non_empty(&request.dependency_id, "dependency_id")?;
        validate_non_empty(&request.expected_resource_ref, "expected_resource_ref")?;
        ensure_json_object(&request.condition, "condition")?;
        if request.producer_mission_id == request.consumer_mission_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DependencyCycle),
                message: "auto-dépendance interdite (producer_mission_id == consumer_mission_id)"
                    .to_owned(),
            });
        }
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("RequestDependency", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "RequestDependency", digest)?
            {
                let current =
                    read_dependency_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("dépendance absente au rejeu".to_owned())
                    })?;
                // Seules la date de création et les extrémités sont immuables.
                let dependency = DependencyEdgeRecord {
                    expected_resource_ref: request.expected_resource_ref,
                    condition: request.condition,
                    state: request.state,
                    satisfied_evidence_id: request.satisfied_evidence_id,
                    revision: replayed.receipt.new_revision,
                    updated_at_ms: TimestampMs::new(
                        replayed.receipt.accepted_at.timestamp_millis(),
                    ),
                    ..current
                };
                return Ok(DependencyEdgeResult {
                    receipt_id: replayed.receipt.receipt_id,
                    dependency,
                });
            }
            tx_request_dependency(tx, &config, now, &request, digest)
        })
    }

    /// Crée un snapshot de source et active atomiquement une nouvelle génération d'index
    /// (`RebuildIndex`, F009), en rétrogradant d'abord les générations `previous` en `obsolete`
    /// puis l'ancienne `active` en `previous`.
    ///
    /// # Errors
    /// Refuse un projet absent, un objet manifeste absent ou non `live`, un espace de travail hors
    /// projet ou retiré, un conflit de révision sur la génération active ou un conflit d'idempotence.
    pub fn rebuild_index(
        &self,
        request: RebuildIndexRequest,
    ) -> Result<RebuildIndexResult, StoreError> {
        validate_rebuild_index_request(&request)?;
        self.ensure_sufficient_disk_space()?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("RebuildIndex", &request)?;
            if let Some(replayed) = check_replay_tx(tx, &request.command, "RebuildIndex", digest)? {
                return replay_rebuild_index_tx(tx, &replayed);
            }
            tx_rebuild_index(tx, &config, now, &request, digest)
        })
    }

    /// Lit une arête de dépendance par identifiant (`GetDependency`, F009).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'arête n'existe pas.
    pub fn get_dependency(&self, dependency_id: &str) -> Result<DependencyEdgeRecord, StoreError> {
        validate_non_empty(dependency_id, "dependency_id")?;
        let target = dependency_id.to_owned();
        self.read_snapshot(move |conn, _| {
            let _ = read_daemon_state_conn(conn)?;
            read_dependency_conn(conn, &target)?
                .ok_or_else(|| StoreError::NotFound("arête de dépendance".to_owned()))
        })
    }

    /// Liste les dépendances d'un projet avec filtres et pagination (`ListDependencies`, F009).
    ///
    /// # Errors
    /// Refuse une limite ou un curseur invalide, ou une erreur de lecture `SQLite`.
    pub fn list_dependencies(
        &self,
        query: ListDependenciesQuery,
    ) -> Result<DependencyEdgePage, StoreError> {
        let limit = parse_limit(query.limit)?;
        let offset = parse_cursor(query.opaque_cursor.as_deref())?;
        let snapshot =
            self.project_snapshot(move |conn| read_dependencies_conn(conn, &query, limit, offset))?;
        Ok(DependencyEdgePage {
            items: snapshot.value.0,
            opaque_next_cursor: snapshot.value.1,
            watermark: snapshot.cursor,
        })
    }

    /// Lit un instantané de source par identifiant (`GetSnapshot`, F009).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le snapshot est absent.
    pub fn get_snapshot(&self, snapshot_id: &str) -> Result<SourceSnapshotRecord, StoreError> {
        validate_non_empty(snapshot_id, "snapshot_id")?;
        let target = snapshot_id.to_owned();
        self.read_snapshot(move |conn, _| {
            let _ = read_daemon_state_conn(conn)?;
            read_snapshot_conn(conn, &target)?
                .ok_or_else(|| StoreError::NotFound("snapshot de source".to_owned()))
        })
    }

    /// Lit un espace de travail par identifiant (`GetWorkspace`, F009).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'espace de travail est absent.
    pub fn get_workspace(&self, workspace_id: &str) -> Result<WorkspaceRecord, StoreError> {
        validate_non_empty(workspace_id, "workspace_id")?;
        let target = workspace_id.to_owned();
        self.read_snapshot(move |conn, _| {
            let _ = read_daemon_state_conn(conn)?;
            read_workspace_conn(conn, &target)?
                .ok_or_else(|| StoreError::NotFound("espace de travail".to_owned()))
        })
    }

    /// Liste les espaces de travail d'un projet (`ListWorkspaces`, F009).
    ///
    /// # Errors
    /// Refuse une limite ou un curseur invalide, ou une erreur de lecture `SQLite`.
    pub fn list_workspaces(&self, query: ListWorkspacesQuery) -> Result<WorkspacePage, StoreError> {
        let limit = parse_limit(query.limit)?;
        let offset = parse_cursor(query.opaque_cursor.as_deref())?;
        let snapshot =
            self.project_snapshot(move |conn| read_workspaces_conn(conn, &query, limit, offset))?;
        Ok(WorkspacePage {
            items: snapshot.value.0,
            opaque_next_cursor: snapshot.value.1,
            watermark: snapshot.cursor,
        })
    }

    /// Effectue une recherche structurée sur `source_snapshots`, `workspaces`, `discovery_receipts`
    /// et `registry_entries` avec métadonnées de fraîcheur de l'`index_generation` active
    /// (`SearchKnowledge`, F009).
    ///
    /// # Errors
    /// Refuse un projet inexistant, un curseur/limite invalide, ou un index périmé/indisponible
    /// lorsque `required_freshness == RequiredFreshness::Current` (`ResourceBusy/INDEX_STALE`).
    pub fn search_knowledge(
        &self,
        query: SearchKnowledgeQuery,
    ) -> Result<KnowledgeSearchResult, StoreError> {
        let limit = parse_limit(query.limit)?;
        let offset = parse_cursor(query.opaque_cursor.as_deref())?;
        let project_id = query.project_id;
        let snapshot = self.project_snapshot(move |conn| {
            read_search_knowledge_conn(conn, &query, limit, offset)
        })?;
        let rows = snapshot.value;
        Ok(KnowledgeSearchResult {
            project_id,
            items: rows.items,
            freshness: rows.freshness,
            coverage_status: rows.coverage_status,
            limitations: rows.limitations,
            opaque_next_cursor: rows.next_cursor,
            watermark: snapshot.cursor,
        })
    }
}

// ============================================================================
// Implémentations transactionnelles d'écriture
// ============================================================================

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique AttachDiscoveryReceipt (contrôles fail-closed details/valid_until/predecessor/action/unicité authorization, insert, événement et reçu)"
)]
fn tx_attach_discovery_receipt(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &AttachDiscoveryReceiptRequest,
    digest: Sha256Digest,
) -> Result<DiscoveryUseResult, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    ensure_project_exists_tx(tx, req.project_id)?;
    let receipt_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM discovery_receipts WHERE discovery_receipt_id = ?1)",
        [&req.discovery_receipt_id],
        |row| row.get(0),
    )?;
    if !receipt_exists {
        return Err(StoreError::NotFound("reçu de découverte".to_owned()));
    }

    // E4 fail-closed : exige la ligne autoritative `discovery_receipt_details`
    let detail_row: Option<(String, i64)> = tx
        .query_row(
            "SELECT project_id, valid_until_ms
               FROM discovery_receipt_details
              WHERE discovery_receipt_id = ?1",
            [&req.discovery_receipt_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((bound_proj, valid_until_ms)) = detail_row else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryEvidenceMissing),
            message: format!(
                "détails autoritatifs manquants dans discovery_receipt_details pour '{}'",
                req.discovery_receipt_id
            ),
        });
    };
    let project_str = req.project_id.to_string();
    if bound_proj != project_str {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::DiscoveryOriginMismatch),
            message: "le reçu de découverte appartient à un autre projet".to_owned(),
        });
    }
    if valid_until_ms < now.as_i64() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ReceiptValidationExpired),
            message: format!("reçu de découverte '{}' expiré", req.discovery_receipt_id),
        });
    }

    if let Some(pred_id) = &req.predecessor_use_id {
        if pred_id == &req.use_id {
            return Err(invalid_arg("predecessor_use_id ne peut pas égaler use_id"));
        }
        let pred_row: Option<(String, String)> = tx
            .query_row(
                "SELECT discovery_receipt_id, project_id FROM discovery_uses WHERE use_id = ?1",
                [pred_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match pred_row {
            Some((pred_rcpt, pred_proj))
                if pred_proj == project_str && pred_rcpt == req.discovery_receipt_id => {}
            Some(_) => {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::DiscoveryOriginMismatch),
                    message: "predecessor_use_id appartient à un autre reçu ou un autre projet"
                        .to_owned(),
                });
            }
            None => {
                return Err(StoreError::NotFound(
                    "usage prédécesseur de découverte".to_owned(),
                ));
            }
        }
    }

    if let Some(action_id) = req.action_id {
        let action_row: Option<(Option<String>, String)> = tx
            .query_row(
                "SELECT project_id, authority_generation FROM actions WHERE action_id = ?1",
                [action_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((act_proj, act_auth)) = action_row else {
            return Err(StoreError::NotFound("action broker".to_owned()));
        };
        if act_proj.as_deref() != Some(project_str.as_str())
            || act_auth != daemon.authority_generation.to_string()
        {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::DiscoveryOriginMismatch),
                message: "action_id hors projet ou hors lignée d'autorité active".to_owned(),
            });
        }
    }

    if req.use_kind == DiscoveryUseKind::Authorization {
        let already_authorized: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM discovery_uses
                 WHERE discovery_receipt_id = ?1 AND use_kind = 'authorization'
             )",
            [&req.discovery_receipt_id],
            |row| row.get(0),
        )?;
        if already_authorized {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: format!(
                    "le reçu '{}' possède déjà une autorisation d'usage exclusive",
                    req.discovery_receipt_id
                ),
            });
        }
    }

    let use_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM discovery_uses WHERE use_id = ?1)",
        [&req.use_id],
        |row| row.get(0),
    )?;
    if use_exists {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("discovery_uses '{}' existe déjà (append-only)", req.use_id),
        });
    }

    let before_json = req
        .before_cursor
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let after_json = req
        .after_cursor
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());

    tx.execute(
        "INSERT INTO discovery_uses(
            use_id, discovery_receipt_id, project_id, use_kind, predecessor_use_id, action_id,
            target_kind, target_id, target_version, target_digest, before_cursor_json,
            after_cursor_json, command_receipt_id, recorded_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            req.use_id,
            req.discovery_receipt_id,
            project_str,
            req.use_kind.as_str(),
            req.predecessor_use_id,
            req.action_id.map(|id| id.to_string()),
            req.target_kind,
            req.target_id,
            req.target_version,
            req.target_digest,
            before_json,
            after_json,
            receipt_id.to_string(),
            now.as_i64(),
        ],
    )?;

    let discovery_use = DiscoveryUseRecord {
        use_id: req.use_id.clone(),
        discovery_receipt_id: req.discovery_receipt_id.clone(),
        project_id: req.project_id,
        use_kind: req.use_kind,
        predecessor_use_id: req.predecessor_use_id.clone(),
        action_id: req.action_id,
        target_kind: req.target_kind.clone(),
        target_id: req.target_id.clone(),
        target_version: req.target_version.clone(),
        target_digest: req.target_digest.clone(),
        before_cursor: req.before_cursor.clone(),
        after_cursor: req.after_cursor.clone(),
        command_receipt_id: receipt_id,
        recorded_at_ms: now,
    };
    let event_rev =
        next_event_aggregate_revision_tx(tx, "discovery_receipt", &req.discovery_receipt_id)?;
    let payload = json!({
        "use_id": req.use_id,
        "discovery_receipt_id": req.discovery_receipt_id,
        "use_kind": req.use_kind.as_str(),
        "target_kind": req.target_kind,
        "target_id": req.target_id,
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "discovery_receipt",
        &req.discovery_receipt_id,
        event_rev,
        req.use_kind.event_type(),
        Some(&project_str),
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "AttachDiscoveryReceipt",
        digest,
        &req.use_id,
        Revision::new(1),
        Some(seq),
        Some(format!("discovery-use:{}", req.use_id)),
    )?;
    Ok(DiscoveryUseResult {
        receipt_id,
        discovery_use,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RequestDependency (révision/terminal avant cycle, preuve disponible pour Satisfied, upsert, événement et reçu)"
)]
fn tx_request_dependency(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RequestDependencyRequest,
    digest: Sha256Digest,
) -> Result<DependencyEdgeResult, StoreError> {
    ensure_project_exists_tx(tx, req.project_id)?;
    ensure_mission_in_project_tx(tx, req.producer_mission_id, req.project_id)?;
    ensure_mission_in_project_tx(tx, req.consumer_mission_id, req.project_id)?;

    let existing = read_dependency_conn(tx, &req.dependency_id)?;
    if let Some(current) = &existing {
        ensure_revision(
            current.revision,
            req.expected_revision,
            req.command.command_id,
        )?;
        if current.state.is_terminal() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!(
                    "dépendance '{}' déjà terminale ({})",
                    req.dependency_id,
                    current.state.as_str()
                ),
            });
        }
        if current.project_id != req.project_id
            || current.producer_mission_id != req.producer_mission_id
            || current.consumer_mission_id != req.consumer_mission_id
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "les extrémités d'une arête de dépendance sont immuables".to_owned(),
            });
        }
    } else {
        ensure_revision(
            Revision::INITIAL,
            req.expected_revision,
            req.command.command_id,
        )?;
    }

    if req.state == DependencyEdgeState::Satisfied && req.satisfied_evidence_id.is_none() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: "state=satisfied exige un satisfied_evidence_id disponible".to_owned(),
        });
    }
    if let Some(evidence_id) = req.satisfied_evidence_id {
        let ev_available: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM evidence WHERE evidence_id = ?1 AND availability = 'available'
             )",
            [evidence_id.to_string()],
            |row| row.get(0),
        )?;
        if !ev_available {
            return Err(StoreError::EvidenceUnavailable(format!(
                "preuve de dépendance '{evidence_id}' absente ou indisponible"
            )));
        }
    }

    if matches!(
        req.state,
        DependencyEdgeState::Pending | DependencyEdgeState::Blocked
    ) && creates_dependency_cycle_tx(
        tx,
        req.project_id,
        req.producer_mission_id,
        req.consumer_mission_id,
        &req.dependency_id,
    )? {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DependencyCycle),
            message: "la dépendance demandée introduirait un cycle dans le graphe des missions"
                .to_owned(),
        });
    }

    let condition_json = serde_json::to_string(&req.condition)?;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let project_str = req.project_id.to_string();

    let (next_rev, created_at_ms, event_type) = if let Some(current) = existing {
        let rev = current.revision.next();
        tx.execute(
            "UPDATE dependency_edges
                SET expected_resource_ref = ?1,
                    condition_json = ?2,
                    state = ?3,
                    satisfied_evidence_id = ?4,
                    revision = ?5,
                    updated_at_ms = ?6
              WHERE dependency_id = ?7",
            params![
                req.expected_resource_ref,
                condition_json,
                req.state.as_str(),
                req.satisfied_evidence_id.map(|id| id.to_string()),
                rev_to_i64(rev)?,
                now.as_i64(),
                req.dependency_id,
            ],
        )?;
        let ev_type = if req.state == DependencyEdgeState::Satisfied {
            "DependencySatisfied"
        } else {
            "DependencyUpdated"
        };
        (rev, current.created_at_ms, ev_type)
    } else {
        let rev = Revision::new(1);
        tx.execute(
            "INSERT INTO dependency_edges(
                dependency_id, project_id, producer_mission_id, consumer_mission_id,
                expected_resource_ref, condition_json, state, satisfied_evidence_id, revision,
                created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            params![
                req.dependency_id,
                project_str,
                req.producer_mission_id.to_string(),
                req.consumer_mission_id.to_string(),
                req.expected_resource_ref,
                condition_json,
                req.state.as_str(),
                req.satisfied_evidence_id.map(|id| id.to_string()),
                rev_to_i64(rev)?,
                now.as_i64(),
            ],
        )?;
        let ev_type = if req.state == DependencyEdgeState::Satisfied {
            "DependencySatisfied"
        } else {
            "DependencyAdded"
        };
        (rev, now, ev_type)
    };

    let dependency = DependencyEdgeRecord {
        dependency_id: req.dependency_id.clone(),
        project_id: req.project_id,
        producer_mission_id: req.producer_mission_id,
        consumer_mission_id: req.consumer_mission_id,
        expected_resource_ref: req.expected_resource_ref.clone(),
        condition: req.condition.clone(),
        state: req.state,
        satisfied_evidence_id: req.satisfied_evidence_id,
        revision: next_rev,
        created_at_ms,
        updated_at_ms: now,
    };
    let payload = json!({
        "dependency_id": req.dependency_id,
        "producer_mission_id": req.producer_mission_id.to_string(),
        "consumer_mission_id": req.consumer_mission_id.to_string(),
        "state": req.state.as_str(),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "dependency_edge",
        &req.dependency_id,
        next_rev,
        event_type,
        Some(&project_str),
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "RequestDependency",
        digest,
        &req.dependency_id,
        next_rev,
        Some(seq),
        Some(format!("dependency-edge:{}", req.dependency_id)),
    )?;
    Ok(DependencyEdgeResult {
        receipt_id,
        dependency,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RebuildIndex (snapshot, manifest live, bascule previous->obsolete et active->previous, workspace, événements et reçu)"
)]
fn tx_rebuild_index(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RebuildIndexRequest,
    digest: Sha256Digest,
) -> Result<RebuildIndexResult, StoreError> {
    ensure_project_exists_tx(tx, req.project_id)?;
    if let Some(manifest_hash) = req.manifest_object_hash {
        let obj_live: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live'
             )",
            [manifest_hash.as_prefixed_str()],
            |row| row.get(0),
        )?;
        if !obj_live {
            return Err(StoreError::EvidenceUnavailable(format!(
                "manifest_object_hash '{manifest_hash}' absent ou non live dans object_records"
            )));
        }
    }
    if let Some(workspace_id) = &req.workspace_id {
        let ws = read_workspace_conn(tx, workspace_id)?
            .ok_or_else(|| StoreError::NotFound("espace de travail".to_owned()))?;
        if ws.project_id != req.project_id {
            return Err(StoreError::NotFound("espace de travail".to_owned()));
        }
        if ws.state == WorkspaceState::Retired {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!("espace de travail '{workspace_id}' déjà retiré"),
            });
        }
    }

    let snap_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM source_snapshots WHERE snapshot_id = ?1)",
        [&req.snapshot_id],
        |row| row.get(0),
    )?;
    if snap_exists {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("snapshot '{}' existe déjà", req.snapshot_id),
        });
    }
    let gen_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM index_generations WHERE generation_id = ?1)",
        [&req.generation_id],
        |row| row.get(0),
    )?;
    if gen_exists {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("génération d'index '{}' existe déjà", req.generation_id),
        });
    }

    let project_str = req.project_id.to_string();
    let active_prev: Option<(String, i64)> = tx
        .query_row(
            "SELECT generation_id, revision
               FROM index_generations
              WHERE project_id = ?1 AND state = 'active'",
            [&project_str],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    if let Some(expected_rev) = req.expected_active_generation_revision {
        let current_rev = match &active_prev {
            Some((_, rev_i64)) => i64_to_rev(*rev_i64)?,
            None => Revision::INITIAL,
        };
        ensure_revision(current_rev, expected_rev, req.command.command_id)?;
    }

    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let snap_rev = Revision::new(1);
    tx.execute(
        "INSERT INTO source_snapshots(
            snapshot_id, project_id, source_kind, source_ref, content_digest, generation,
            consistency, manifest_object_hash, policy_revision, revision, observed_at_ms,
            retained_until_ms, state
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'live')",
        params![
            req.snapshot_id,
            project_str,
            req.source_kind.as_str(),
            req.source_ref,
            req.content_digest,
            u64_to_i64(req.source_generation, "source_generation")?,
            req.consistency.as_str(),
            req.manifest_object_hash.map(|h| h.as_prefixed_str()),
            rev_to_i64(req.policy_revision)?,
            rev_to_i64(snap_rev)?,
            now.as_i64(),
            req.retained_until_ms.map(|ts| ts.as_i64()),
        ],
    )?;

    // M6 : rétrograder les anciennes `previous` en `obsolete` avant de passer `active` en `previous`
    tx.execute(
        "UPDATE index_generations
            SET state = 'obsolete',
                revision = revision + 1,
                updated_at_ms = ?1
          WHERE project_id = ?2 AND state = 'previous'",
        params![now.as_i64(), project_str],
    )?;

    let previous_generation_id = if let Some((prev_id, prev_rev_i64)) = active_prev {
        let next_prev_rev = i64_to_rev(prev_rev_i64)?.next();
        tx.execute(
            "UPDATE index_generations
                SET state = 'previous',
                    revision = ?1,
                    updated_at_ms = ?2
              WHERE generation_id = ?3 AND state = 'active'",
            params![rev_to_i64(next_prev_rev)?, now.as_i64(), prev_id],
        )?;
        Some(prev_id)
    } else {
        None
    };

    let daemon = read_daemon_state_tx(tx)?;
    let max_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
        [daemon.stream_id.to_string()],
        |row| row.get(0),
    )?;
    let watermark_stream_id = daemon.stream_id.to_string();
    let watermark_sequence = i64_to_u64(max_seq, "events.sequence")?;
    let analyzer_profile_json = serde_json::to_string(&req.analyzer_profile)?;
    let gen_rev = Revision::new(1);

    tx.execute(
        "INSERT INTO index_generations(
            generation_id, project_id, snapshot_id, index_db_relpath, analyzer_profile_json,
            watermark_stream_id, watermark_sequence, state, revision, created_at_ms,
            activated_at_ms, updated_at_ms, command_receipt_id
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, ?9, ?9, ?9, ?10)",
        params![
            req.generation_id,
            project_str,
            req.snapshot_id,
            req.index_db_relpath,
            analyzer_profile_json,
            watermark_stream_id,
            max_seq,
            rev_to_i64(gen_rev)?,
            now.as_i64(),
            receipt_id.to_string(),
        ],
    )?;

    if let Some(workspace_id) = &req.workspace_id {
        tx.execute(
            "UPDATE workspaces
                SET active_snapshot_id = ?1,
                    state = 'active',
                    revision = revision + 1,
                    updated_at_ms = ?2
              WHERE workspace_id = ?3",
            params![req.snapshot_id, now.as_i64(), workspace_id],
        )?;
    }

    let snapshot = SourceSnapshotRecord {
        snapshot_id: req.snapshot_id.clone(),
        project_id: req.project_id,
        source_kind: req.source_kind,
        source_ref: req.source_ref.clone(),
        content_digest: req.content_digest.clone(),
        generation: req.source_generation,
        consistency: req.consistency,
        manifest_object_hash: req.manifest_object_hash,
        policy_revision: req.policy_revision,
        revision: snap_rev,
        observed_at_ms: now,
        retained_until_ms: req.retained_until_ms,
        state: SourceSnapshotState::Live,
    };
    let generation = IndexGenerationRecord {
        generation_id: req.generation_id.clone(),
        project_id: req.project_id,
        snapshot_id: req.snapshot_id.clone(),
        index_db_relpath: req.index_db_relpath.clone(),
        analyzer_profile: req.analyzer_profile.clone(),
        watermark_stream_id,
        watermark_sequence,
        state: IndexGenerationState::Active,
        revision: gen_rev,
        created_at_ms: now,
        activated_at_ms: Some(now),
        updated_at_ms: now,
        command_receipt_id: Some(receipt_id),
    };

    let snap_payload = json!({
        "snapshot_id": req.snapshot_id,
        "source_kind": req.source_kind.as_str(),
        "source_ref": req.source_ref,
        "generation": req.source_generation,
    });
    let first_seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "source_snapshot",
        &req.snapshot_id,
        snap_rev,
        "SourceSnapshotCaptured",
        Some(&project_str),
        &snap_payload,
    )?;
    let gen_payload = json!({
        "generation_id": req.generation_id,
        "snapshot_id": req.snapshot_id,
        "previous_generation_id": previous_generation_id,
    });
    let last_seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "index_generation",
        &req.generation_id,
        gen_rev,
        "IndexGenerationPublished",
        Some(&project_str),
        &gen_payload,
    )?;
    record_receipt_range_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "RebuildIndex",
        digest,
        &req.generation_id,
        gen_rev,
        Some(first_seq),
        Some(last_seq),
        Some(format!("index-generation:{}", req.generation_id)),
    )?;
    Ok(RebuildIndexResult {
        receipt_id,
        snapshot,
        generation,
        previous_generation_id,
    })
}

fn replay_rebuild_index_tx(
    tx: &Transaction<'_>,
    replayed: &ReplayedReceipt,
) -> Result<RebuildIndexResult, StoreError> {
    let generation = read_index_generation_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
        StoreError::StorageCorrupt("index_generation absente au rejeu".to_owned())
    })?;
    let snapshot = read_snapshot_conn(tx, &generation.snapshot_id)?
        .ok_or_else(|| StoreError::StorageCorrupt("source_snapshot absent au rejeu".to_owned()))?;
    let prev_payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM events
              WHERE causation_receipt_id = ?1
                AND event_type = 'IndexGenerationPublished'
              LIMIT 1",
            [replayed.receipt.receipt_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let previous_generation_id = prev_payload
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()?
        .and_then(|v| {
            v.get("previous_generation_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        });
    Ok(RebuildIndexResult {
        receipt_id: replayed.receipt.receipt_id,
        snapshot,
        generation,
        previous_generation_id,
    })
}

// ============================================================================
// Lectures SQLite
// ============================================================================

fn read_discovery_use_conn(
    conn: &Connection,
    use_id: &str,
) -> Result<Option<DiscoveryUseRecord>, StoreError> {
    conn.query_row(
        "SELECT use_id, discovery_receipt_id, project_id, use_kind, predecessor_use_id,
                action_id, target_kind, target_id, target_version, target_digest,
                before_cursor_json, after_cursor_json, command_receipt_id, recorded_at_ms
           FROM discovery_uses
          WHERE use_id = ?1",
        [use_id],
        map_discovery_use_row,
    )
    .optional()?
    .transpose()
}

fn read_index_generation_conn(
    conn: &Connection,
    generation_id: &str,
) -> Result<Option<IndexGenerationRecord>, StoreError> {
    conn.query_row(
        "SELECT generation_id, project_id, snapshot_id, index_db_relpath, analyzer_profile_json,
                watermark_stream_id, watermark_sequence, state, revision, created_at_ms,
                activated_at_ms, updated_at_ms, command_receipt_id
           FROM index_generations
          WHERE generation_id = ?1",
        [generation_id],
        map_index_generation_row,
    )
    .optional()?
    .transpose()
}

fn read_dependency_conn(
    conn: &Connection,
    dependency_id: &str,
) -> Result<Option<DependencyEdgeRecord>, StoreError> {
    conn.query_row(
        "SELECT dependency_id, project_id, producer_mission_id, consumer_mission_id,
                expected_resource_ref, condition_json, state, satisfied_evidence_id, revision,
                created_at_ms, updated_at_ms
           FROM dependency_edges
          WHERE dependency_id = ?1",
        [dependency_id],
        map_dependency_row,
    )
    .optional()?
    .transpose()
}

fn read_dependencies_conn(
    conn: &Connection,
    query: &ListDependenciesQuery,
    limit: usize,
    offset: usize,
) -> Result<(Vec<DependencyEdgeRecord>, Option<String>), StoreError> {
    let prod_str = query.producer_mission_id.map(|id| id.to_string());
    let cons_str = query.consumer_mission_id.map(|id| id.to_string());
    let state_str = query.state.map(|s| s.as_str().to_owned());
    let mut stmt = conn.prepare(
        "SELECT dependency_id, project_id, producer_mission_id, consumer_mission_id,
                expected_resource_ref, condition_json, state, satisfied_evidence_id, revision,
                created_at_ms, updated_at_ms
           FROM dependency_edges
          WHERE project_id = ?1
            AND (?2 IS NULL OR producer_mission_id = ?2)
            AND (?3 IS NULL OR consumer_mission_id = ?3)
            AND (?4 IS NULL OR state = ?4)
          ORDER BY created_at_ms ASC, dependency_id ASC",
    )?;
    let rows = stmt
        .query_map(
            params![query.project_id.to_string(), prod_str, cons_str, state_str],
            map_dependency_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let items: Vec<DependencyEdgeRecord> = rows.into_iter().collect::<Result<_, _>>()?;
    Ok(paginate_vec(items, limit, offset))
}

fn read_snapshot_conn(
    conn: &Connection,
    snapshot_id: &str,
) -> Result<Option<SourceSnapshotRecord>, StoreError> {
    conn.query_row(
        "SELECT snapshot_id, project_id, source_kind, source_ref, content_digest, generation,
                consistency, manifest_object_hash, policy_revision, revision, observed_at_ms,
                retained_until_ms, state
           FROM source_snapshots
          WHERE snapshot_id = ?1",
        [snapshot_id],
        map_snapshot_row,
    )
    .optional()?
    .transpose()
}

fn read_workspace_conn(
    conn: &Connection,
    workspace_id: &str,
) -> Result<Option<WorkspaceRecord>, StoreError> {
    conn.query_row(
        "SELECT workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id,
                state, revision, created_at_ms, updated_at_ms
           FROM workspaces
          WHERE workspace_id = ?1",
        [workspace_id],
        map_workspace_row,
    )
    .optional()?
    .transpose()
}

fn read_workspaces_conn(
    conn: &Connection,
    query: &ListWorkspacesQuery,
    limit: usize,
    offset: usize,
) -> Result<(Vec<WorkspaceRecord>, Option<String>), StoreError> {
    let kind_str = query.kind.map(|k| k.as_str().to_owned());
    let state_str = query.state.map(|s| s.as_str().to_owned());
    let mut stmt = conn.prepare(
        "SELECT workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id,
                state, revision, created_at_ms, updated_at_ms
           FROM workspaces
          WHERE project_id = ?1
            AND (?2 IS NULL OR kind = ?2)
            AND (?3 IS NULL OR state = ?3)
          ORDER BY created_at_ms ASC, workspace_id ASC",
    )?;
    let rows = stmt
        .query_map(
            params![query.project_id.to_string(), kind_str, state_str],
            map_workspace_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let items: Vec<WorkspaceRecord> = rows.into_iter().collect::<Result<_, _>>()?;
    Ok(paginate_vec(items, limit, offset))
}

struct KnowledgeSearchRows {
    items: Vec<KnowledgeSearchItem>,
    freshness: KnowledgeIndexFreshness,
    coverage_status: KnowledgeCoverageStatus,
    limitations: Vec<String>,
    next_cursor: Option<String>,
}

fn read_search_knowledge_conn(
    conn: &Connection,
    query: &SearchKnowledgeQuery,
    limit: usize,
    offset: usize,
) -> Result<KnowledgeSearchRows, StoreError> {
    let project_str = query.project_id.to_string();
    let project_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
        [&project_str],
        |row| row.get(0),
    )?;
    if !project_exists {
        return Err(StoreError::NotFound("projet".to_owned()));
    }

    let freshness = compute_project_index_freshness_conn(conn, &project_str)?;
    if query.required_freshness == RequiredFreshness::Current
        && freshness.status != KnowledgeFreshnessStatus::Current
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IndexStale),
            message: format!(
                "génération d'index non à jour pour le projet '{}' ({:?})",
                query.project_id, freshness.status
            ),
        });
    }

    let needle = query.query.trim().to_lowercase();
    let include_all = query.entity_kinds.is_empty();
    let mut items = Vec::new();

    if include_all
        || query
            .entity_kinds
            .contains(&KnowledgeEntityKind::SourceSnapshot)
    {
        collect_snapshot_matches(
            conn,
            &project_str,
            &needle,
            freshness.active_generation_id.as_deref(),
            freshness.active_snapshot_id.as_deref(),
            &mut items,
        )?;
    }
    if include_all || query.entity_kinds.contains(&KnowledgeEntityKind::Workspace) {
        collect_workspace_matches(conn, &project_str, &needle, &mut items)?;
    }
    if include_all
        || query
            .entity_kinds
            .contains(&KnowledgeEntityKind::DiscoveryReceipt)
    {
        collect_discovery_matches(conn, &project_str, &needle, &mut items)?;
    }
    if include_all
        || query
            .entity_kinds
            .contains(&KnowledgeEntityKind::RegistryEntry)
    {
        collect_registry_matches(conn, &project_str, &needle, &mut items)?;
    }

    items.sort_by(|a, b| {
        a.entity_id
            .cmp(&b.entity_id)
            .then_with(|| a.reference.cmp(&b.reference))
    });

    let mut limitations = Vec::new();
    let coverage_status = match freshness.status {
        KnowledgeFreshnessStatus::Current => KnowledgeCoverageStatus::Complete,
        KnowledgeFreshnessStatus::Stale => {
            limitations.push(
                "index_generation active en retard, tombstonée ou sur un flux différent".to_owned(),
            );
            KnowledgeCoverageStatus::Stale
        }
        KnowledgeFreshnessStatus::Unavailable => {
            limitations.push("aucune index_generation active pour ce projet".to_owned());
            KnowledgeCoverageStatus::Unavailable
        }
    };
    let (page, next_cursor) = paginate_vec(items, limit, offset);
    Ok(KnowledgeSearchRows {
        items: page,
        freshness,
        coverage_status,
        limitations,
        next_cursor,
    })
}

fn compute_project_index_freshness_conn(
    conn: &Connection,
    project_str: &str,
) -> Result<KnowledgeIndexFreshness, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    let active: Option<(String, String, String, i64, String)> = conn
        .query_row(
            "SELECT g.generation_id, g.snapshot_id, g.watermark_stream_id, g.watermark_sequence,
                    s.state
               FROM index_generations g
               JOIN source_snapshots s ON s.snapshot_id = g.snapshot_id
              WHERE g.project_id = ?1 AND g.state = 'active'",
            [project_str],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let latest_live_snapshot_id: Option<String> = conn
        .query_row(
            "SELECT snapshot_id
               FROM source_snapshots
              WHERE project_id = ?1 AND state = 'live'
              ORDER BY observed_at_ms DESC, generation DESC, snapshot_id DESC
              LIMIT 1",
            [project_str],
            |row| row.get(0),
        )
        .optional()?;

    let Some((gen_id, active_snap_id, stream_id, seq_i64, snap_state)) = active else {
        return Ok(KnowledgeIndexFreshness {
            status: KnowledgeFreshnessStatus::Unavailable,
            active_generation_id: None,
            active_snapshot_id: None,
            latest_live_snapshot_id,
            watermark_stream_id: None,
            watermark_sequence: None,
        });
    };
    let is_current = snap_state == "live"
        && latest_live_snapshot_id.as_deref() == Some(active_snap_id.as_str())
        && stream_id == daemon.stream_id.to_string();
    let status = if is_current {
        KnowledgeFreshnessStatus::Current
    } else {
        KnowledgeFreshnessStatus::Stale
    };
    Ok(KnowledgeIndexFreshness {
        status,
        active_generation_id: Some(gen_id),
        active_snapshot_id: Some(active_snap_id),
        latest_live_snapshot_id,
        watermark_stream_id: Some(stream_id),
        watermark_sequence: Some(i64_to_u64(seq_i64, "watermark_sequence")?),
    })
}

fn collect_snapshot_matches(
    conn: &Connection,
    project_str: &str,
    needle: &str,
    active_gen_id: Option<&str>,
    active_snap_id: Option<&str>,
    out: &mut Vec<KnowledgeSearchItem>,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT snapshot_id, source_kind, source_ref, state, content_digest, consistency, observed_at_ms
           FROM source_snapshots
          WHERE project_id = ?1 AND state = 'live'
          ORDER BY observed_at_ms DESC, snapshot_id ASC",
    )?;
    let rows = stmt
        .query_map([project_str], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, source_kind, source_ref, state, digest, consistency, observed_ms) in rows {
        if matches_needle(needle, &[&id, &source_ref, &digest]) {
            let method = match (active_gen_id, active_snap_id) {
                (Some(gid), Some(sid)) if sid == id => format!("index_generation:{gid}"),
                _ => format!("source_snapshot:{source_kind}"),
            };
            let provenance_ref = format!("source_snapshot:{id}:{source_ref}");
            out.push(KnowledgeSearchItem {
                entity_kind: KnowledgeEntityKind::SourceSnapshot,
                entity_id: id,
                reference: source_ref,
                state,
                digest: Some(digest),
                observed_at_ms: Some(TimestampMs::new(observed_ms)),
                provenance_kind: "source_snapshot".to_owned(),
                provenance_ref,
                consistency: Some(consistency),
                method: Some(method),
                access_scope: format!("project:{project_str}"),
            });
        }
    }
    Ok(())
}

fn collect_workspace_matches(
    conn: &Connection,
    project_str: &str,
    needle: &str,
    out: &mut Vec<KnowledgeSearchItem>,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT w.workspace_id, w.kind, w.root_path, w.state, w.active_snapshot_id, w.updated_at_ms,
                s.content_digest, s.consistency, s.state
           FROM workspaces w
           LEFT JOIN source_snapshots s ON s.snapshot_id = w.active_snapshot_id
          WHERE w.project_id = ?1
          ORDER BY w.updated_at_ms DESC, w.workspace_id ASC",
    )?;
    let rows = stmt
        .query_map([project_str], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (
        id,
        ws_kind,
        root_path,
        state,
        active_snap,
        updated_ms,
        snap_digest,
        snap_consistency,
        snap_state,
    ) in rows
    {
        if matches_needle(
            needle,
            &[&id, &root_path, active_snap.as_deref().unwrap_or("")],
        ) {
            let live_snap = snap_state.as_deref() == Some("live");
            let provenance_ref = match active_snap.as_deref() {
                Some(snap) => format!("workspace:{id}@snapshot:{snap}"),
                None => format!("workspace:{id}:{root_path}"),
            };
            out.push(KnowledgeSearchItem {
                entity_kind: KnowledgeEntityKind::Workspace,
                entity_id: id,
                reference: root_path,
                state,
                digest: if live_snap { snap_digest } else { None },
                observed_at_ms: Some(TimestampMs::new(updated_ms)),
                provenance_kind: "workspace".to_owned(),
                provenance_ref,
                consistency: if live_snap { snap_consistency } else { None },
                method: if live_snap {
                    Some(format!("workspace:{ws_kind}"))
                } else {
                    None
                },
                access_scope: format!("project:{project_str}"),
            });
        }
    }
    Ok(())
}

fn collect_discovery_matches(
    conn: &Connection,
    project_str: &str,
    needle: &str,
    out: &mut Vec<KnowledgeSearchItem>,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT r.discovery_receipt_id, r.decision, r.content_hash, r.created_at_ms
           FROM discovery_receipts r
           JOIN discovery_receipt_details d
             ON d.discovery_receipt_id = r.discovery_receipt_id
          WHERE d.project_id = ?1
          ORDER BY r.created_at_ms DESC, r.discovery_receipt_id ASC",
    )?;
    let rows = stmt
        .query_map([project_str], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, decision, hash, created_ms) in rows {
        if matches_needle(needle, &[&id, &decision, &hash]) {
            let provenance_ref = format!("discovery_receipt:{id}");
            out.push(KnowledgeSearchItem {
                entity_kind: KnowledgeEntityKind::DiscoveryReceipt,
                entity_id: id,
                reference: decision,
                state: "recorded".to_owned(),
                digest: Some(hash),
                observed_at_ms: Some(TimestampMs::new(created_ms)),
                provenance_kind: "discovery_receipt".to_owned(),
                provenance_ref,
                consistency: Some("recorded".to_owned()),
                method: Some("discovery_decision".to_owned()),
                access_scope: format!("project:{project_str}"),
            });
        }
    }
    Ok(())
}

fn collect_registry_matches(
    conn: &Connection,
    project_str: &str,
    needle: &str,
    out: &mut Vec<KnowledgeSearchItem>,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT entry_kind, scope_kind, scope_owner_key, entry_id, state
           FROM registry_entries
          WHERE (scope_kind = 'global' AND scope_owner_key = 'global')
             OR (scope_kind = 'project' AND scope_owner_key = ?1)
          ORDER BY entry_kind ASC, entry_id ASC",
    )?;
    let rows = stmt
        .query_map([project_str], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (entry_kind, scope_kind, owner_key, entry_id, state) in rows {
        let qualified = format!("{entry_kind}:{scope_kind}:{owner_key}:{entry_id}");
        if matches_needle(needle, &[&entry_kind, &entry_id, &qualified]) {
            let provenance_ref = format!("registry_entry:{qualified}");
            let access_scope = if scope_kind == "global" {
                "global".to_owned()
            } else {
                format!("{scope_kind}:{owner_key}")
            };
            // `registry_entries` ne porte ni empreinte, ni date d'observation, ni méthode d'analyse
            // propres (D009-02) : rester explicitement sans preuve individuelle.
            out.push(KnowledgeSearchItem {
                entity_kind: KnowledgeEntityKind::RegistryEntry,
                entity_id: qualified,
                reference: entry_id,
                state,
                digest: None,
                observed_at_ms: None,
                provenance_kind: "registry_entry".to_owned(),
                provenance_ref,
                consistency: None,
                method: None,
                access_scope,
            });
        }
    }
    Ok(())
}

fn matches_needle(needle: &str, fields: &[&str]) -> bool {
    if needle.is_empty() {
        return true;
    }
    fields.iter().any(|f| f.to_lowercase().contains(needle))
}

// ============================================================================
// Mapping SQL -> DTO
// ============================================================================

fn map_discovery_use_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<DiscoveryUseRecord, StoreError>> {
    let use_id: String = row.get(0)?;
    let discovery_receipt_id: String = row.get(1)?;
    let project_raw: String = row.get(2)?;
    let use_kind_raw: String = row.get(3)?;
    let predecessor_use_id: Option<String> = row.get(4)?;
    let action_raw: Option<String> = row.get(5)?;
    let target_kind: String = row.get(6)?;
    let target_id: String = row.get(7)?;
    let target_version: Option<String> = row.get(8)?;
    let target_digest: Option<String> = row.get(9)?;
    let before_raw: Option<String> = row.get(10)?;
    let after_raw: Option<String> = row.get(11)?;
    let receipt_raw: String = row.get(12)?;
    let recorded_ms: i64 = row.get(13)?;

    Ok((|| {
        Ok(DiscoveryUseRecord {
            use_id,
            discovery_receipt_id,
            project_id: project_raw.parse()?,
            use_kind: DiscoveryUseKind::parse(&use_kind_raw)?,
            predecessor_use_id,
            action_id: action_raw
                .as_deref()
                .map(str::parse::<ActionId>)
                .transpose()?,
            target_kind,
            target_id,
            target_version,
            target_digest,
            before_cursor: before_raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            after_cursor: after_raw.as_deref().map(serde_json::from_str).transpose()?,
            command_receipt_id: receipt_raw.parse()?,
            recorded_at_ms: TimestampMs::new(recorded_ms),
        })
    })())
}

fn map_index_generation_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<IndexGenerationRecord, StoreError>> {
    let generation_id: String = row.get(0)?;
    let project_raw: String = row.get(1)?;
    let snapshot_id: String = row.get(2)?;
    let index_db_relpath: String = row.get(3)?;
    let analyzer_raw: String = row.get(4)?;
    let watermark_stream_id: String = row.get(5)?;
    let watermark_seq_i64: i64 = row.get(6)?;
    let state_raw: String = row.get(7)?;
    let rev_i64: i64 = row.get(8)?;
    let created_ms: i64 = row.get(9)?;
    let activated_ms: Option<i64> = row.get(10)?;
    let updated_ms: i64 = row.get(11)?;
    let receipt_raw: Option<String> = row.get(12)?;

    Ok((|| {
        Ok(IndexGenerationRecord {
            generation_id,
            project_id: project_raw.parse()?,
            snapshot_id,
            index_db_relpath,
            analyzer_profile: serde_json::from_str(&analyzer_raw)?,
            watermark_stream_id,
            watermark_sequence: i64_to_u64(watermark_seq_i64, "watermark_sequence")?,
            state: IndexGenerationState::parse(&state_raw)?,
            revision: i64_to_rev(rev_i64)?,
            created_at_ms: TimestampMs::new(created_ms),
            activated_at_ms: activated_ms.map(TimestampMs::new),
            updated_at_ms: TimestampMs::new(updated_ms),
            command_receipt_id: receipt_raw
                .as_deref()
                .map(str::parse::<ReceiptId>)
                .transpose()?,
        })
    })())
}

fn map_dependency_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<DependencyEdgeRecord, StoreError>> {
    let dependency_id: String = row.get(0)?;
    let project_raw: String = row.get(1)?;
    let producer_raw: String = row.get(2)?;
    let consumer_raw: String = row.get(3)?;
    let expected_resource_ref: String = row.get(4)?;
    let condition_raw: String = row.get(5)?;
    let state_raw: String = row.get(6)?;
    let evidence_raw: Option<String> = row.get(7)?;
    let rev_i64: i64 = row.get(8)?;
    let created_ms: i64 = row.get(9)?;
    let updated_ms: i64 = row.get(10)?;

    Ok((|| {
        Ok(DependencyEdgeRecord {
            dependency_id,
            project_id: project_raw.parse()?,
            producer_mission_id: producer_raw.parse()?,
            consumer_mission_id: consumer_raw.parse()?,
            expected_resource_ref,
            condition: serde_json::from_str(&condition_raw)?,
            state: DependencyEdgeState::parse(&state_raw)?,
            satisfied_evidence_id: evidence_raw
                .as_deref()
                .map(str::parse::<EvidenceId>)
                .transpose()?,
            revision: i64_to_rev(rev_i64)?,
            created_at_ms: TimestampMs::new(created_ms),
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

fn map_snapshot_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<SourceSnapshotRecord, StoreError>> {
    let snapshot_id: String = row.get(0)?;
    let project_raw: String = row.get(1)?;
    let source_kind_raw: String = row.get(2)?;
    let source_ref: String = row.get(3)?;
    let content_digest: String = row.get(4)?;
    let generation_i64: i64 = row.get(5)?;
    let consistency_raw: String = row.get(6)?;
    let manifest_raw: Option<String> = row.get(7)?;
    let policy_rev_i64: i64 = row.get(8)?;
    let rev_i64: i64 = row.get(9)?;
    let observed_ms: i64 = row.get(10)?;
    let retained_ms: Option<i64> = row.get(11)?;
    let state_raw: String = row.get(12)?;

    Ok((|| {
        Ok(SourceSnapshotRecord {
            snapshot_id,
            project_id: project_raw.parse()?,
            source_kind: SourceSnapshotKind::parse(&source_kind_raw)?,
            source_ref,
            content_digest,
            generation: i64_to_u64(generation_i64, "generation")?,
            consistency: SourceSnapshotConsistency::parse(&consistency_raw)?,
            manifest_object_hash: manifest_raw
                .as_deref()
                .map(str::parse::<Sha256Digest>)
                .transpose()?,
            policy_revision: i64_to_rev(policy_rev_i64)?,
            revision: i64_to_rev(rev_i64)?,
            observed_at_ms: TimestampMs::new(observed_ms),
            retained_until_ms: retained_ms.map(TimestampMs::new),
            state: SourceSnapshotState::parse(&state_raw)?,
        })
    })())
}

fn map_workspace_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<WorkspaceRecord, StoreError>> {
    let workspace_id: String = row.get(0)?;
    let project_raw: String = row.get(1)?;
    let kind_raw: String = row.get(2)?;
    let worktree_id: Option<String> = row.get(3)?;
    let root_path: String = row.get(4)?;
    let active_snapshot_id: Option<String> = row.get(5)?;
    let state_raw: String = row.get(6)?;
    let rev_i64: i64 = row.get(7)?;
    let created_ms: i64 = row.get(8)?;
    let updated_ms: i64 = row.get(9)?;

    Ok((|| {
        Ok(WorkspaceRecord {
            workspace_id,
            project_id: project_raw.parse()?,
            kind: WorkspaceKind::parse(&kind_raw)?,
            worktree_id,
            root_path,
            active_snapshot_id,
            state: WorkspaceState::parse(&state_raw)?,
            revision: i64_to_rev(rev_i64)?,
            created_at_ms: TimestampMs::new(created_ms),
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

// ============================================================================
// Détection de cycle, gardes, idempotence et pagination
// ============================================================================

fn creates_dependency_cycle_tx(
    tx: &Transaction<'_>,
    project_id: ProjectId,
    producer: MissionId,
    consumer: MissionId,
    exclude_dependency_id: &str,
) -> Result<bool, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT producer_mission_id, consumer_mission_id
           FROM dependency_edges
          WHERE project_id = ?1
            AND dependency_id != ?2
            AND state IN ('pending', 'blocked')",
    )?;
    let edges = stmt
        .query_map(
            params![project_id.to_string(), exclude_dependency_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let target = producer.to_string();
    let start = consumer.to_string();
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start.clone());
    queue.push_back(start);

    while let Some(curr) = queue.pop_front() {
        for (edge_prod, edge_cons) in &edges {
            if edge_prod == &curr {
                if edge_cons == &target {
                    return Ok(true);
                }
                if visited.insert(edge_cons.clone()) {
                    queue.push_back(edge_cons.clone());
                }
            }
        }
    }
    Ok(false)
}

fn ensure_project_exists_tx(tx: &Transaction<'_>, project_id: ProjectId) -> Result<(), StoreError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
        [project_id.to_string()],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(StoreError::NotFound("projet".to_owned()));
    }
    Ok(())
}

fn ensure_mission_in_project_tx(
    tx: &Transaction<'_>,
    mission_id: MissionId,
    project_id: ProjectId,
) -> Result<(), StoreError> {
    let found_project: Option<String> = tx
        .query_row(
            "SELECT project_id FROM missions WHERE mission_id = ?1",
            [mission_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    match found_project {
        Some(proj) if proj == project_id.to_string() => Ok(()),
        _ => Err(StoreError::NotFound("mission du projet".to_owned())),
    }
}

fn validate_attach_discovery_request(
    req: &AttachDiscoveryReceiptRequest,
) -> Result<(), StoreError> {
    validate_non_empty(&req.use_id, "use_id")?;
    validate_non_empty(&req.discovery_receipt_id, "discovery_receipt_id")?;
    validate_non_empty(&req.target_kind, "target_kind")?;
    validate_non_empty(&req.target_id, "target_id")?;
    if let Some(before) = &req.before_cursor {
        ensure_json_object(before, "before_cursor")?;
    }
    if let Some(after) = &req.after_cursor {
        ensure_json_object(after, "after_cursor")?;
    }
    Ok(())
}

fn validate_rebuild_index_request(req: &RebuildIndexRequest) -> Result<(), StoreError> {
    validate_non_empty(&req.snapshot_id, "snapshot_id")?;
    validate_non_empty(&req.source_ref, "source_ref")?;
    validate_non_empty(&req.content_digest, "content_digest")?;
    validate_non_empty(&req.generation_id, "generation_id")?;
    validate_non_empty(&req.index_db_relpath, "index_db_relpath")?;
    if req.source_generation == 0 {
        return Err(invalid_arg("source_generation doit être >= 1"));
    }
    ensure_json_object(&req.analyzer_profile, "analyzer_profile")?;
    if let Some(ws_id) = &req.workspace_id {
        validate_non_empty(ws_id, "workspace_id")?;
    }
    Ok(())
}

fn check_replay_tx(
    tx: &Transaction<'_>,
    cmd: &KnowledgeCommandContext,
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
    cmd: &KnowledgeCommandContext,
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
            aggregate_uuid(aggregate_id).to_string(),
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
    reason = "Écriture atomique du reçu CommandReceipt avec un seul événement"
)]
fn record_receipt_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &KnowledgeCommandContext,
    receipt_id: ReceiptId,
    command_type: &str,
    digest: Sha256Digest,
    aggregate_id: &str,
    new_revision: Revision,
    event_seq: Option<i64>,
    result_ref: Option<String>,
) -> Result<(), StoreError> {
    record_receipt_range_tx(
        tx,
        config,
        now,
        cmd,
        receipt_id,
        command_type,
        digest,
        aggregate_id,
        new_revision,
        event_seq,
        event_seq,
        result_ref,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique du reçu CommandReceipt canonique compatible inspect_command_receipt"
)]
fn record_receipt_range_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &KnowledgeCommandContext,
    receipt_id: ReceiptId,
    command_type: &str,
    digest: Sha256Digest,
    aggregate_id: &str,
    new_revision: Revision,
    first_seq: Option<i64>,
    last_seq: Option<i64>,
    result_ref: Option<String>,
) -> Result<(), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let cursor_seq = if let Some(seq) = last_seq {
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
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'completed', 'full', ?9, ?10, ?11, ?12, ?13)",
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
            first_seq,
            last_seq,
            now.as_i64(),
        ],
    )?;
    Ok(())
}

fn aggregate_uuid(aggregate_id: &str) -> Uuid {
    crate::events::deterministic_aggregate_uuid(aggregate_id)
}

fn next_event_aggregate_revision_tx(
    tx: &Transaction<'_>,
    aggregate_type: &str,
    aggregate_id: &str,
) -> Result<Revision, StoreError> {
    let canonical_agg_id = aggregate_uuid(aggregate_id).to_string();
    let max_rev: i64 = tx.query_row(
        "SELECT COALESCE(MAX(aggregate_revision), 0)
           FROM events
          WHERE aggregate_type = ?1 AND aggregate_id = ?2",
        params![aggregate_type, canonical_agg_id],
        |row| row.get(0),
    )?;
    Ok(i64_to_rev(max_rev)?.next())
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

fn ensure_json_object(value: &Value, field: &str) -> Result<(), StoreError> {
    if !value.is_object() {
        return Err(invalid_arg(format!(
            "le champ '{field}' doit être un objet JSON"
        )));
    }
    Ok(())
}

fn parse_limit(limit: Option<u32>) -> Result<usize, StoreError> {
    let effective = limit.unwrap_or(DEFAULT_KNOWLEDGE_PAGE_SIZE);
    if !(1..=MAX_KNOWLEDGE_PAGE_SIZE).contains(&effective) {
        return Err(invalid_arg(format!(
            "limit '{effective}' hors borne [1..={MAX_KNOWLEDGE_PAGE_SIZE}]"
        )));
    }
    usize::try_from(effective).map_err(|_| invalid_arg("limit invalide"))
}

fn parse_cursor(cursor: Option<&str>) -> Result<usize, StoreError> {
    let Some(raw) = cursor else {
        return Ok(0);
    };
    if raw.is_empty() || raw.len() > 512 {
        return Err(invalid_arg("curseur opaque hors taille [1..=512]"));
    }
    let Some(digits) = raw.strip_prefix("p_") else {
        return Err(invalid_arg("curseur opaque mal formé"));
    };
    digits
        .parse::<usize>()
        .map_err(|_| invalid_arg("curseur opaque mal formé"))
}

fn paginate_vec<T>(items: Vec<T>, limit: usize, offset: usize) -> (Vec<T>, Option<String>) {
    let total = items.len();
    let page: Vec<T> = items.into_iter().skip(offset).take(limit).collect();
    let next_offset = offset.saturating_add(page.len());
    let next_cursor = (next_offset < total).then(|| format!("p_{next_offset}"));
    (page, next_cursor)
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

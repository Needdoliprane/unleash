// SPDX-License-Identifier: Apache-2.0
//! Persistance F007 du Studio Skills & Rôles (`registry_entries`, `registry_drafts`,
//! `registry_versions`, `registry_aliases`, `registry_bindings`, `evaluation_reports`).
//!
//! Couvre les 22 opérations :
//! - Commandes Rôles (6) : `CreateRoleDraft`, `SaveRoleDraft`, `ValidateRole`,
//!   `PublishRoleVersion`, `DeprecateRoleVersion`, `RevokeRoleVersion`.
//! - Commandes Skills (7) : `CreateSkillDraft`, `SaveSkillDraft`, `ValidateSkill`,
//!   `PublishSkillVersion`, `DeprecateSkillVersion`, `RevokeSkillVersion`,
//!   `RequestSkillEvaluation`.
//! - Lectures (9) : `GetRoleDraft`, `GetRoleVersion`, `SearchRoles`, `GetSkillDraft`,
//!   `GetSkillVersion`, `SearchSkills`, `GetEvaluationReport`, `GetVersionDiff`,
//!   `ListVersionUsages`.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, DiscoveryReceiptId, DraftId, ProjectId, RequestId,
    Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::dto::RoleModelPolicyProjection;
use unleash_protocol::{CommandReceipt, ReasonCode, ReceiptState, Sensitivity, canonical_sha256};
use uuid::Uuid;

use crate::commands::read_daemon_state_conn;
use crate::config::{StoreConfig, WriteCriticality};
use crate::conversations::{
    StagedCasObject, TxCommandMeta, bounded_limit, check_command_replay_conn,
    check_command_replay_tx, commit_event_and_receipt_tx, compute_next_offset,
    compute_request_command_digest, escape_like, parse_uuid, publish_staged_cas_tx,
    release_staged_pin, require_active_principal_tx, stage_cas_bytes,
};
use crate::objects::read_verified_object_bytes_conn;
use crate::{SnapshotProjection, StoreError, UnleashStore};

const DEFAULT_PAGE_LIMIT: u32 = 50;
const MAX_PAGE_LIMIT: u32 = 200;

/// Catégorie d'entrée gérée par le Studio (`role` ou `skill`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioEntryKind {
    /// Rôle composé (`entry_kind = 'role'`).
    Role,
    /// Compétence réutilisable (`entry_kind = 'skill'`).
    Skill,
}

impl StudioEntryKind {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Role => "role",
            Self::Skill => "skill",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "role" => Ok(Self::Role),
            "skill" => Ok(Self::Skill),
            other => Err(StoreError::InvariantViolation(format!(
                "entry_kind Studio inattendu : '{other}'"
            ))),
        }
    }
}

/// Portée qualifiée d'une entrée de registre (`global`, `project`, `repository`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryScopeKind {
    /// Portée globale (`scope_owner_key = "global"`).
    Global,
    /// Portée propre à un projet.
    Project,
    /// Portée propre à un dépôt.
    Repository,
}

impl RegistryScopeKind {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Repository => "repository",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "global" => Ok(Self::Global),
            "project" => Ok(Self::Project),
            "repository" => Ok(Self::Repository),
            other => Err(StoreError::InvariantViolation(format!(
                "scope_kind de registre inconnu : '{other}'"
            ))),
        }
    }
}

/// État de publication d'une version immuable (`registry_versions.publication_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationState {
    /// Publiée et utilisable pour de nouvelles liaisons.
    Published,
    /// Dépréciée (jamais substituée silencieusement par `latest`).
    Deprecated,
    /// Révoquée définitivement (nouveaux démarrages interdits, jamais substituée par `latest`).
    Revoked,
}

impl PublicationState {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Deprecated => "deprecated",
            Self::Revoked => "revoked",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "published" => Ok(Self::Published),
            "deprecated" => Ok(Self::Deprecated),
            "revoked" => Ok(Self::Revoked),
            other => Err(StoreError::InvariantViolation(format!(
                "publication_state inconnu : '{other}'"
            ))),
        }
    }
}

/// Contenu complet d'un bundle de rôle ou de skill conservé en CAS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryBundleDocument {
    /// Titre affichable.
    pub title: String,
    /// Instructions Markdown du rôle ou de la skill.
    pub instructions_markdown: String,
    /// Contrat structuré (entrées, sorties, règles).
    pub contract: Value,
    /// Permissions demandées (contrôlées contre l'élargissement à la publication).
    pub permissions: Vec<String>,
    /// Dépendances exactes vers d'autres `registry_version_id` (aucun téléchargement implicite).
    pub dependencies: Vec<String>,
    /// Métadonnées structurées (licence, tags, provenance).
    pub metadata: Value,
}

/// Diagnostic de validation structurelle/contractuelle F007.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryValidationDiagnostic {
    /// Code machine du diagnostic.
    pub code: String,
    /// Champ concerné.
    pub path: String,
    /// Sévérité (`error` ou `warning`).
    pub severity: String,
    /// Message explicatif.
    pub message: String,
    /// Dépendance éventuellement impliquée.
    pub dependency_ref: Option<String>,
}

/// Requête de création de brouillon (`CreateRoleDraft` / `CreateSkillDraft`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRegistryDraftRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Identifiant optionnel du brouillon.
    pub draft_id: Option<DraftId>,
    /// Projet associé pour l'événement journalisé éventuel.
    pub project_id: Option<ProjectId>,
    /// Portée qualifiée (`global`, `project`, `repository`).
    pub scope_kind: RegistryScopeKind,
    /// Clé propriétaire de portée (`"global"` si globale).
    pub scope_owner_key: String,
    /// Identifiant logique de l'entrée (ex: `role.repository.developer` ou `skill.csv.reconcile`).
    pub entry_id: String,
    /// Document de travail initial (peut être incomplet/invalide ; jamais publié implicitement).
    pub document: RegistryBundleDocument,
}

/// Requête de sauvegarde de brouillon (`SaveRoleDraft` / `SaveSkillDraft`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveRegistryDraftRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Brouillon ciblé.
    pub draft_id: DraftId,
    /// Révision attendue pour contrôle optimiste.
    pub expected_revision: Revision,
    /// Nouveau contenu complet (conserve les brouillons invalides, invalide la validation périmée).
    pub document: RegistryBundleDocument,
}

/// Requête de validation (`ValidateRole` / `ValidateSkill`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateRegistryDraftRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Brouillon exact à valider.
    pub draft_id: DraftId,
    /// Révision attendue du brouillon.
    pub expected_revision: Revision,
}

/// Requête de publication immuable (`PublishRoleVersion` / `PublishSkillVersion`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishRegistryVersionRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Brouillon exact source de la publication.
    pub draft_id: DraftId,
    /// Révision exacte du brouillon attendue.
    pub expected_draft_revision: Revision,
    /// Empreinte exacte attendue du contenu du brouillon.
    pub expected_content_hash: Sha256Digest,
    /// Version numérique précédente attendue (`0` pour une première publication).
    pub expected_previous_version: u64,
    /// Principal actif auteur de la version publiée.
    pub author_principal_id: String,
    /// Reçu de découverte F009 préalable obligatoire.
    pub discovery_receipt_id: DiscoveryReceiptId,
    /// Rapport d'évaluation/validation applicable (`result = 'passed'`).
    pub evaluation_report_id: Uuid,
    /// Vrai seulement si un mandat explicite autorise l'élargissement de permissions.
    #[serde(default)]
    pub allow_permission_expansion: bool,
}

/// Requête de dépréciation ou révocation (`DeprecateRoleVersion`, `RevokeRoleVersion`,
/// `DeprecateSkillVersion`, `RevokeSkillVersion`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeVersionStateRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Identifiant exact de la version publiée.
    pub registry_version_id: String,
    /// Justification partageable.
    pub reason: String,
}

/// Requête d'évaluation explicite de skill (`RequestSkillEvaluation`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestSkillEvaluationRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Brouillon de skill à évaluer (mutuellement exclusif avec `registry_version_id`).
    pub draft_id: Option<DraftId>,
    /// Version publiée de skill à évaluer (mutuellement exclusif avec `draft_id`).
    pub registry_version_id: Option<String>,
    /// Contrôles exigés (`structural`, `fixtures`, `business_metrics`, ...).
    pub required_checks: Vec<String>,
    /// Politique de juge déclarée (ex: `deterministic_fixtures` ou `bounded_human_review`).
    pub judge_policy: String,
    /// Corpus / fixtures déclarés.
    pub fixtures: Value,
    /// Mesures métier déclarées ou observées.
    pub business_metrics: Value,
    /// Jugement attribué éventuel.
    pub judgment: Value,
    /// Résultat synthétique (`requested`, `passed`, `failed`).
    pub result: String,
}

/// Enregistrement de brouillon (`registry_drafts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryDraftRecord {
    /// Identifiant durable du brouillon.
    pub draft_id: DraftId,
    /// Nature (`role` ou `skill`).
    pub entry_kind: StudioEntryKind,
    /// Portée qualifiée.
    pub scope_kind: RegistryScopeKind,
    /// Clé propriétaire de portée.
    pub scope_owner_key: String,
    /// Identifiant logique dans la portée.
    pub entry_id: String,
    /// Empreinte `SHA-256` du document CAS.
    pub content_hash: Sha256Digest,
    /// Dernier rapport de validation attaché (invalidé à chaque sauvegarde).
    pub validation_report_id: Option<Uuid>,
    /// Révision courante.
    pub revision: Revision,
}

/// Vue détaillée d'un brouillon (`GetRoleDraft` / `GetSkillDraft`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryDraftDetail {
    /// Métadonnées persistées.
    pub draft: RegistryDraftRecord,
    /// Document complet lu depuis le CAS.
    pub document: RegistryBundleDocument,
}

/// Résultat durable de `Create*Draft` / `Save*Draft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryDraftResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Brouillon résultant.
    pub draft: RegistryDraftRecord,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Enregistrement immuable d'une version publiée (`registry_versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryVersionRecord {
    /// Identifiant durable unique de la version.
    pub registry_version_id: String,
    /// Nature (`role` ou `skill`).
    pub entry_kind: StudioEntryKind,
    /// Portée qualifiée.
    pub scope_kind: RegistryScopeKind,
    /// Clé propriétaire de portée.
    pub scope_owner_key: String,
    /// Identifiant logique.
    pub entry_id: String,
    /// Numéro de version monotone (`>= 1`).
    pub version: u64,
    /// Version de schéma du bundle.
    pub schema_version: u32,
    /// Empreinte `SHA-256` immuable du bundle CAS.
    pub content_hash: Sha256Digest,
    /// État de publication (`published`, `deprecated`, `revoked`).
    pub publication_state: PublicationState,
    /// Principal auteur.
    pub author_principal_id: String,
    /// Reçu de découverte F009 lié.
    pub discovery_receipt_id: DiscoveryReceiptId,
    /// Rapport d'évaluation lié.
    pub evaluation_report_id: Uuid,
    /// Horodatage de publication (ms UTC).
    pub published_at_ms: TimestampMs,
}

/// Vue complète d'une version publiée (`GetRoleVersion` / `GetSkillVersion`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryVersionDetail {
    /// Métadonnées immuables de la version.
    pub version: RegistryVersionRecord,
    /// Contenu complet du bundle lu depuis le CAS.
    pub document: RegistryBundleDocument,
}

/// Résultat durable de publication/dépréciation/révocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryVersionResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Version résultante.
    pub version: RegistryVersionRecord,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Rapport d'évaluation/validation persisté (`evaluation_reports`) avec séparation stricte des volets F007.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationReportRecord {
    /// Identifiant unique du rapport.
    pub evaluation_report_id: Uuid,
    /// Nature du sujet (`role_draft`, `skill_draft`, `skill_evaluation`).
    pub subject_kind: String,
    /// Identifiant du sujet évalué.
    pub subject_id: String,
    /// Liste des contrôles exigés.
    pub required_checks: Vec<String>,
    /// Politique de juge appliquée.
    pub judge_policy: String,
    /// Résultat synthétique (`passed`, `failed`, `requested`).
    pub result: String,
    /// Empreinte `SHA-256` du document CAS.
    pub content_hash: Sha256Digest,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Volet validation structurelle et contractuelle.
    pub structural_validation: Value,
    /// Volet fixtures / corpus.
    pub fixtures: Value,
    /// Volet mesures métier.
    pub business_metrics: Value,
    /// Volet jugement attribué (distinct des faits observables).
    pub judgment: Value,
}

/// Résultat durable de `ValidateRole`, `ValidateSkill` ou `RequestSkillEvaluation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationReportResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Rapport persisté.
    pub report: EvaluationReportRecord,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Requête de lecture exacte `GetRoleVersion` / `GetSkillVersion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetRegistryVersionQuery {
    /// Identifiant exact de la version (aucun repli silencieux vers `latest`).
    pub registry_version_id: String,
    /// Si vrai, refuse une version `revoked` par `DEFINITION_REVOKED`.
    #[serde(default)]
    pub reject_if_revoked: bool,
    /// Si vrai, refuse une version `deprecated` par `CONTRACT_REJECTED`.
    #[serde(default)]
    pub reject_if_deprecated: bool,
}

/// Requête de recherche lecture seule (`SearchRoles` / `SearchSkills`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchRegistryQuery {
    /// Terme de recherche optionnel (vide = liste complète dans le scope).
    pub term: Option<String>,
    /// Filtre optionnel par portée.
    pub scope_kind: Option<RegistryScopeKind>,
    /// Filtre optionnel par clé propriétaire de portée.
    pub scope_owner_key: Option<String>,
    /// Inclut les versions dépréciées si vrai (exclues par défaut).
    #[serde(default)]
    pub include_deprecated: bool,
    /// Inclut les versions révoquées si vrai (exclues par défaut).
    #[serde(default)]
    pub include_revoked: bool,
    /// Nombre maximal de candidats.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Candidat retourné par `SearchRoles` ou `SearchSkills` (sans écriture de requête discovery).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrySearchCandidate {
    /// Version exacte candidate.
    pub version: RegistryVersionRecord,
    /// Raison de classement (ex: `exact_scope_repository`, `project_scope`, `global_scope`).
    pub ranking_reason: String,
}

/// Résultat paginé de `SearchRoles` / `SearchSkills`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrySearchPage {
    /// Candidats qualifiés trouvés.
    pub candidates: Vec<RegistrySearchCandidate>,
    /// Couverture observée (`complete` ou `partial`).
    pub coverage: String,
    /// Fraîcheur du snapshot de recherche (`current_snapshot`).
    pub freshness: String,
    /// Ordre canonique de résolution des portées (`["repository", "project", "global"]`).
    pub resolution_order: Vec<String>,
    /// Nombre total de candidats correspondants.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

/// Différence observée sur une composante du bundle (`GetVersionDiff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleComponentDiff {
    /// Nom de la composante (`instructions_markdown`, `contract`, `permissions`, `dependencies`, `metadata`).
    pub component: String,
    /// Vrai si identique entre les deux versions.
    pub equal: bool,
    /// Empreinte de la composante gauche.
    pub left_digest: Sha256Digest,
    /// Empreinte de la composante droite.
    pub right_digest: Sha256Digest,
}

/// Résultat complet de `GetVersionDiff` (compare toutes les composantes du bundle, pas seulement Markdown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionDiffReport {
    /// Nature comparée (`role` ou `skill`).
    pub entry_kind: StudioEntryKind,
    /// Identifiant de la version gauche.
    pub left_version_id: String,
    /// Identifiant de la version droite.
    pub right_version_id: String,
    /// Vrai si les deux bundles ont le même `content_hash`.
    pub identical: bool,
    /// Différences détaillées par composante du bundle.
    pub component_diffs: Vec<BundleComponentDiff>,
    /// Permissions ajoutées dans la version droite.
    pub added_permissions: Vec<String>,
    /// Permissions retirées dans la version droite.
    pub removed_permissions: Vec<String>,
    /// Dépendances ajoutées dans la version droite.
    pub added_dependencies: Vec<String>,
    /// Dépendances retirées dans la version droite.
    pub removed_dependencies: Vec<String>,
}

/// Usage observé d'une version exacte (`ListVersionUsages`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionUsageEntry {
    /// Nature de l'usage (`alias`, `effective_bundle`, `mission_assignment`, `invocation`, `registry_binding`).
    pub usage_kind: String,
    /// Identifiant de l'entité utilisatrice.
    pub owner_id: String,
    /// Run associé éventuel.
    pub run_id: Option<String>,
    /// Slot associé éventuel.
    pub slot_id: Option<String>,
    /// État observé.
    pub state: String,
}

/// Résultat paginé de `ListVersionUsages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionUsagesPage {
    /// Version exacte inspectée.
    pub registry_version_id: String,
    /// État de publication courant de cette version.
    pub publication_state: PublicationState,
    /// Usages recensés dans le snapshot.
    pub usages: Vec<VersionUsageEntry>,
    /// Nombre total d'usages.
    pub total: u64,
}

impl UnleashStore {
    /// Crée un brouillon de rôle (`CreateRoleDraft`).
    ///
    /// # Errors
    /// Refuse une portée invalide, un identifiant vide ou une lignée/idempotence invalide.
    pub fn create_role_draft(
        &self,
        req: CreateRegistryDraftRequest,
    ) -> Result<RegistryDraftResult, StoreError> {
        self.create_studio_draft(
            StudioEntryKind::Role,
            "CreateRoleDraft",
            "RoleDraftCreated",
            req,
        )
    }

    /// Sauvegarde un brouillon de rôle sous contrôle optimiste (`SaveRoleDraft`).
    ///
    /// # Errors
    /// Refuse un brouillon introuvable, d'une autre catégorie, ou une révision divergente.
    pub fn save_role_draft(
        &self,
        req: SaveRegistryDraftRequest,
    ) -> Result<RegistryDraftResult, StoreError> {
        self.save_studio_draft(
            StudioEntryKind::Role,
            "SaveRoleDraft",
            "RoleDraftSaved",
            req,
        )
    }

    /// Valide un brouillon de rôle et produit un `evaluation_reports` (`ValidateRole`).
    ///
    /// # Errors
    /// Refuse un brouillon introuvable ou une révision divergente.
    pub fn validate_role(
        &self,
        req: ValidateRegistryDraftRequest,
    ) -> Result<EvaluationReportResult, StoreError> {
        self.validate_studio_draft(StudioEntryKind::Role, "ValidateRole", "RoleValidated", req)
    }

    /// Publie une version immuable de rôle (`PublishRoleVersion`).
    ///
    /// # Errors
    /// Refuse un reçu discovery absent, une validation absente/échouée, une dépendance manquante
    /// ou révoquée, un élargissement de permissions non autorisé (`PERMISSION_EXPANSION_DENIED`),
    /// ou un conflit de version (`RevisionConflict`).
    pub fn publish_role_version(
        &self,
        req: PublishRegistryVersionRequest,
    ) -> Result<RegistryVersionResult, StoreError> {
        self.publish_studio_version(
            StudioEntryKind::Role,
            "PublishRoleVersion",
            "RoleVersionPublished",
            req,
        )
    }

    /// Déprécie une version publiée de rôle sans repli silencieux vers `latest` (`DeprecateRoleVersion`).
    ///
    /// # Errors
    /// Refuse un motif vide, une version introuvable ou déjà révoquée (`DEFINITION_REVOKED`).
    pub fn deprecate_role_version(
        &self,
        req: ChangeVersionStateRequest,
    ) -> Result<RegistryVersionResult, StoreError> {
        self.change_studio_version_state(
            StudioEntryKind::Role,
            PublicationState::Deprecated,
            "DeprecateRoleVersion",
            "RoleVersionDeprecated",
            req,
        )
    }

    /// Révoque définitivement une version de rôle sans repli silencieux vers `latest` (`RevokeRoleVersion`).
    ///
    /// # Errors
    /// Refuse un motif vide, une version introuvable ou déjà révoquée (`TERMINAL_IMMUTABLE`).
    pub fn revoke_role_version(
        &self,
        req: ChangeVersionStateRequest,
    ) -> Result<RegistryVersionResult, StoreError> {
        self.change_studio_version_state(
            StudioEntryKind::Role,
            PublicationState::Revoked,
            "RevokeRoleVersion",
            "RoleVersionRevoked",
            req,
        )
    }

    /// Crée un brouillon de skill (`CreateSkillDraft`).
    ///
    /// # Errors
    /// Refuse une portée invalide, un identifiant vide ou une lignée/idempotence invalide.
    pub fn create_skill_draft(
        &self,
        req: CreateRegistryDraftRequest,
    ) -> Result<RegistryDraftResult, StoreError> {
        self.create_studio_draft(
            StudioEntryKind::Skill,
            "CreateSkillDraft",
            "SkillDraftCreated",
            req,
        )
    }

    /// Sauvegarde un brouillon de skill sous contrôle optimiste (`SaveSkillDraft`).
    ///
    /// # Errors
    /// Refuse un brouillon introuvable, d'une autre catégorie, ou une révision divergente.
    pub fn save_skill_draft(
        &self,
        req: SaveRegistryDraftRequest,
    ) -> Result<RegistryDraftResult, StoreError> {
        self.save_studio_draft(
            StudioEntryKind::Skill,
            "SaveSkillDraft",
            "SkillDraftSaved",
            req,
        )
    }

    /// Valide un brouillon de skill et produit un `evaluation_reports` (`ValidateSkill`).
    ///
    /// # Errors
    /// Refuse un brouillon introuvable ou une révision divergente.
    pub fn validate_skill(
        &self,
        req: ValidateRegistryDraftRequest,
    ) -> Result<EvaluationReportResult, StoreError> {
        self.validate_studio_draft(
            StudioEntryKind::Skill,
            "ValidateSkill",
            "SkillValidated",
            req,
        )
    }

    /// Publie une version immuable de skill (`PublishSkillVersion`).
    ///
    /// # Errors
    /// Refuse un reçu discovery absent, une validation absente/échouée, une dépendance manquante
    /// ou révoquée, un élargissement de permissions non autorisé (`PERMISSION_EXPANSION_DENIED`),
    /// ou un conflit de version (`RevisionConflict`).
    pub fn publish_skill_version(
        &self,
        req: PublishRegistryVersionRequest,
    ) -> Result<RegistryVersionResult, StoreError> {
        self.publish_studio_version(
            StudioEntryKind::Skill,
            "PublishSkillVersion",
            "SkillVersionPublished",
            req,
        )
    }

    /// Déprécie une version publiée de skill sans repli silencieux vers `latest` (`DeprecateSkillVersion`).
    ///
    /// # Errors
    /// Refuse un motif vide, une version introuvable ou déjà révoquée (`DEFINITION_REVOKED`).
    pub fn deprecate_skill_version(
        &self,
        req: ChangeVersionStateRequest,
    ) -> Result<RegistryVersionResult, StoreError> {
        self.change_studio_version_state(
            StudioEntryKind::Skill,
            PublicationState::Deprecated,
            "DeprecateSkillVersion",
            "SkillVersionDeprecated",
            req,
        )
    }

    /// Révoque définitivement une version de skill sans repli silencieux vers `latest` (`RevokeSkillVersion`).
    ///
    /// # Errors
    /// Refuse un motif vide, une version introuvable ou déjà révoquée (`TERMINAL_IMMUTABLE`).
    pub fn revoke_skill_version(
        &self,
        req: ChangeVersionStateRequest,
    ) -> Result<RegistryVersionResult, StoreError> {
        self.change_studio_version_state(
            StudioEntryKind::Skill,
            PublicationState::Revoked,
            "RevokeSkillVersion",
            "SkillVersionRevoked",
            req,
        )
    }

    /// Enregistre une demande/rapport d'évaluation de skill (`RequestSkillEvaluation`).
    ///
    /// # Errors
    /// Refuse une cible absente ou ambiguë, des contrôles vides ou une lignée/idempotence invalide.
    #[expect(
        clippy::too_many_lines,
        reason = "Orchestration complète CAS + transaction writer pour RequestSkillEvaluation"
    )]
    pub fn request_skill_evaluation(
        &self,
        req: RequestSkillEvaluationRequest,
    ) -> Result<EvaluationReportResult, StoreError> {
        if req.draft_id.is_some() == req.registry_version_id.is_some()
            || req.required_checks.is_empty()
            || req.judge_policy.trim().is_empty()
            || !matches!(req.result.as_str(), "requested" | "passed" | "failed")
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "RequestSkillEvaluation exige exactement draft_id ou registry_version_id, required_checks non vide, judge_policy et result valide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("RequestSkillEvaluation", &req)?;
        if let Some(replayed) = self.try_replay_evaluation_report(
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        let subject_id = self.read_snapshot(|conn, _| {
            if let Some(did) = req.draft_id {
                let d = read_draft_record_conn(conn, did, StudioEntryKind::Skill)?;
                Ok(d.draft_id.to_string())
            } else if let Some(ref vid) = req.registry_version_id {
                let v = read_version_record_conn(conn, vid, Some(StudioEntryKind::Skill))?;
                Ok(v.registry_version_id)
            } else {
                Err(StoreError::InvalidArgument {
                    reason: None,
                    message: "cible manquante".to_owned(),
                })
            }
        })?;

        let eval_id = self.config().id_generator.new_uuid();
        let report_doc = json!({
            "schema_version": 1,
            "evaluation_report_id": eval_id,
            "subject_kind": "skill_evaluation",
            "subject_id": subject_id,
            "required_checks": req.required_checks,
            "judge_policy": req.judge_policy,
            "result": req.result,
            "structural_validation": { "checked": true },
            "fixtures": req.fixtures,
            "business_metrics": req.business_metrics,
            "judgment": req.judgment,
        });
        let report_bytes = unleash_protocol::canonicalize_to_vec(&report_doc)?;
        let staged = stage_cas_bytes(
            self,
            &report_bytes,
            "application/json",
            "evaluation_report",
            &eval_id.to_string(),
            "content_hash",
        )?;

        let config = self.config().clone();
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            if let Some(receipt) = check_command_replay_tx(
                tx,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                command_digest,
            )? {
                let rep_id = parse_evaluation_ref(receipt.result_ref.as_deref())?;
                let report = read_evaluation_report_conn(tx, &config, rep_id)?;
                return Ok(EvaluationReportResult {
                    receipt,
                    report,
                    replayed: true,
                });
            }

            let content_hash = publish_staged_cas_tx(tx, &config, now_ms, &staged_tx)?;
            let committed = commit_event_and_receipt_tx(
                tx,
                &config,
                now_ms,
                command_digest,
                TxCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    authority_generation: req.authority_generation,
                    command_type: "RequestSkillEvaluation",
                    aggregate_type: "evaluation_report",
                    aggregate_id: eval_id,
                    project_id: req.project_id,
                    new_revision: Revision::new(1),
                    event_type: "SkillEvaluationRequested",
                    event_payload: json!({
                        "evaluation_report_id": eval_id,
                        "subject_id": subject_id,
                        "result": req.result,
                        "content_hash": content_hash.as_prefixed_str(),
                    }),
                    sensitivity: Sensitivity::Project,
                    receipt_state: ReceiptState::Completed,
                    result_ref: Some(format!("evaluation-report:{eval_id}")),
                },
            )?;

            tx.execute(
                "INSERT INTO evaluation_reports(
                    evaluation_report_id, subject_kind, subject_id, required_checks,
                    judge_policy, result, content_hash, created_at_ms
                 ) VALUES(?1, 'skill_evaluation', ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    eval_id.to_string(),
                    subject_id,
                    serde_json::to_string(&req.required_checks)?,
                    req.judge_policy,
                    req.result,
                    content_hash.as_prefixed_str(),
                    now_ms.as_i64(),
                ],
            )?;

            let report = read_evaluation_report_conn(tx, &config, eval_id)?;
            Ok(EvaluationReportResult {
                receipt: committed.receipt,
                report,
                replayed: false,
            })
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    /// Lit un brouillon de rôle exact (`GetRoleDraft`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absent ou n'est pas un rôle.
    pub fn get_role_draft(
        &self,
        draft_id: DraftId,
    ) -> Result<SnapshotProjection<RegistryDraftDetail>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            read_draft_detail_conn(conn, &config, draft_id, StudioEntryKind::Role)
        })
    }

    /// Lit une version exacte de rôle sans jamais replier vers `latest` (`GetRoleVersion`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absente, `DEFINITION_REVOKED` si révoquée avec
    /// `reject_if_revoked = true`, ou `CONTRACT_REJECTED` si dépréciée avec `reject_if_deprecated = true`.
    pub fn get_role_version(
        &self,
        query: GetRegistryVersionQuery,
    ) -> Result<SnapshotProjection<RegistryVersionDetail>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            read_version_detail_conn(conn, &config, &query, StudioEntryKind::Role)
        })
    }

    /// Lit les métadonnées et la politique modèle déclarée par la version exacte du rôle.
    ///
    /// # Errors
    /// Retourne une erreur de lecture si la version ou le contenu vérifié est inaccessible.
    pub fn get_role_version_model_policy(
        &self,
        registry_version_id: String,
    ) -> Result<
        SnapshotProjection<(RegistryVersionRecord, Option<RoleModelPolicyProjection>)>,
        StoreError,
    > {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            let version =
                read_version_record_conn(conn, &registry_version_id, Some(StudioEntryKind::Role))?;
            let policy = if version.publication_state == PublicationState::Revoked {
                None
            } else {
                let document =
                    crate::task_assignment::read_document(conn, &config, version.content_hash)?;
                crate::role_model_policy::project_declared_role_policy(&document)
            };
            Ok((version, policy))
        })
    }

    /// Recherche en lecture seule dans les rôles publiés (`SearchRoles`).
    ///
    /// N'écrit ni requête discovery ni reçu.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn search_roles(
        &self,
        query: SearchRegistryQuery,
    ) -> Result<SnapshotProjection<RegistrySearchPage>, StoreError> {
        self.project_snapshot(move |conn| search_registry_conn(conn, StudioEntryKind::Role, &query))
    }

    /// Lit un brouillon de skill exact (`GetSkillDraft`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absent ou n'est pas une skill.
    pub fn get_skill_draft(
        &self,
        draft_id: DraftId,
    ) -> Result<SnapshotProjection<RegistryDraftDetail>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            read_draft_detail_conn(conn, &config, draft_id, StudioEntryKind::Skill)
        })
    }

    /// Lit les métadonnées exactes d'une skill après vérification de son objet CAS.
    ///
    /// La projection `GetSkillVersion` ne rend pas le contenu métier du bundle. Ce port
    /// conserve les formats publiés sans les décoder comme un document de draft Studio.
    /// La portée reste vérifiée par l'autorité IPC avant de rendre ces métadonnées.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la version exacte n'est pas une skill connue,
    /// et refuse un objet absent, non disponible ou dont les octets divergent du digest.
    pub fn get_skill_version_metadata(
        &self,
        registry_version_id: String,
    ) -> Result<SnapshotProjection<RegistryVersionRecord>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            let version =
                read_version_record_conn(conn, &registry_version_id, Some(StudioEntryKind::Skill))?;
            drop(read_verified_object_bytes_conn(
                conn,
                &config,
                version.content_hash,
            )?);
            Ok(version)
        })
    }

    /// Lit le détail d'un bundle Studio de skill sans jamais replier vers `latest`.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absente, `DEFINITION_REVOKED` si révoquée avec
    /// `reject_if_revoked = true`, ou `CONTRACT_REJECTED` si dépréciée avec `reject_if_deprecated = true`.
    pub fn get_skill_version(
        &self,
        query: GetRegistryVersionQuery,
    ) -> Result<SnapshotProjection<RegistryVersionDetail>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            read_version_detail_conn(conn, &config, &query, StudioEntryKind::Skill)
        })
    }

    /// Recherche en lecture seule dans les skills publiées (`SearchSkills`).
    ///
    /// N'écrit ni requête discovery ni reçu.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn search_skills(
        &self,
        query: SearchRegistryQuery,
    ) -> Result<SnapshotProjection<RegistrySearchPage>, StoreError> {
        self.project_snapshot(move |conn| {
            search_registry_conn(conn, StudioEntryKind::Skill, &query)
        })
    }

    /// Lit un rapport d'évaluation ou de validation en distinguant validation structurelle,
    /// fixtures, mesure métier et jugement (`GetEvaluationReport`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absent.
    pub fn get_evaluation_report(
        &self,
        evaluation_report_id: Uuid,
    ) -> Result<SnapshotProjection<EvaluationReportRecord>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            read_evaluation_report_conn(conn, &config, evaluation_report_id)
        })
    }

    /// Compare toutes les composantes de deux versions exactes de rôle ou de skill (`GetVersionDiff`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'une des versions est absente ou
    /// [`StoreError::InvalidArgument`] si leurs `entry_kind` diffèrent.
    pub fn get_version_diff(
        &self,
        left_version_id: String,
        right_version_id: String,
    ) -> Result<SnapshotProjection<VersionDiffReport>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            diff_versions_conn(conn, &config, &left_version_id, &right_version_id)
        })
    }

    /// Liste les usages recensés (aliases, bundles effectifs, bindings, affectations, invocations)
    /// d'une version exacte (`ListVersionUsages`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la version est absente.
    pub fn list_version_usages(
        &self,
        registry_version_id: String,
    ) -> Result<SnapshotProjection<VersionUsagesPage>, StoreError> {
        self.project_snapshot(move |conn| list_version_usages_conn(conn, &registry_version_id))
    }

    fn create_studio_draft(
        &self,
        kind: StudioEntryKind,
        command_type: &'static str,
        event_type: &'static str,
        req: CreateRegistryDraftRequest,
    ) -> Result<RegistryDraftResult, StoreError> {
        validate_scope_and_entry(req.scope_kind, &req.scope_owner_key, &req.entry_id)?;
        let command_digest = compute_request_command_digest(command_type, &req)?;
        if let Some(replayed) = self.try_replay_studio_draft(
            kind,
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        let draft_id = req
            .draft_id
            .unwrap_or_else(|| DraftId::from_uuid(self.config().id_generator.new_uuid()));
        let doc_bytes = unleash_protocol::canonicalize_to_vec(&req.document)?;
        let staged = stage_cas_bytes(
            self,
            &doc_bytes,
            "application/json",
            "registry_draft",
            &draft_id.to_string(),
            "content_hash",
        )?;

        let config = self.config().clone();
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_create_studio_draft(
                tx,
                &config,
                now_ms,
                kind,
                command_type,
                event_type,
                &req,
                draft_id,
                &staged_tx,
                command_digest,
            )
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    fn save_studio_draft(
        &self,
        kind: StudioEntryKind,
        command_type: &'static str,
        event_type: &'static str,
        req: SaveRegistryDraftRequest,
    ) -> Result<RegistryDraftResult, StoreError> {
        let command_digest = compute_request_command_digest(command_type, &req)?;
        if let Some(replayed) = self.try_replay_studio_draft(
            kind,
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        let doc_bytes = unleash_protocol::canonicalize_to_vec(&req.document)?;
        let staged = stage_cas_bytes(
            self,
            &doc_bytes,
            "application/json",
            "registry_draft",
            &req.draft_id.to_string(),
            "content_hash",
        )?;

        let config = self.config().clone();
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_save_studio_draft(
                tx,
                &config,
                now_ms,
                kind,
                command_type,
                event_type,
                &req,
                &staged_tx,
                command_digest,
            )
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Validation déterministe + écriture CAS + attachement atomique de evaluation_reports"
    )]
    fn validate_studio_draft(
        &self,
        kind: StudioEntryKind,
        command_type: &'static str,
        event_type: &'static str,
        req: ValidateRegistryDraftRequest,
    ) -> Result<EvaluationReportResult, StoreError> {
        let command_digest = compute_request_command_digest(command_type, &req)?;
        if let Some(replayed) = self.try_replay_evaluation_report(
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        let config = self.config().clone();
        let (draft, diagnostics) = self.read_snapshot(|conn, _| {
            let draft = read_draft_record_conn(conn, req.draft_id, kind)?;
            if draft.revision != req.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: draft.revision,
                    expected_revision: req.expected_revision,
                    command_id: Some(req.command_id),
                });
            }
            let doc = read_bundle_doc_conn(conn, &config, draft.content_hash)?;
            let diags = validate_bundle_document_conn(conn, &doc)?;
            Ok((draft, diags))
        })?;

        let has_errors = diagnostics.iter().any(|d| d.severity == "error");
        let result_str = if has_errors { "failed" } else { "passed" };
        let eval_id = self.config().id_generator.new_uuid();
        let subject_kind = format!("{}_draft", kind.as_str());
        let report_doc = json!({
            "schema_version": 1,
            "evaluation_report_id": eval_id,
            "subject_kind": subject_kind,
            "subject_id": draft.draft_id,
            "draft_revision": draft.revision,
            "draft_content_hash": draft.content_hash.as_prefixed_str(),
            "result": result_str,
            "structural_validation": {
                "passed": !has_errors,
                "diagnostics": diagnostics,
            },
            "fixtures": Value::Null,
            "business_metrics": Value::Null,
            "judgment": {
                "kind": "deterministic_validation",
                "verdict": result_str,
            },
        });
        let report_bytes = unleash_protocol::canonicalize_to_vec(&report_doc)?;
        let staged = stage_cas_bytes(
            self,
            &report_bytes,
            "application/json",
            "evaluation_report",
            &eval_id.to_string(),
            "content_hash",
        )?;

        let cfg = self.config().clone();
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            if let Some(receipt) = check_command_replay_tx(
                tx,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                command_digest,
            )? {
                let rep_id = parse_evaluation_ref(receipt.result_ref.as_deref())?;
                let report = read_evaluation_report_conn(tx, &cfg, rep_id)?;
                return Ok(EvaluationReportResult {
                    receipt,
                    report,
                    replayed: true,
                });
            }

            let cur = read_draft_record_conn(tx, req.draft_id, kind)?;
            if cur.revision != req.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: cur.revision,
                    expected_revision: req.expected_revision,
                    command_id: Some(req.command_id),
                });
            }

            let report_hash = publish_staged_cas_tx(tx, &cfg, now_ms, &staged_tx)?;
            let committed = commit_event_and_receipt_tx(
                tx,
                &cfg,
                now_ms,
                command_digest,
                TxCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    authority_generation: req.authority_generation,
                    command_type,
                    aggregate_type: "registry_draft",
                    aggregate_id: cur.draft_id.as_uuid(),
                    project_id: req.project_id,
                    new_revision: cur.revision,
                    event_type,
                    event_payload: json!({
                        "evaluation_report_id": eval_id,
                        "draft_id": cur.draft_id,
                        "entry_kind": kind.as_str(),
                        "result": result_str,
                    }),
                    sensitivity: Sensitivity::Project,
                    receipt_state: ReceiptState::Completed,
                    result_ref: Some(format!("evaluation-report:{eval_id}")),
                },
            )?;

            tx.execute(
                "INSERT INTO evaluation_reports(
                    evaluation_report_id, subject_kind, subject_id, required_checks,
                    judge_policy, result, content_hash, created_at_ms
                 ) VALUES(?1, ?2, ?3, ?4, 'deterministic_validator', ?5, ?6, ?7)",
                params![
                    eval_id.to_string(),
                    subject_kind,
                    cur.draft_id.to_string(),
                    serde_json::to_string(&["structural", "contract", "dependencies"])?,
                    result_str,
                    report_hash.as_prefixed_str(),
                    now_ms.as_i64(),
                ],
            )?;

            tx.execute(
                "UPDATE registry_drafts SET validation_report_id = ?1 WHERE draft_id = ?2",
                params![eval_id.to_string(), cur.draft_id.to_string()],
            )?;

            let report = read_evaluation_report_conn(tx, &cfg, eval_id)?;
            Ok(EvaluationReportResult {
                receipt: committed.receipt,
                report,
                replayed: false,
            })
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    fn publish_studio_version(
        &self,
        kind: StudioEntryKind,
        command_type: &'static str,
        event_type: &'static str,
        req: PublishRegistryVersionRequest,
    ) -> Result<RegistryVersionResult, StoreError> {
        let command_digest = compute_request_command_digest(command_type, &req)?;
        if let Some(replayed) = self.try_replay_studio_version(
            kind,
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        let config = self.config().clone();
        let (draft, bundle_bytes) = self.read_snapshot(|conn, _| {
            let draft = read_draft_record_conn(conn, req.draft_id, kind)?;
            let bytes = read_verified_object_bytes_conn(conn, &config, draft.content_hash)?;
            Ok((draft, bytes))
        })?;

        let next_version = req.expected_previous_version.saturating_add(1);
        let registry_version_id = format!(
            "{}:{}:{}:{}@{}",
            kind.as_str(),
            draft.scope_kind.as_str(),
            draft.scope_owner_key,
            draft.entry_id,
            next_version
        );
        // Prépare le CAS sans publier de référence tant que la transaction writer n'a pas validé
        // toutes les préconditions (`owner_kind = 'registry_version'` pour compatibilité
        // directe avec `workflow_validation_registry.rs`).
        let staged = stage_cas_bytes(
            self,
            &bundle_bytes,
            "application/json",
            "registry_version",
            &registry_version_id,
            "content_hash",
        )?;

        let cfg = self.config().clone();
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_publish_studio_version(
                tx,
                &cfg,
                now_ms,
                kind,
                command_type,
                event_type,
                &req,
                &registry_version_id,
                &staged_tx,
                command_digest,
            )
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Transaction atomique Deprecate/Revoke : gardes d'état, révision monotone et reçu"
    )]
    fn change_studio_version_state(
        &self,
        kind: StudioEntryKind,
        target_state: PublicationState,
        command_type: &'static str,
        event_type: &'static str,
        req: ChangeVersionStateRequest,
    ) -> Result<RegistryVersionResult, StoreError> {
        if req.reason.trim().is_empty() || req.registry_version_id.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("{command_type} exige registry_version_id et reason non vides"),
            });
        }
        let command_digest = compute_request_command_digest(command_type, &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            if let Some(receipt) = check_command_replay_tx(
                tx,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                command_digest,
            )? {
                let version = read_version_record_conn(tx, &req.registry_version_id, Some(kind))?;
                return Ok(RegistryVersionResult {
                    receipt,
                    version,
                    replayed: true,
                });
            }

            let current = read_version_record_conn(tx, &req.registry_version_id, Some(kind))?;
            match (current.publication_state, target_state) {
                (PublicationState::Revoked, PublicationState::Deprecated) => {
                    return Err(StoreError::CapabilityDenied {
                        reason: ReasonCode::DefinitionRevoked,
                        message: format!(
                            "version '{}' déjà révoquée : dépréciation interdite",
                            req.registry_version_id
                        ),
                    });
                }
                (PublicationState::Revoked, PublicationState::Revoked) => {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::TerminalImmutable),
                        message: format!("version '{}' déjà révoquée", req.registry_version_id),
                    });
                }
                (PublicationState::Deprecated, PublicationState::Deprecated) => {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::ContractRejected),
                        message: format!("version '{}' déjà dépréciée", req.registry_version_id),
                    });
                }
                _ => {}
            }

            // Met à jour uniquement `publication_state` ; le contenu et les autres versions/alias
            // ne sont JAMAIS réécrits ni redirigés silencieusement vers `latest`.
            tx.execute(
                "UPDATE registry_versions
                    SET publication_state = ?1
                  WHERE registry_version_id = ?2",
                params![target_state.as_str(), req.registry_version_id],
            )?;

            let agg_uuid = deterministic_version_uuid(&req.registry_version_id);
            let current_agg_rev: i64 = tx.query_row(
                "SELECT COALESCE(MAX(aggregate_revision), 1)
                   FROM events
                  WHERE aggregate_type = 'registry_version' AND aggregate_id = ?1",
                [agg_uuid.to_string()],
                |r| r.get(0),
            )?;
            let next_rev = Revision::new(
                u64::try_from(current_agg_rev)
                    .unwrap_or(1)
                    .saturating_add(1),
            );

            let committed = commit_event_and_receipt_tx(
                tx,
                &config,
                now_ms,
                command_digest,
                TxCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    authority_generation: req.authority_generation,
                    command_type,
                    aggregate_type: "registry_version",
                    aggregate_id: agg_uuid,
                    project_id: req.project_id,
                    new_revision: next_rev,
                    event_type,
                    event_payload: json!({
                        "registry_version_id": req.registry_version_id,
                        "entry_kind": kind.as_str(),
                        "publication_state": target_state.as_str(),
                        "reason": req.reason,
                    }),
                    sensitivity: Sensitivity::Project,
                    receipt_state: ReceiptState::Completed,
                    result_ref: Some(format!("registry-version:{}", req.registry_version_id)),
                },
            )?;

            let version = read_version_record_conn(tx, &req.registry_version_id, Some(kind))?;
            Ok(RegistryVersionResult {
                receipt: committed.receipt,
                version,
                replayed: false,
            })
        })
    }

    fn try_replay_studio_draft(
        &self,
        kind: StudioEntryKind,
        actor_id: &ActorId,
        command_id: CommandId,
        authority_generation: AuthorityGeneration,
        command_digest: Sha256Digest,
    ) -> Result<Option<RegistryDraftResult>, StoreError> {
        self.read_snapshot(|conn, _| {
            let Some(receipt) = check_command_replay_conn(
                conn,
                actor_id,
                command_id,
                authority_generation,
                command_digest,
            )?
            else {
                return Ok(None);
            };
            let rest = receipt
                .result_ref
                .as_deref()
                .and_then(|s| s.strip_prefix("registry-draft:"))
                .ok_or_else(|| {
                    StoreError::InvariantViolation("result_ref registry-draft invalide".to_owned())
                })?;
            let draft_id: DraftId = rest.parse()?;
            let draft = read_draft_record_conn(conn, draft_id, kind)?;
            Ok(Some(RegistryDraftResult {
                receipt,
                draft,
                replayed: true,
            }))
        })
    }

    fn try_replay_evaluation_report(
        &self,
        actor_id: &ActorId,
        command_id: CommandId,
        authority_generation: AuthorityGeneration,
        command_digest: Sha256Digest,
    ) -> Result<Option<EvaluationReportResult>, StoreError> {
        let config = self.config().clone();
        self.read_snapshot(|conn, _| {
            let Some(receipt) = check_command_replay_conn(
                conn,
                actor_id,
                command_id,
                authority_generation,
                command_digest,
            )?
            else {
                return Ok(None);
            };
            let rep_id = parse_evaluation_ref(receipt.result_ref.as_deref())?;
            let report = read_evaluation_report_conn(conn, &config, rep_id)?;
            Ok(Some(EvaluationReportResult {
                receipt,
                report,
                replayed: true,
            }))
        })
    }

    fn try_replay_studio_version(
        &self,
        kind: StudioEntryKind,
        actor_id: &ActorId,
        command_id: CommandId,
        authority_generation: AuthorityGeneration,
        command_digest: Sha256Digest,
    ) -> Result<Option<RegistryVersionResult>, StoreError> {
        self.read_snapshot(|conn, _| {
            let Some(receipt) = check_command_replay_conn(
                conn,
                actor_id,
                command_id,
                authority_generation,
                command_digest,
            )?
            else {
                return Ok(None);
            };
            let ver_id = receipt
                .result_ref
                .as_deref()
                .and_then(|s| s.strip_prefix("registry-version:"))
                .ok_or_else(|| {
                    StoreError::InvariantViolation(
                        "result_ref registry-version invalide".to_owned(),
                    )
                })?;
            let version = read_version_record_conn(conn, ver_id, Some(kind))?;
            Ok(Some(RegistryVersionResult {
                receipt,
                version,
                replayed: true,
            }))
        })
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Création atomique d'une entrée et de son premier brouillon de registre"
)]
fn tx_create_studio_draft(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    kind: StudioEntryKind,
    command_type: &str,
    event_type: &str,
    req: &CreateRegistryDraftRequest,
    draft_id: DraftId,
    staged: &StagedCasObject,
    command_digest: Sha256Digest,
) -> Result<RegistryDraftResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let rest = receipt
            .result_ref
            .as_deref()
            .and_then(|s| s.strip_prefix("registry-draft:"))
            .ok_or_else(|| {
                StoreError::InvariantViolation("result_ref registry-draft invalide".to_owned())
            })?;
        let draft = read_draft_record_conn(tx, rest.parse()?, kind)?;
        return Ok(RegistryDraftResult {
            receipt,
            draft,
            replayed: true,
        });
    }

    let content_hash = publish_staged_cas_tx(tx, config, now_ms, staged)?;

    tx.execute(
        "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
         VALUES(?1, ?2, ?3, ?4, 'active', 1)
         ON CONFLICT(entry_kind, scope_kind, scope_owner_key, entry_id) DO NOTHING",
        params![
            kind.as_str(),
            req.scope_kind.as_str(),
            req.scope_owner_key,
            req.entry_id,
        ],
    )?;

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type,
            aggregate_type: "registry_draft",
            aggregate_id: draft_id.as_uuid(),
            project_id: req.project_id,
            new_revision: Revision::new(1),
            event_type,
            event_payload: json!({
                "draft_id": draft_id,
                "entry_kind": kind.as_str(),
                "scope_kind": req.scope_kind.as_str(),
                "scope_owner_key": req.scope_owner_key,
                "entry_id": req.entry_id,
                "content_hash": content_hash.as_prefixed_str(),
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("registry-draft:{draft_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO registry_drafts(
            draft_id, entry_kind, scope_kind, scope_owner_key, entry_id,
            content_hash, validation_report_id, revision
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, NULL, 1)",
        params![
            draft_id.to_string(),
            kind.as_str(),
            req.scope_kind.as_str(),
            req.scope_owner_key,
            req.entry_id,
            content_hash.as_prefixed_str(),
        ],
    )?;

    let draft = read_draft_record_conn(tx, draft_id, kind)?;
    Ok(RegistryDraftResult {
        receipt: committed.receipt,
        draft,
        replayed: false,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Mise à jour atomique d'un brouillon de registre et invalidation de sa validation périmée"
)]
fn tx_save_studio_draft(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    kind: StudioEntryKind,
    command_type: &str,
    event_type: &str,
    req: &SaveRegistryDraftRequest,
    staged: &StagedCasObject,
    command_digest: Sha256Digest,
) -> Result<RegistryDraftResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let draft = read_draft_record_conn(tx, req.draft_id, kind)?;
        return Ok(RegistryDraftResult {
            receipt,
            draft,
            replayed: true,
        });
    }

    let current = read_draft_record_conn(tx, req.draft_id, kind)?;
    if current.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }
    let content_hash = publish_staged_cas_tx(tx, config, now_ms, staged)?;
    let next_rev = Revision::new(current.revision.as_u64().saturating_add(1));

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type,
            aggregate_type: "registry_draft",
            aggregate_id: req.draft_id.as_uuid(),
            project_id: req.project_id,
            new_revision: next_rev,
            event_type,
            event_payload: json!({
                "draft_id": req.draft_id,
                "entry_kind": kind.as_str(),
                "revision": next_rev,
                "content_hash": content_hash.as_prefixed_str(),
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("registry-draft:{}", req.draft_id)),
        },
    )?;

    tx.execute(
        "UPDATE registry_drafts
            SET content_hash = ?1, validation_report_id = NULL, revision = ?2
          WHERE draft_id = ?3",
        params![
            content_hash.as_prefixed_str(),
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            req.draft_id.to_string(),
        ],
    )?;

    let draft = read_draft_record_conn(tx, req.draft_id, kind)?;
    Ok(RegistryDraftResult {
        receipt: committed.receipt,
        draft,
        replayed: false,
    })
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Transaction atomique complète de publication avec gates discovery, évaluation, dépendances et permissions"
)]
fn tx_publish_studio_version(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    kind: StudioEntryKind,
    command_type: &str,
    event_type: &str,
    req: &PublishRegistryVersionRequest,
    registry_version_id: &str,
    staged: &StagedCasObject,
    command_digest: Sha256Digest,
) -> Result<RegistryVersionResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let ver_id = receipt
            .result_ref
            .as_deref()
            .and_then(|s| s.strip_prefix("registry-version:"))
            .ok_or_else(|| {
                StoreError::InvariantViolation("result_ref registry-version invalide".to_owned())
            })?;
        let version = read_version_record_conn(tx, ver_id, Some(kind))?;
        return Ok(RegistryVersionResult {
            receipt,
            version,
            replayed: true,
        });
    }

    let draft = read_draft_record_conn(tx, req.draft_id, kind)?;
    if draft.revision != req.expected_draft_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: req.expected_draft_revision,
            command_id: Some(req.command_id),
        });
    }
    if draft.content_hash != req.expected_content_hash
        || staged.handle.object_hash != draft.content_hash
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::PublicationConflict),
            message: "le content_hash du brouillon ne correspond pas au digest attendu".to_owned(),
        });
    }

    let _ = require_active_principal_tx(tx, &req.author_principal_id)?;

    let daemon = read_daemon_state_conn(tx)?;
    let disc_gen_raw: Option<String> = tx
        .query_row(
            "SELECT authority_generation FROM discovery_receipts WHERE discovery_receipt_id = ?1",
            [req.discovery_receipt_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(disc_gen_str) = disc_gen_raw else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: format!(
                "reçu de découverte F009 {} absent pour publication",
                req.discovery_receipt_id
            ),
        });
    };
    let disc_gen: AuthorityGeneration = disc_gen_str.parse()?;
    if disc_gen != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: disc_gen,
            command_id: Some(req.command_id),
        });
    }

    let eval_row: Option<(String, String)> = tx
        .query_row(
            "SELECT subject_id, result FROM evaluation_reports WHERE evaluation_report_id = ?1",
            [req.evaluation_report_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((eval_subject, eval_result)) = eval_row else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ValidationMissing),
            message: format!("rapport d'évaluation {} absent", req.evaluation_report_id),
        });
    };
    if eval_subject != draft.draft_id.to_string()
        || eval_result != "passed"
        || draft.validation_report_id != Some(req.evaluation_report_id)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ValidationMissing),
            message: format!(
                "le rapport {} ne valide pas la révision courante du brouillon {}",
                req.evaluation_report_id, draft.draft_id
            ),
        });
    }

    let current_max_ver: i64 = tx.query_row(
        "SELECT COALESCE(MAX(version), 0)
           FROM registry_versions
          WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3 AND entry_id = ?4",
        params![
            kind.as_str(),
            draft.scope_kind.as_str(),
            draft.scope_owner_key,
            draft.entry_id,
        ],
        |r| r.get(0),
    )?;
    let current_max_u64 = u64::try_from(current_max_ver).unwrap_or(0);
    if current_max_u64 != req.expected_previous_version {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(current_max_u64),
            expected_revision: Revision::new(req.expected_previous_version),
            command_id: Some(req.command_id),
        });
    }

    let doc = read_bundle_doc_conn(tx, config, draft.content_hash)?;
    for dep_id in &doc.dependencies {
        let dep_state: Option<String> = tx
            .query_row(
                "SELECT publication_state FROM registry_versions WHERE registry_version_id = ?1",
                [dep_id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        match dep_state.as_deref() {
            Some("published" | "deprecated") => {}
            Some("revoked") => {
                return Err(StoreError::CapabilityDenied {
                    reason: ReasonCode::DefinitionRevoked,
                    message: format!("dépendance révoquée : '{dep_id}'"),
                });
            }
            _ => {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::MissingDependency),
                    message: format!("dépendance introuvable : '{dep_id}'"),
                });
            }
        }
    }

    // Contrôle anti-élargissement des permissions par rapport à la dernière version non révoquée (F007 M2).
    if current_max_u64 > 0 && !req.allow_permission_expansion {
        let prev_hash_opt: Option<String> = tx
            .query_row(
                "SELECT content_hash FROM registry_versions
                  WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3
                    AND entry_id = ?4 AND version <= ?5 AND publication_state != 'revoked'
                  ORDER BY version DESC
                  LIMIT 1",
                params![
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                    current_max_ver,
                ],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(prev_hash_str) = prev_hash_opt {
            let prev_doc = read_bundle_doc_conn(tx, config, prev_hash_str.parse()?)?;
            let prev_perms: BTreeSet<&str> =
                prev_doc.permissions.iter().map(String::as_str).collect();
            for perm in &doc.permissions {
                if !prev_perms.contains(perm.as_str()) {
                    return Err(StoreError::CapabilityDenied {
                        reason: ReasonCode::PermissionExpansionDenied,
                        message: format!(
                            "la publication de '{}' tente d'élargir la permission '{perm}' sans mandat",
                            draft.entry_id
                        ),
                    });
                }
            }
        }
    }

    // Toutes les préconditions ont réussi : on publie maintenant la référence CAS atomiquement dans la tx.
    let published_hash = publish_staged_cas_tx(tx, config, now_ms, staged)?;

    let next_version = current_max_u64.saturating_add(1);
    let agg_uuid = deterministic_version_uuid(registry_version_id);

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type,
            aggregate_type: "registry_version",
            aggregate_id: agg_uuid,
            project_id: req.project_id,
            new_revision: Revision::new(1),
            event_type,
            event_payload: json!({
                "registry_version_id": registry_version_id,
                "entry_kind": kind.as_str(),
                "version": next_version,
                "content_hash": published_hash.as_prefixed_str(),
                "discovery_receipt_id": req.discovery_receipt_id,
                "evaluation_report_id": req.evaluation_report_id,
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("registry-version:{registry_version_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO registry_versions(
            registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
            version, schema_version, content_hash, publication_state, author_principal_id,
            discovery_receipt_id, evaluation_report_id, published_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, 'published', ?8, ?9, ?10, ?11)",
        params![
            registry_version_id,
            kind.as_str(),
            draft.scope_kind.as_str(),
            draft.scope_owner_key,
            draft.entry_id,
            i64::try_from(next_version).unwrap_or(i64::MAX),
            published_hash.as_prefixed_str(),
            req.author_principal_id,
            req.discovery_receipt_id.to_string(),
            req.evaluation_report_id.to_string(),
            now_ms.as_i64(),
        ],
    )?;

    let alias_id = format!(
        "alias:{}:{}:{}:{}:latest",
        kind.as_str(),
        draft.scope_kind.as_str(),
        draft.scope_owner_key,
        draft.entry_id
    );
    tx.execute(
        "INSERT INTO registry_aliases(
            alias_id, entry_kind, scope_kind, scope_owner_key, entry_id,
            target_kind, target_id, revision
         ) VALUES(?1, ?2, ?3, ?4, ?5, 'version', ?6, 1)
         ON CONFLICT(alias_id) DO UPDATE SET
            target_kind = 'version',
            target_id = excluded.target_id,
            revision = registry_aliases.revision + 1",
        params![
            alias_id,
            kind.as_str(),
            draft.scope_kind.as_str(),
            draft.scope_owner_key,
            draft.entry_id,
            registry_version_id,
        ],
    )?;

    tx.execute(
        "UPDATE registry_entries SET revision = revision + 1
          WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3 AND entry_id = ?4",
        params![
            kind.as_str(),
            draft.scope_kind.as_str(),
            draft.scope_owner_key,
            draft.entry_id,
        ],
    )?;

    let version = read_version_record_conn(tx, registry_version_id, Some(kind))?;
    Ok(RegistryVersionResult {
        receipt: committed.receipt,
        version,
        replayed: false,
    })
}

fn validate_scope_and_entry(
    scope_kind: RegistryScopeKind,
    scope_owner_key: &str,
    entry_id: &str,
) -> Result<(), StoreError> {
    if entry_id.trim().is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "entry_id ne peut pas être vide".to_owned(),
        });
    }
    match scope_kind {
        RegistryScopeKind::Global if scope_owner_key != "global" => {
            Err(StoreError::InvalidArgument {
                reason: None,
                message: "scope_kind=global exige scope_owner_key='global'".to_owned(),
            })
        }
        RegistryScopeKind::Project | RegistryScopeKind::Repository
            if scope_owner_key.trim().is_empty() =>
        {
            Err(StoreError::InvalidArgument {
                reason: None,
                message: "scope_owner_key ne peut pas être vide pour une portée projet/dépôt"
                    .to_owned(),
            })
        }
        _ => Ok(()),
    }
}

fn validate_bundle_document_conn(
    conn: &Connection,
    doc: &RegistryBundleDocument,
) -> Result<Vec<RegistryValidationDiagnostic>, StoreError> {
    let mut diags = Vec::new();
    if doc.title.trim().is_empty() {
        diags.push(RegistryValidationDiagnostic {
            code: "TITLE_REQUIRED".to_owned(),
            path: "document.title".to_owned(),
            severity: "error".to_owned(),
            message: "le titre du bundle est requis".to_owned(),
            dependency_ref: None,
        });
    }
    if doc.instructions_markdown.trim().is_empty() {
        diags.push(RegistryValidationDiagnostic {
            code: "INSTRUCTIONS_REQUIRED".to_owned(),
            path: "document.instructions_markdown".to_owned(),
            severity: "error".to_owned(),
            message: "les instructions Markdown ne peuvent pas être vides".to_owned(),
            dependency_ref: None,
        });
    }
    if !doc.contract.is_object() {
        diags.push(RegistryValidationDiagnostic {
            code: "CONTRACT_OBJECT_REQUIRED".to_owned(),
            path: "document.contract".to_owned(),
            severity: "error".to_owned(),
            message: "le contrat doit être un objet JSON structuré".to_owned(),
            dependency_ref: None,
        });
    }
    for dep in &doc.dependencies {
        let dep_state: Option<String> = conn
            .query_row(
                "SELECT publication_state FROM registry_versions WHERE registry_version_id = ?1",
                [dep.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        match dep_state.as_deref() {
            Some("published") => {}
            Some("deprecated") => diags.push(RegistryValidationDiagnostic {
                code: "DEPRECATED_DEPENDENCY".to_owned(),
                path: "document.dependencies".to_owned(),
                severity: "warning".to_owned(),
                message: format!("la dépendance '{dep}' est dépréciée"),
                dependency_ref: Some(dep.clone()),
            }),
            Some("revoked") => diags.push(RegistryValidationDiagnostic {
                code: "DEFINITION_REVOKED".to_owned(),
                path: "document.dependencies".to_owned(),
                severity: "error".to_owned(),
                message: format!("la dépendance '{dep}' est révoquée"),
                dependency_ref: Some(dep.clone()),
            }),
            _ => diags.push(RegistryValidationDiagnostic {
                code: "MISSING_DEPENDENCY".to_owned(),
                path: "document.dependencies".to_owned(),
                severity: "error".to_owned(),
                message: format!(
                    "dépendance introuvable (aucun téléchargement implicite) : '{dep}'"
                ),
                dependency_ref: Some(dep.clone()),
            }),
        }
    }
    Ok(diags)
}

fn read_bundle_doc_conn(
    conn: &Connection,
    config: &StoreConfig,
    content_hash: Sha256Digest,
) -> Result<RegistryBundleDocument, StoreError> {
    let bytes = read_verified_object_bytes_conn(conn, config, content_hash)?;
    serde_json::from_slice(&bytes).map_err(StoreError::from)
}

fn read_draft_record_conn(
    conn: &Connection,
    draft_id: DraftId,
    expected_kind: StudioEntryKind,
) -> Result<RegistryDraftRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT draft_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    content_hash, validation_report_id, revision
               FROM registry_drafts
              WHERE draft_id = ?1 AND entry_kind = ?2",
            params![draft_id.to_string(), expected_kind.as_str()],
            map_registry_draft_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "brouillon {} {draft_id} introuvable",
            expected_kind.as_str()
        ))),
    }
}

fn read_draft_detail_conn(
    conn: &Connection,
    config: &StoreConfig,
    draft_id: DraftId,
    expected_kind: StudioEntryKind,
) -> Result<RegistryDraftDetail, StoreError> {
    let draft = read_draft_record_conn(conn, draft_id, expected_kind)?;
    let document = read_bundle_doc_conn(conn, config, draft.content_hash)?;
    Ok(RegistryDraftDetail { draft, document })
}

fn read_version_record_conn(
    conn: &Connection,
    registry_version_id: &str,
    expected_kind: Option<StudioEntryKind>,
) -> Result<RegistryVersionRecord, StoreError> {
    let kind_filter = expected_kind.map(StudioEntryKind::as_str);
    let row = conn
        .query_row(
            "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    version, schema_version, content_hash, publication_state, author_principal_id,
                    discovery_receipt_id, evaluation_report_id, published_at_ms
               FROM registry_versions
              WHERE registry_version_id = ?1
                AND (?2 IS NULL OR entry_kind = ?2)",
            params![registry_version_id, kind_filter],
            map_registry_version_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "version '{registry_version_id}' introuvable"
        ))),
    }
}

fn read_version_detail_conn(
    conn: &Connection,
    config: &StoreConfig,
    query: &GetRegistryVersionQuery,
    expected_kind: StudioEntryKind,
) -> Result<RegistryVersionDetail, StoreError> {
    let version = read_version_record_conn(conn, &query.registry_version_id, Some(expected_kind))?;
    if version.publication_state == PublicationState::Revoked && query.reject_if_revoked {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: format!(
                "version '{}' révoquée (aucun repli silencieux vers latest)",
                query.registry_version_id
            ),
        });
    }
    if version.publication_state == PublicationState::Deprecated && query.reject_if_deprecated {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "version '{}' dépréciée (aucun repli silencieux vers latest)",
                query.registry_version_id
            ),
        });
    }
    let document = read_bundle_doc_conn(conn, config, version.content_hash)?;
    Ok(RegistryVersionDetail { version, document })
}

fn search_registry_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    query: &SearchRegistryQuery,
) -> Result<RegistrySearchPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let scope_kind = query.scope_kind.map(RegistryScopeKind::as_str);
    let term_pattern = query
        .term
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("%{}%", escape_like(s.trim())));
    let inc_dep = i64::from(query.include_deprecated);
    let inc_rev = i64::from(query.include_revoked);

    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM registry_versions
          WHERE entry_kind = ?1
            AND (?2 IS NULL OR scope_kind = ?2)
            AND (?3 IS NULL OR scope_owner_key = ?3)
            AND (?4 IS NULL OR entry_id LIKE ?4 ESCAPE '\\' OR registry_version_id LIKE ?4 ESCAPE '\\')
            AND (publication_state = 'published'
                 OR (?5 = 1 AND publication_state = 'deprecated')
                 OR (?6 = 1 AND publication_state = 'revoked'))",
        params![
            kind.as_str(),
            scope_kind,
            query.scope_owner_key,
            term_pattern,
            inc_dep,
            inc_rev,
        ],
        |r| r.get(0),
    )?;

    let mut stmt = conn.prepare(
        "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                version, schema_version, content_hash, publication_state, author_principal_id,
                discovery_receipt_id, evaluation_report_id, published_at_ms
           FROM registry_versions
          WHERE entry_kind = ?1
            AND (?2 IS NULL OR scope_kind = ?2)
            AND (?3 IS NULL OR scope_owner_key = ?3)
            AND (?4 IS NULL OR entry_id LIKE ?4 ESCAPE '\\' OR registry_version_id LIKE ?4 ESCAPE '\\')
            AND (publication_state = 'published'
                 OR (?5 = 1 AND publication_state = 'deprecated')
                 OR (?6 = 1 AND publication_state = 'revoked'))
          ORDER BY CASE scope_kind WHEN 'repository' THEN 0 WHEN 'project' THEN 1 ELSE 2 END ASC,
                   entry_id ASC,
                   version DESC
          LIMIT ?7 OFFSET ?8",
    )?;
    let versions = stmt
        .query_map(
            params![
                kind.as_str(),
                scope_kind,
                query.scope_owner_key,
                term_pattern,
                inc_dep,
                inc_rev,
                limit,
                offset,
            ],
            map_registry_version_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    let candidates: Vec<RegistrySearchCandidate> = versions
        .into_iter()
        .map(|version| {
            let ranking_reason = match version.scope_kind {
                RegistryScopeKind::Repository => "repository_scope_priority",
                RegistryScopeKind::Project => "project_scope_priority",
                RegistryScopeKind::Global => "global_scope_fallback",
            }
            .to_owned();
            RegistrySearchCandidate {
                version,
                ranking_reason,
            }
        })
        .collect();
    let next_offset = compute_next_offset(offset, candidates.len(), total);
    Ok(RegistrySearchPage {
        candidates,
        coverage: "complete".to_owned(),
        freshness: "current_snapshot".to_owned(),
        resolution_order: vec![
            "repository".to_owned(),
            "project".to_owned(),
            "global".to_owned(),
        ],
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn read_evaluation_report_conn(
    conn: &Connection,
    config: &StoreConfig,
    evaluation_report_id: Uuid,
) -> Result<EvaluationReportRecord, StoreError> {
    let row: Option<(String, String, String, String, String, String, i64)> = conn
        .query_row(
            "SELECT subject_kind, subject_id, required_checks, judge_policy,
                    result, content_hash, created_at_ms
               FROM evaluation_reports
              WHERE evaluation_report_id = ?1",
            [evaluation_report_id.to_string()],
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
        subject_kind,
        subject_id,
        checks_json,
        judge_policy,
        result,
        hash_str,
        created_at_ms,
    )) = row
    else {
        return Err(StoreError::NotFound(format!(
            "rapport d'évaluation {evaluation_report_id} introuvable"
        )));
    };
    let content_hash: Sha256Digest = hash_str.parse()?;
    let required_checks: Vec<String> =
        serde_json::from_str(&checks_json).unwrap_or_else(|_| vec![checks_json]);
    let bytes = read_verified_object_bytes_conn(conn, config, content_hash)?;
    let doc: Value = serde_json::from_slice(&bytes)?;

    Ok(EvaluationReportRecord {
        evaluation_report_id,
        subject_kind,
        subject_id,
        required_checks,
        judge_policy,
        result,
        content_hash,
        created_at_ms: TimestampMs::new(created_at_ms),
        structural_validation: doc
            .get("structural_validation")
            .cloned()
            .unwrap_or(Value::Null),
        fixtures: doc.get("fixtures").cloned().unwrap_or(Value::Null),
        business_metrics: doc.get("business_metrics").cloned().unwrap_or(Value::Null),
        judgment: doc.get("judgment").cloned().unwrap_or(Value::Null),
    })
}

fn diff_versions_conn(
    conn: &Connection,
    config: &StoreConfig,
    left_id: &str,
    right_id: &str,
) -> Result<VersionDiffReport, StoreError> {
    let left_ver = read_version_record_conn(conn, left_id, None)?;
    let right_ver = read_version_record_conn(conn, right_id, None)?;
    if left_ver.entry_kind != right_ver.entry_kind {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!(
                "impossible de comparer '{}' ({}) et '{}' ({})",
                left_id,
                left_ver.entry_kind.as_str(),
                right_id,
                right_ver.entry_kind.as_str()
            ),
        });
    }
    let left_doc = read_bundle_doc_conn(conn, config, left_ver.content_hash)?;
    let right_doc = read_bundle_doc_conn(conn, config, right_ver.content_hash)?;

    let components: [(&str, Value, Value); 5] = [
        (
            "instructions_markdown",
            Value::String(left_doc.instructions_markdown),
            Value::String(right_doc.instructions_markdown),
        ),
        ("contract", left_doc.contract, right_doc.contract),
        (
            "permissions",
            json!(left_doc.permissions),
            json!(right_doc.permissions),
        ),
        (
            "dependencies",
            json!(left_doc.dependencies),
            json!(right_doc.dependencies),
        ),
        ("metadata", left_doc.metadata, right_doc.metadata),
    ];

    let mut component_diffs = Vec::with_capacity(components.len());
    for (name, l_val, r_val) in components {
        let left_digest = canonical_sha256(&l_val)?;
        let right_digest = canonical_sha256(&r_val)?;
        component_diffs.push(BundleComponentDiff {
            component: name.to_owned(),
            equal: left_digest == right_digest,
            left_digest,
            right_digest,
        });
    }

    let left_perms: BTreeSet<&str> = left_doc.permissions.iter().map(String::as_str).collect();
    let right_perms: BTreeSet<&str> = right_doc.permissions.iter().map(String::as_str).collect();
    let added_permissions = right_perms
        .difference(&left_perms)
        .map(|s| (*s).to_owned())
        .collect();
    let removed_permissions = left_perms
        .difference(&right_perms)
        .map(|s| (*s).to_owned())
        .collect();

    let left_deps: BTreeSet<&str> = left_doc.dependencies.iter().map(String::as_str).collect();
    let right_deps: BTreeSet<&str> = right_doc.dependencies.iter().map(String::as_str).collect();
    let added_dependencies = right_deps
        .difference(&left_deps)
        .map(|s| (*s).to_owned())
        .collect();
    let removed_dependencies = left_deps
        .difference(&right_deps)
        .map(|s| (*s).to_owned())
        .collect();

    Ok(VersionDiffReport {
        entry_kind: left_ver.entry_kind,
        left_version_id: left_id.to_owned(),
        right_version_id: right_id.to_owned(),
        identical: left_ver.content_hash == right_ver.content_hash,
        component_diffs,
        added_permissions,
        removed_permissions,
        added_dependencies,
        removed_dependencies,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Agrégation en snapshot unique des quatre tables d'usages d'une version de registre"
)]
fn list_version_usages_conn(
    conn: &Connection,
    registry_version_id: &str,
) -> Result<VersionUsagesPage, StoreError> {
    let ver = read_version_record_conn(conn, registry_version_id, None)?;
    let mut usages = Vec::new();

    // 1. Aliases pointant vers cette version exacte.
    let mut alias_stmt = conn.prepare(
        "SELECT alias_id FROM registry_aliases
          WHERE target_kind = 'version' AND target_id = ?1
          ORDER BY alias_id ASC",
    )?;
    for alias_id in alias_stmt
        .query_map([registry_version_id], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
    {
        usages.push(VersionUsageEntry {
            usage_kind: "alias".to_owned(),
            owner_id: alias_id,
            run_id: None,
            slot_id: None,
            state: "active".to_owned(),
        });
    }

    // 2. Affectations de mission référençant cette version de rôle.
    let mut ma_stmt = conn.prepare(
        "SELECT assignment_id, state FROM mission_assignments
          WHERE role_version_id = ?1
          ORDER BY assignment_id ASC",
    )?;
    for (aid, state) in ma_stmt
        .query_map([registry_version_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    {
        usages.push(VersionUsageEntry {
            usage_kind: "mission_assignment".to_owned(),
            owner_id: aid,
            run_id: None,
            slot_id: None,
            state,
        });
    }

    // 3. Bundles effectifs et invocations associées.
    let mut eb_stmt = conn.prepare(
        "SELECT eb.bundle_hash, i.invocation_id, i.run_id, i.state
           FROM effective_bundles eb
           LEFT JOIN invocations i ON i.effective_bundle_hash = eb.bundle_hash
          WHERE eb.role_version_id = ?1
          ORDER BY eb.bundle_hash ASC, i.invocation_id ASC",
    )?;
    for (bundle_hash, inv_opt, run_opt, inv_state) in eb_stmt
        .query_map([registry_version_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?
    {
        if let Some(inv_id) = inv_opt {
            usages.push(VersionUsageEntry {
                usage_kind: "invocation".to_owned(),
                owner_id: inv_id,
                run_id: run_opt,
                slot_id: None,
                state: inv_state.unwrap_or_else(|| "unknown".to_owned()),
            });
        } else {
            usages.push(VersionUsageEntry {
                usage_kind: "effective_bundle".to_owned(),
                owner_id: bundle_hash,
                run_id: None,
                slot_id: None,
                state: "live".to_owned(),
            });
        }
    }

    // 4. Bindings de slots de runs liés à l'empreinte ou à l'identifiant de cette version.
    let mut bind_stmt = conn.prepare(
        "SELECT run_id, slot_id, state FROM registry_bindings
          WHERE bound_versions_hash = ?1 OR bound_versions_hash = ?2
          ORDER BY run_id ASC, slot_id ASC",
    )?;
    for (run_id, slot_id, state) in bind_stmt
        .query_map(
            params![ver.content_hash.as_prefixed_str(), registry_version_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?
    {
        usages.push(VersionUsageEntry {
            usage_kind: "registry_binding".to_owned(),
            owner_id: format!("{run_id}:{slot_id}"),
            run_id: Some(run_id),
            slot_id: Some(slot_id),
            state,
        });
    }

    let total = u64::try_from(usages.len()).unwrap_or(0);
    Ok(VersionUsagesPage {
        registry_version_id: registry_version_id.to_owned(),
        publication_state: ver.publication_state,
        usages,
        total,
    })
}

fn map_registry_draft_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<RegistryDraftRecord, StoreError>> {
    let draft_id: String = row.get(0)?;
    let entry_kind: String = row.get(1)?;
    let scope_kind: String = row.get(2)?;
    let scope_owner_key: String = row.get(3)?;
    let entry_id: String = row.get(4)?;
    let content_hash: String = row.get(5)?;
    let validation_report_id: Option<String> = row.get(6)?;
    let revision: i64 = row.get(7)?;

    Ok((|| -> Result<RegistryDraftRecord, StoreError> {
        Ok(RegistryDraftRecord {
            draft_id: draft_id.parse()?,
            entry_kind: StudioEntryKind::parse(&entry_kind)?,
            scope_kind: RegistryScopeKind::parse(&scope_kind)?,
            scope_owner_key,
            entry_id,
            content_hash: content_hash.parse()?,
            validation_report_id: validation_report_id
                .as_deref()
                .map(parse_uuid)
                .transpose()?,
            revision: Revision::new(u64::try_from(revision).unwrap_or(0)),
        })
    })())
}

fn map_registry_version_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<RegistryVersionRecord, StoreError>> {
    let version_id: String = row.get(0)?;
    let entry_kind: String = row.get(1)?;
    let scope_kind: String = row.get(2)?;
    let scope_owner_key: String = row.get(3)?;
    let entry_id: String = row.get(4)?;
    let version: i64 = row.get(5)?;
    let schema_version: i64 = row.get(6)?;
    let content_hash: String = row.get(7)?;
    let pub_state: String = row.get(8)?;
    let author: String = row.get(9)?;
    let disc_id: String = row.get(10)?;
    let eval_id: String = row.get(11)?;
    let published_at_ms: i64 = row.get(12)?;

    Ok((|| -> Result<RegistryVersionRecord, StoreError> {
        Ok(RegistryVersionRecord {
            registry_version_id: version_id,
            entry_kind: StudioEntryKind::parse(&entry_kind)?,
            scope_kind: RegistryScopeKind::parse(&scope_kind)?,
            scope_owner_key,
            entry_id,
            version: u64::try_from(version).unwrap_or(1),
            schema_version: u32::try_from(schema_version).unwrap_or(1),
            content_hash: content_hash.parse()?,
            publication_state: PublicationState::parse(&pub_state)?,
            author_principal_id: author,
            discovery_receipt_id: disc_id.parse()?,
            evaluation_report_id: parse_uuid(&eval_id)?,
            published_at_ms: TimestampMs::new(published_at_ms),
        })
    })())
}

fn parse_evaluation_ref(raw: Option<&str>) -> Result<Uuid, StoreError> {
    let text = raw.ok_or_else(|| {
        StoreError::InvariantViolation("result_ref evaluation-report absent".to_owned())
    })?;
    let rest = text.strip_prefix("evaluation-report:").ok_or_else(|| {
        StoreError::InvariantViolation(format!("result_ref evaluation-report invalide : '{text}'"))
    })?;
    parse_uuid(rest)
}

pub(crate) fn deterministic_version_uuid(registry_version_id: &str) -> Uuid {
    let digest = Sha256Digest::from_bytes(registry_version_id.as_bytes());
    let mut bytes = [0u8; 16];
    for (dst, src) in bytes.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    Uuid::from_bytes(bytes)
}

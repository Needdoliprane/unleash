// SPDX-License-Identifier: Apache-2.0
//! DTOs fermés V1 pour les skills, rôles, évaluations, diffs, exports, canal worker
//! (`RecordClaim`/`RecordObservation`/`RecordJudgment`), découverte/dépendances/connaissance,
//! espaces de travail, rapports, activité et preuves (43 opérations : 21 commandes, 22 requêtes).

use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use unleash_domain::{
    ActionId, DiscoveryReceiptId, EvidenceId, MissionId, ProjectId, ReceiptId, RegistryVersionId,
    RunId, Sequence, Sha256Digest, StreamId,
};

use crate::dto::{ScopeKind, TypedRef};
use crate::envelopes::EventEnvelope;

/// État de publication d'une version immuable du registre (`registry_versions.publication_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PublishedVersionState {
    /// Version publiée et sélectionnable.
    Published,
    /// Version dépréciée (usages historiques conservés).
    Deprecated,
    /// Version révoquée.
    Revoked,
}

// ---------------------------------------------------------------------------
// Énumérations partagées Skills/Rôles, Preuves, Connaissance & Rapports
// ---------------------------------------------------------------------------

/// Nature d'artefact versionné pour `GetVersionDiff` et `ListVersionUsages`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum VersionArtifactKind {
    /// Workflow compilé.
    Workflow,
    /// Skill réutilisable.
    Skill,
    /// Rôle composé.
    Role,
    /// Automatisation F019.
    Automation,
}

/// Format d'export ou de rapport pris en charge (`report_snapshots.format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReportFormat {
    /// Document JSON canonique.
    Json,
    /// Document Markdown structuré.
    Markdown,
    /// Document HTML autonome expurgé.
    Html,
}

/// Nature d'usage d'un reçu de discovery (`discovery_uses.use_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiscoveryUseKind {
    /// Autorisation préalable avant création/mutation.
    Authorization,
    /// Observation de l'objet créé.
    CreationObservation,
    /// Revalidation en fin de traitement.
    CompletionRevalidation,
}

/// Nature de source d'un snapshot F009 (`source_snapshots.source_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SourceSnapshotKind {
    /// Arbre Git cohérent.
    GitSnapshot,
    /// Capture de ressource documentaire.
    ResourceSnapshot,
    /// Capture de fichier local.
    FileSnapshot,
    /// Version de registre immuable.
    RegistryVersion,
}

/// Cohérence d'une capture de snapshot (`source_snapshots.consistency`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SnapshotConsistency {
    /// Cohérence atomique garantie par arbre Git.
    GitTreeCoherent,
    /// Cohérence atomique observée sur système de fichiers.
    AtomicFsCoherent,
    /// Cohérence garantie par version immuable.
    ImmutableVersionCoherent,
    /// Cohérence non vérifiée.
    Unverified,
    /// Incohérence observée pendant la capture.
    Inconsistent,
}

/// Catégorie d'espace de travail (`workspaces.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkspaceKind {
    /// Worktree Git géré.
    GitWorktree,
    /// Répertoire local hors Git.
    Directory,
    /// Portée documentaire connectée.
    DocumentScope,
}

/// État d'un espace de travail (`workspaces.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkspaceState {
    /// Espace actif.
    Active,
    /// Espace périmé à rafraîchir.
    Stale,
    /// Espace retiré.
    Retired,
}

/// État d'une dépendance entre missions (`dependency_edges.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DependencyState {
    /// En attente de production par le producteur.
    Pending,
    /// Satisfaite avec preuve immuable.
    Satisfied,
    /// Bloquée.
    Blocked,
    /// Annulée.
    Cancelled,
}

/// Verdict typé d'un jugement de contrat (`RecordJudgment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum JudgmentVerdict {
    /// Contrat satisfait sur les observations vérifiées.
    Satisfied,
    /// Violation de contrat démontrée par observations.
    Violated,
    /// Observations insuffisantes pour conclure.
    Inconclusive,
    /// Issue inconnue (ne jamais convertir en succès).
    Unknown,
}

// ---------------------------------------------------------------------------
// Cycle de vie Rôles & Skills (1..18)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `CreateRoleDraft` (F007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRoleDraftPayload {
    /// Identifiant logique du rôle dans sa portée.
    pub role_id: String,
    /// Portée de registre (`global`, `project`, `repository`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Clé propriétaire de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_owner_key: Option<String>,
    /// Références de skills composant ce rôle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Contenu déclaratif complet du rôle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Provenance documentée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_ref: Option<String>,
    /// Reçu de discovery préalable éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_receipt_id: Option<DiscoveryReceiptId>,
}

/// Charge utile fermée de la commande `SaveRoleDraft` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveRoleDraftPayload {
    /// Identifiant logique du rôle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_id: Option<String>,
    /// Skills mis à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// Contenu déclaratif complet (même invalide, sauvegardé sous révision).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Motif de sauvegarde.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `ValidateRole` (F007/F008).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateRolePayload {
    /// Identifiant du brouillon si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant logique de l'artefact (TUI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Version ou révision ciblée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Profil de contrat appliqué.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_profile: Option<String>,
}

/// Charge utile fermée de la commande `PublishRoleVersion` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishRoleVersionPayload {
    /// Brouillon source si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant logique du rôle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Version attendue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Empreinte SHA-256 exacte des entrées validées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_digest: Option<Sha256Digest>,
    /// Rapport d'évaluation applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_report_id: Option<String>,
    /// Reçu de discovery préalable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_receipt_id: Option<DiscoveryReceiptId>,
    /// Portée de publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Motif de publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `DeprecateRoleVersion` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeprecateRoleVersionPayload {
    /// Identifiant de version dans le registre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_version_id: Option<RegistryVersionId>,
    /// Identifiant logique du rôle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Version exacte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Motif de dépréciation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Version de remplacement recommandée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_version_id: Option<RegistryVersionId>,
}

/// Charge utile fermée de la commande `RevokeRoleVersion` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeRoleVersionPayload {
    /// Identifiant de version dans le registre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_version_id: Option<RegistryVersionId>,
    /// Identifiant logique du rôle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Version exacte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Motif de révocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Politique applicable aux versions déjà engagées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_policy: Option<String>,
}

/// Requête fermée `GetRoleDraft` (F007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetRoleDraftQuery {
    /// Identifiant du brouillon de rôle.
    pub draft_id: String,
}

/// Requête fermée `GetRoleVersion` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetRoleVersionQuery {
    /// Identifiant exact de version de registre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_version_id: Option<RegistryVersionId>,
    /// Identifiant logique du rôle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_id: Option<String>,
    /// Numéro exact de version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

/// Requête fermée `SearchRoles` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchRolesQuery {
    /// Terme de recherche optionnel (vide = liste dans la portée).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Filtre de portée optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Filtre par statut (`draft`, `validated`, `published`, `deprecated`, `revoked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Charge utile fermée de la commande `CreateSkillDraft` (F007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSkillDraftPayload {
    /// Identifiant logique du skill dans sa portée.
    pub skill_id: String,
    /// Portée de registre (`global`, `project`, `repository`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Clé propriétaire de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_owner_key: Option<String>,
    /// Contenu complet du skill.
    pub content: String,
    /// Référence de contrat associé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_ref: Option<String>,
    /// Provenance documentée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_ref: Option<String>,
    /// Reçu de discovery préalable éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_receipt_id: Option<DiscoveryReceiptId>,
}

/// Charge utile fermée de la commande `SaveSkillDraft` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveSkillDraftPayload {
    /// Identifiant logique du skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// Contenu mis à jour du skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Référence de contrat mise à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_ref: Option<String>,
    /// Motif de sauvegarde.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `ValidateSkill` (F007/F008).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateSkillPayload {
    /// Brouillon ciblé si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant logique du skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Version ou révision ciblée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Profil de contrat appliqué.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_profile: Option<String>,
}

/// Charge utile fermée de la commande `PublishSkillVersion` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishSkillVersionPayload {
    /// Brouillon source si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant logique du skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Version attendue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Empreinte SHA-256 exacte des entrées validées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_digest: Option<Sha256Digest>,
    /// Rapport d'évaluation applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_report_id: Option<String>,
    /// Reçu de discovery préalable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_receipt_id: Option<DiscoveryReceiptId>,
    /// Portée de publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Motif de publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `DeprecateSkillVersion` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeprecateSkillVersionPayload {
    /// Identifiant de version dans le registre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_version_id: Option<RegistryVersionId>,
    /// Identifiant logique du skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Version exacte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Motif de dépréciation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Version de remplacement recommandée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_version_id: Option<RegistryVersionId>,
}

/// Charge utile fermée de la commande `RevokeSkillVersion` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeSkillVersionPayload {
    /// Identifiant de version dans le registre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_version_id: Option<RegistryVersionId>,
    /// Identifiant logique du skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Version exacte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Motif de révocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Politique applicable aux versions déjà engagées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_policy: Option<String>,
}

/// Requête fermée `GetSkillDraft` (F007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetSkillDraftQuery {
    /// Identifiant du brouillon de skill.
    pub draft_id: String,
}

/// Requête fermée `GetSkillVersion` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetSkillVersionQuery {
    /// Identifiant exact de version de registre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_version_id: Option<RegistryVersionId>,
    /// Identifiant logique du skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// Numéro exact de version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

/// Requête fermée `SearchSkills` (F007).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchSkillsQuery {
    /// Terme de recherche optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Filtre de portée optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Filtre par statut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Projection commune d'un brouillon de registre (`registry_drafts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryDraftProjection {
    /// Identifiant unique du brouillon.
    pub draft_id: String,
    /// Nature (`skill` ou `role`).
    pub entry_kind: String,
    /// Portée (`global`, `project`, `repository`).
    pub scope_kind: ScopeKind,
    /// Clé propriétaire de portée (`namespace`).
    pub namespace: String,
    /// Identifiant logique de l'entrée.
    pub entry_id: String,
    /// Empreinte SHA-256 du contenu.
    pub content_hash: Sha256Digest,
    /// Contenu complet du brouillon si autorisé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Rapport de validation éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_report_id: Option<String>,
    /// Révision courante.
    pub revision: u64,
}

/// Référence exacte de la politique modèle déclarée dans un rôle publié.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(deny_unknown_fields)]
pub struct RoleModelPolicyRef {
    /// Identifiant de politique dans le namespace du rôle.
    pub id: String,
    /// Version de politique exigée par ce rôle.
    #[ts(type = "number")]
    pub version: u64,
}

/// Exigences modèle déclarées par une version exacte de rôle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(deny_unknown_fields)]
pub struct RoleModelPolicyProjection {
    /// Politique versionnée de référence.
    pub policy_ref: RoleModelPolicyRef,
    /// Capacités demandées par le rôle.
    pub required_capabilities: Vec<String>,
    /// Le rôle permet un repli sous réserve des autres politiques applicables.
    pub fallback_allowed: bool,
}

/// Projection commune d'une version immuable de registre (`registry_versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryVersionProjection {
    /// Identifiant unique de la version dans le registre.
    pub version_id: RegistryVersionId,
    /// Nature (`skill` ou `role`).
    pub entry_kind: String,
    /// Portée (`global`, `project`, `repository`).
    pub scope_kind: ScopeKind,
    /// Espace de noms de portée.
    pub namespace: String,
    /// Identifiant logique de l'entrée.
    pub id: String,
    /// Numéro de version exact.
    pub version: u32,
    /// Version de schéma.
    pub schema_version: u32,
    /// Empreinte SHA-256 du contenu immuable.
    pub content_hash: Sha256Digest,
    /// État de publication (`published`, `deprecated`, `revoked`).
    pub status: PublishedVersionState,
    /// Principal auteur.
    pub author_principal_id: String,
    /// Reçu de discovery préalable.
    pub discovery_receipt_id: DiscoveryReceiptId,
    /// Rapport d'évaluation qualifiant la version.
    pub evaluation_report_id: String,
    /// Horodatage UTC de publication (millisecondes).
    pub published_at_ms: i64,
    /// Politique déclarée dans le contenu vérifié d'un rôle publié ou déprécié, si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy: Option<RoleModelPolicyProjection>,
}

/// Entrée résumée de recherche de skill ou de rôle (`SearchSkills` / `SearchRoles`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrySearchItem {
    /// Identifiant logique de l'entrée.
    pub id: String,
    /// Identifiant de brouillon si l'entrée est un brouillon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Identifiant de version publiée si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    /// Numéro de version exact (0 pour un brouillon non publié).
    pub version: u32,
    /// Espace de noms / portée.
    pub namespace: String,
    /// Statut de cycle de vie (`draft`, `validated`, `published`, `deprecated`, `revoked`).
    pub status: String,
    /// Révision courante.
    pub revision: u64,
}

/// Réponse fermée commune pour `SearchSkills` et `SearchRoles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrySearchResponse {
    /// Résultats visibles dans la portée.
    pub items: Vec<RegistrySearchItem>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// Évaluations, Diff, Usages & Exports (19..24)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `RequestSkillEvaluation` (F007/F008).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestSkillEvaluationPayload {
    /// Brouillon évalué si évaluation pré-publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Version publiée évaluée si ré-évaluation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_version_id: Option<RegistryVersionId>,
    /// Empreinte exacte du contenu évalué.
    pub content_digest: Sha256Digest,
    /// Référence du corpus d'évaluation.
    pub corpus_ref: String,
    /// Graine déterministe optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Mode autorisé (soumis à admission et budget communs).
    pub mode: String,
    /// Budget maximal en micro-dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
}

/// Requête fermée `GetEvaluationReport` (F007/F008).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetEvaluationReportQuery {
    /// Identifiant exact du rapport d'évaluation.
    pub evaluation_report_id: String,
}

/// Projection d'un rapport d'évaluation (`evaluation_reports`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationReportProjection {
    /// Identifiant unique du rapport.
    pub evaluation_report_id: String,
    /// Catégorie du sujet évalué.
    pub subject_kind: String,
    /// Identifiant du sujet évalué.
    pub subject_id: String,
    /// Contrôles exigés.
    pub required_checks: String,
    /// Politique de juge appliquée.
    pub judge_policy: String,
    /// Résultat agrégé (`passed`, `failed`, `inconclusive`).
    pub result: String,
    /// Empreinte SHA-256 du rapport complet.
    pub content_hash: Sha256Digest,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `GetVersionDiff` (F007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetVersionDiffQuery {
    /// Nature d'artefact (`workflow`, `skill`, `role`, `automation`).
    pub kind: VersionArtifactKind,
    /// Première référence exacte (jamais d'alias `latest`).
    pub left_ref: String,
    /// Seconde référence exacte.
    pub right_ref: String,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Entrée de différence entre deux versions d'artefact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionDiffEntry {
    /// Champ ou section structurée modifiée.
    pub path: String,
    /// Nature (`added`, `removed`, `modified`).
    pub change_kind: String,
    /// Extrait avant changement si présent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Extrait après changement si présent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// Réponse fermée `GetVersionDiff` (F007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionDiffResponse {
    /// Nature d'artefact comparé.
    pub kind: VersionArtifactKind,
    /// Première référence effectivement comparée.
    pub left_ref: String,
    /// Seconde référence effectivement comparée.
    pub right_ref: String,
    /// Changements paginés.
    pub entries: Vec<VersionDiffEntry>,
    /// Lignes de diff unifié optionnelles pour affichage direct (TUI/GUI).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    /// Sections manquantes ou indisponibles.
    pub missing_sections: Vec<String>,
    /// Indique si le diff a été tronqué.
    pub truncated: bool,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `ListVersionUsages` (F007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListVersionUsagesQuery {
    /// Nature d'artefact versionné.
    pub kind: VersionArtifactKind,
    /// Identifiant exact de version.
    pub version_id: String,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Usage observé d'une version immuable (run, rôle, workflow ou mission).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionUsageItem {
    /// Catégorie du consommateur (`run`, `role`, `workflow`, `mission`, `automation`).
    pub consumer_kind: String,
    /// Identifiant exact du consommateur.
    pub consumer_id: String,
    /// État du consommateur.
    pub consumer_state: String,
    /// Projet propriétaire si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

/// Réponse fermée `ListVersionUsages` (F007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListVersionUsagesResponse {
    /// Usages recensés.
    pub items: Vec<VersionUsageItem>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Charge utile fermée de la commande `ExportBundle` (F007/F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportBundlePayload {
    /// Référence exacte de la version à exporter.
    pub target_ref: TypedRef,
    /// Format demandé (`json`, `markdown`, `html`).
    pub format: ReportFormat,
    /// Portée autorisée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Inclure les dépendances versionnées résolues.
    #[serde(default)]
    pub include_dependencies: bool,
}

/// Charge utile fermée de la commande `ExportReport` (F007/F016).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportReportPayload {
    /// Identifiant exact du rapport si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_id: Option<String>,
    /// Format d'export demandé (`json`, `markdown`, `html`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<ReportFormat>,
    /// Inclure les références de preuves autorisées.
    #[serde(default)]
    pub include_evidence_refs: bool,
}

// ---------------------------------------------------------------------------
// Canal worker authentifié uniquement : RecordClaim / RecordObservation / RecordJudgment (25..27)
// ---------------------------------------------------------------------------

/// Nature du snapshot porté par `ClaimSnapshotRef` (`expected-test-execution.schema.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ClaimSnapshotKind {
    /// Arbre Git cohérent (`capture_consistency=git_tree_coherent`).
    GitTree,
    /// Toute autre entrée de `source_snapshots` (Git dirty, `file_snapshot`, `resource_snapshot`).
    SourceSnapshot,
    /// Révision immuable de données `AutomationDataRevision`.
    DataSnapshot,
}

/// Référence immuable de snapshot dans `ClaimSubjectRef` (`expected-test-execution.schema.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimSnapshotRef {
    /// Catégorie du snapshot (`git_tree`, `source_snapshot`, `data_snapshot`).
    pub kind: ClaimSnapshotKind,
    /// Identifiant résolu du snapshot.
    pub id: String,
    /// Empreinte SHA-256 hexadécimale minuscule (64 caractères) du manifeste canonique.
    pub sha256: String,
}

/// Sujet typé référencé par un claim ou un jugement (`expected-test-execution.schema.json#/$defs/subject`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimSubjectRef {
    /// Identifiant exact du sujet (ex. `candidate-7`).
    pub subject_id: String,
    /// Révision exacte du sujet.
    pub subject_revision: u64,
    /// Identifiant de la portée.
    pub scope_id: String,
    /// Révision exacte de la portée.
    pub scope_revision: u64,
    /// Référence immuable du snapshot associé.
    pub snapshot_ref: ClaimSnapshotRef,
}

/// Référence exacte d'expectation vérifiable (`expected-test-execution.schema.json#/$defs/exact_ref`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExactExpectationRef {
    /// Identifiant de l'expectation (ex. `workspace-tests`).
    pub id: String,
    /// Numéro de version exact (>= 1).
    pub version: u64,
    /// Empreinte SHA-256 hexadécimale minuscule (64 caractères) du manifeste canonique.
    pub sha256: String,
}

/// Référence fermée de prédicat observable v1 (`process.exit_code` ou `test.expectation_satisfied`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservablePredicateRef {
    /// Nom canonique du prédicat (`process.exit_code` ou `test.expectation_satisfied`).
    pub id: String,
    /// Version du prédicat (vaut `1` en V1).
    pub version: u32,
}

/// Proposition observable fermée V1 (`contract-claim.schema.json`), couplant strictement
/// chaque prédicat au type de sa valeur déclarée.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObservableClaimProposition {
    /// Prédicat fermé `process.exit_code` (version 1) -> code de sortie `i32`.
    ProcessExitCode {
        /// Référence exacte de l'expectation.
        expectation_ref: ExactExpectationRef,
        /// Identifiant de binding d'exécution.
        execution_binding_id: String,
        /// Code de sortie entier déclaré (`i32`).
        asserted_value: i32,
    },
    /// Prédicat fermé `test.expectation_satisfied` (version 1) -> booléen `bool`.
    TestExpectationSatisfied {
        /// Référence exacte de l'expectation.
        expectation_ref: ExactExpectationRef,
        /// Identifiant de binding d'exécution.
        execution_binding_id: String,
        /// Satisfaction booléenne déclarée.
        asserted_value: bool,
    },
}

/// Proposition fermée portée par un `RecordClaim` (`contract-claim.schema.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClaimProposition {
    /// Proposition observable fermée V1 (`process.exit_code` v1 ou `test.expectation_satisfied` v1).
    Observable(ObservableClaimProposition),
    /// Déclaration qualitative (toujours évaluée `unknown` pour sa vérité observable).
    Qualitative,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RawClaimProposition {
    Observable {
        predicate_ref: ObservablePredicateRef,
        expectation_ref: ExactExpectationRef,
        execution_binding_id: String,
        asserted_value: serde_json::Value,
    },
    // Variante struct vide requise pour que `#[serde(deny_unknown_fields)]`
    // rejette tout champ inconnu sur `{"kind":"qualitative", ...}` (limitation serde sur variante unité).
    Qualitative {},
}

impl Serialize for ClaimProposition {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let raw = match self {
            Self::Observable(ObservableClaimProposition::ProcessExitCode {
                expectation_ref,
                execution_binding_id,
                asserted_value,
            }) => RawClaimProposition::Observable {
                predicate_ref: ObservablePredicateRef {
                    id: String::from("process.exit_code"),
                    version: 1,
                },
                expectation_ref: expectation_ref.clone(),
                execution_binding_id: execution_binding_id.clone(),
                asserted_value: serde_json::Value::from(*asserted_value),
            },
            Self::Observable(ObservableClaimProposition::TestExpectationSatisfied {
                expectation_ref,
                execution_binding_id,
                asserted_value,
            }) => RawClaimProposition::Observable {
                predicate_ref: ObservablePredicateRef {
                    id: String::from("test.expectation_satisfied"),
                    version: 1,
                },
                expectation_ref: expectation_ref.clone(),
                execution_binding_id: execution_binding_id.clone(),
                asserted_value: serde_json::Value::from(*asserted_value),
            },
            Self::Qualitative => RawClaimProposition::Qualitative {},
        };
        raw.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ClaimProposition {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawClaimProposition::deserialize(deserializer)?;
        match raw {
            RawClaimProposition::Qualitative {} => Ok(Self::Qualitative),
            RawClaimProposition::Observable {
                predicate_ref,
                expectation_ref,
                execution_binding_id,
                asserted_value,
            } => match (predicate_ref.id.as_str(), predicate_ref.version) {
                ("process.exit_code", 1) => {
                    let code = asserted_value
                        .as_i64()
                        .and_then(|v| i32::try_from(v).ok())
                        .ok_or_else(|| {
                            de::Error::custom(
                                "process.exit_code v1 exige un entier i32 pour asserted_value",
                            )
                        })?;
                    Ok(Self::Observable(
                        ObservableClaimProposition::ProcessExitCode {
                            expectation_ref,
                            execution_binding_id,
                            asserted_value: code,
                        },
                    ))
                }
                ("test.expectation_satisfied", 1) => {
                    let satisfied = asserted_value.as_bool().ok_or_else(|| {
                        de::Error::custom(
                            "test.expectation_satisfied v1 exige un booléen pour asserted_value",
                        )
                    })?;
                    Ok(Self::Observable(
                        ObservableClaimProposition::TestExpectationSatisfied {
                            expectation_ref,
                            execution_binding_id,
                            asserted_value: satisfied,
                        },
                    ))
                }
                (id, version) => Err(de::Error::custom(format!(
                    "Prédicat observable non reconnu ou version invalide : {id}@{version}"
                ))),
            },
        }
    }
}

/// Charge utile fermée de la commande worker-only `RecordClaim` (F008/F016, R7).
///
/// Correspond à `contract-claim.schema.json` sans `claim_id` ni `author_ref`,
/// qui sont attribués côté serveur depuis le canal worker authentifié.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordClaimPayload {
    /// Version de schéma du claim (`unleash.contract-claim.v1`).
    pub schema_version: String,
    /// Sujet visé par la déclaration (`SubjectRef`).
    pub subject: ClaimSubjectRef,
    /// Énoncé textuel informatif (ne produit aucun prédicat exécutable).
    pub statement: String,
    /// Proposition typée (observable fermée V1 ou qualitative).
    pub proposition: ClaimProposition,
    /// Identifiants d'observations candidats invoqués (clé requise par `contract-claim.schema.json`).
    pub observation_ids: Vec<String>,
    /// Run associé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Action associée si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<ActionId>,
}

/// Charge utile fermée de la commande worker-only `RecordObservation` (F008/F016, R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordObservationPayload {
    /// Identifiant de l'adaptateur du harness ayant produit l'observation.
    pub adapter_id: String,
    /// Provenance vérifiable de l'adaptateur.
    pub adapter_provenance: String,
    /// Action observée si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<ActionId>,
    /// Run observé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Référence de snapshot observé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<String>,
    /// Version de schéma d'observation.
    pub schema_version: u32,
    /// Empreinte SHA-256 du contenu d'observation.
    pub content_hash: Sha256Digest,
    /// Horodatage UTC d'observation (millisecondes).
    pub observed_at_ms: i64,
    /// Résumé factuel non prescriptif.
    pub summary: String,
    /// Données factuelles structurées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Charge utile fermée de la commande worker-only `RecordJudgment` (F008/F016, R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordJudgmentPayload {
    /// Référence exacte du contrat évalué.
    pub contract_ref: TypedRef,
    /// Sujet jugé.
    pub subject: ClaimSubjectRef,
    /// Verdict formel.
    pub verdict: JudgmentVerdict,
    /// Observations vérifiées prises en compte.
    pub observation_ids: Vec<EvidenceId>,
    /// Claims examinés (jamais promus au rang d'observation).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claim_ids: Vec<EvidenceId>,
    /// Motif explicite du jugement.
    pub reason: String,
    /// Référence d'autorité ayant émis le jugement.
    pub authority_ref: String,
    /// Run associé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Action associée si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<ActionId>,
}

// ---------------------------------------------------------------------------
// Découverte, Dépendances, Index, Snapshots, Workspaces & Connaissance (28..36)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `AttachDiscoveryReceipt` (F008/F009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachDiscoveryReceiptPayload {
    /// Reçu de discovery immuable à rattacher.
    pub discovery_receipt_id: DiscoveryReceiptId,
    /// Nature d'usage (`authorization`, `creation_observation`, `completion_revalidation`).
    pub use_kind: DiscoveryUseKind,
    /// Usage prédécesseur éventuel dans la chaîne de provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_use_id: Option<String>,
    /// Action associée éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<ActionId>,
    /// Catégorie de la cible.
    pub target_kind: String,
    /// Identifiant exact de la cible.
    pub target_id: String,
    /// Version exacte de la cible si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    /// Empreinte de la cible si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_digest: Option<Sha256Digest>,
    /// Curseur observé avant effet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_cursor: Option<serde_json::Value>,
    /// Curseur observé après effet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_cursor: Option<serde_json::Value>,
}

/// Charge utile fermée de la commande `RequestDependency` (F008/F009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestDependencyPayload {
    /// Mission productrice attendue.
    pub producer_mission_id: MissionId,
    /// Mission consommatrice (distincte du producteur).
    pub consumer_mission_id: MissionId,
    /// Ressource ou livrable attendu.
    pub expected_resource_ref: String,
    /// Condition structurée de satisfaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<serde_json::Map<String, serde_json::Value>>,
    /// Motif de la dépendance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Requête fermée `GetDependency` (F009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetDependencyQuery {
    /// Identifiant de l'arête de dépendance.
    pub dependency_id: String,
}

/// Projection d'une dépendance entre missions (`dependency_edges`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyProjection {
    /// Identifiant unique de la dépendance.
    pub dependency_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Mission productrice.
    pub producer_mission_id: MissionId,
    /// Mission consommatrice.
    pub consumer_mission_id: MissionId,
    /// Ressource attendue.
    pub expected_resource_ref: String,
    /// Condition structurée.
    pub condition: serde_json::Value,
    /// État courant.
    pub state: DependencyState,
    /// Preuve immuable de satisfaction si satisfaite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satisfied_evidence_id: Option<EvidenceId>,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

/// Requête fermée `ListDependencies` (F009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDependenciesQuery {
    /// Filtre par mission productrice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer_mission_id: Option<MissionId>,
    /// Filtre par mission consommatrice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumer_mission_id: Option<MissionId>,
    /// Filtre par état.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<DependencyState>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `ListDependencies` (F009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDependenciesResponse {
    /// Dépendances visibles dans la portée.
    pub items: Vec<DependencyProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Charge utile fermée de la commande `RebuildIndex` (F009/F018).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebuildIndexPayload {
    /// Portée de reconstruction (`all`, `project`, `snapshot`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Snapshot exact à indexer si ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// Profil d'analyseurs explicite optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analyzer_profile: Option<serde_json::Map<String, serde_json::Value>>,
    /// Motif de la reconstruction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Requête fermée `GetSnapshot` (F009 — distinct de `GetStateSnapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetSnapshotQuery {
    /// Identifiant exact du snapshot source.
    pub snapshot_id: String,
}

/// Projection d'un snapshot source (`source_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSnapshotProjection {
    /// Identifiant unique du snapshot.
    pub snapshot_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Catégorie de source.
    pub source_kind: SourceSnapshotKind,
    /// Référence source exacte.
    pub source_ref: String,
    /// Empreinte SHA-256 du contenu capturé.
    pub content_digest: Sha256Digest,
    /// Génération monotone (>= 1).
    pub generation: u64,
    /// Niveau de cohérence observé.
    pub consistency: SnapshotConsistency,
    /// Empreinte du manifeste stocké si présent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_object_hash: Option<Sha256Digest>,
    /// Révision de politique observée.
    pub policy_revision: u64,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC d'observation (millisecondes).
    pub observed_at_ms: i64,
    /// Échéance de rétention si définie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_until_ms: Option<i64>,
    /// État (`live` ou `tombstone`).
    pub state: String,
}

/// Requête fermée `GetWorkspace` (F009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorkspaceQuery {
    /// Identifiant unique de l'espace de travail.
    pub workspace_id: String,
}

/// Projection d'un espace de travail (`workspaces`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceProjection {
    /// Identifiant unique de l'espace de travail.
    pub workspace_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Nature (`git_worktree`, `directory`, `document_scope`).
    pub kind: WorkspaceKind,
    /// Worktree lié si `kind == git_worktree`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// Identifiant de dépôt si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// Chemin racine canonique.
    pub root_path: String,
    /// Snapshot actif éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_snapshot_id: Option<String>,
    /// Statut / état (`active`, `stale`, `retired`).
    pub status: WorkspaceState,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

/// Requête fermée `ListWorkspaces` (F009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListWorkspacesQuery {
    /// Filtre par état optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<WorkspaceState>,
    /// Filtre par nature optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<WorkspaceKind>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `ListWorkspaces` (F009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListWorkspacesResponse {
    /// Espaces de travail visibles.
    pub items: Vec<WorkspaceProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `SearchKnowledge` (F009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchKnowledgeQuery {
    /// Terme ou motif de recherche.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Filtre par catégories d'entrées de connaissance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<String>>,
    /// Filtre de fraîcheur minimale (`fresh`, `stale`, `any`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Provenance typée et observée d'une entrée de connaissance (`SearchKnowledgeResponse`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeEntryProvenance {
    /// Catégorie de source (`source_snapshot`, `workspace`, `discovery_receipt`, `registry_entry`).
    pub source_kind: String,
    /// Référence exacte de la source.
    pub source_ref: String,
    /// Empreinte propre de la source lorsqu'elle est observée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// Horodatage UTC d'observation propre à la source (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<i64>,
    /// Cohérence observée (`git_tree_coherent`, `atomic_fs_coherent`, `immutable_version_coherent`, `recorded`, `unverified`, `inconsistent`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consistency: Option<String>,
    /// Méthode ou analyseur ayant produit l'observation, si présent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Portée d'accès observée (`project:<uuid>`, `global`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_scope: Option<String>,
}

/// Entrée de connaissance partagée avec provenance et fraîcheur (`SearchKnowledgeResponse`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeEntryItem {
    /// Identifiant de l'entrée.
    pub entry_id: String,
    /// Nature (`symbol`, `relation`, `document`, `snapshot`, `artifact`).
    pub kind: String,
    /// Libellé ou nom qualifié.
    pub title: String,
    /// Niveau de fraîcheur (`fresh`, `stale`, `unknown`).
    pub freshness: String,
    /// Niveau de confiance (`verified`, `inferred`, `unverified`).
    pub confidence: String,
    /// Provenance exacte (snapshot ou ressource).
    pub provenance_ref: String,
    /// Métadonnées de provenance typées et datées propres à l'entrée (D009-02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<KnowledgeEntryProvenance>,
}

/// Réponse fermée `SearchKnowledge` (F009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchKnowledgeResponse {
    /// Entrées trouvées dans la portée autorisée.
    pub items: Vec<KnowledgeEntryItem>,
    /// Génération d'index active utilisée pour la recherche.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_generation_id: Option<String>,
    /// Couverture globale calculée par l'index (`complete`, `partial`, `stale`, `unavailable`, D009-01).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_status: Option<String>,
    /// État global de fraîcheur d'index (`fresh`, `stale`, `unavailable`, D009-01).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness_status: Option<String>,
    /// Limites explicites lorsque la couverture ou fraîcheur n'est pas complète (D009-01).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limitations: Vec<String>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// Rapports, Activité, Preuves & Événements (37..43)
// ---------------------------------------------------------------------------

/// Sujet ciblé par `CreateReportSnapshot` (`F016/interfaces.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSubjectRef {
    /// Catégorie du sujet (`project`, `mission`, `run`, `goal`, `automation`).
    pub kind: String,
    /// Identifiant exact du sujet.
    pub id: String,
}

/// Charge utile fermée de la commande `CreateReportSnapshot` (F003/F016).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReportSnapshotPayload {
    /// Sujet structuré (`F016/interfaces.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<ReportSubjectRef>,
    /// Frontière transactionnelle demandée (`current_transactional_snapshot` en V1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<String>,
    /// Indique si un résumé dérivé par modèle est explicitement demandé (`false` par défaut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_model_summary: Option<bool>,
    /// Portée résumée du rapport (`project`, `run`, `mission`, `automation`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Catégorie exacte du sujet (forme plate optionnelle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_kind: Option<String>,
    /// Identifiant exact du sujet (forme plate optionnelle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    /// Format cible (`json`, `markdown`, `html`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<ReportFormat>,
    /// Sections explicitement demandées.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<String>,
    /// Budget maximal si un résumé dérivé est demandé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
}

/// Requête fermée `GetReportSnapshot` (F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetReportSnapshotQuery {
    /// Identifiant immuable du rapport.
    pub report_id: String,
}

/// Ligne structurée de résultat par item dans un rapport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportRowProjection {
    /// Clé fonctionnelle de ligne.
    pub key: String,
    /// Verdict factuel (`ObservedSuccess`, `ObservedFailure`, `OutcomeUnknown`, etc.).
    pub verdict: String,
    /// Référence de preuve immuable associée si disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
}

/// Projection d'un rapport immuable (`report_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSnapshotProjection {
    /// Identifiant unique du rapport.
    pub report_id: String,
    /// Projet propriétaire éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Catégorie du sujet.
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Portée lisible.
    pub scope: String,
    /// Titre du rapport.
    pub title: String,
    /// Statut de complétude (`complete`, `partial`).
    pub status: String,
    /// Version de schéma du rapport.
    pub schema_version: u32,
    /// Frontière transactionnelle (`current_transactional_snapshot`).
    pub boundary: String,
    /// Flux d'événements du watermark de capture.
    pub as_of_stream_id: StreamId,
    /// Numéro de séquence du watermark de capture.
    pub as_of_sequence: Sequence,
    /// Révision de politique d'accès appliquée.
    pub access_policy_revision: u64,
    /// Format du rapport.
    pub format: ReportFormat,
    /// Sections structurées du rapport.
    pub sections: serde_json::Value,
    /// Résultats ligne par ligne lorsqu'applicables.
    pub rows: Vec<ReportRowProjection>,
    /// Sources manquantes ou purgées déclarées explicitement.
    pub missing_sources: Vec<String>,
    /// Empreinte SHA-256 du contenu scellé.
    pub content_hash: Sha256Digest,
    /// Principal créateur.
    pub created_by_principal_id: String,
    /// Reçu de commande immuable.
    pub command_receipt_id: ReceiptId,
    /// Révision de projection.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Requête fermée `ListReports` (F016).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListReportsQuery {
    /// Filtre par catégorie de sujet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_kind: Option<String>,
    /// Filtre par identifiant de sujet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    /// Filtre par format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<ReportFormat>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Résumé d'un rapport dans `ListReportsResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSummaryItem {
    /// Identifiant du rapport.
    pub report_id: String,
    /// Titre lisible.
    pub title: String,
    /// Portée.
    pub scope: String,
    /// Statut.
    pub status: String,
    /// Verdict agrégé optionnel pour affichage synthétique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// Synthèse de coût estimé/engagé/confirmé si disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_summary: Option<String>,
    /// Format.
    pub format: ReportFormat,
    /// Révision.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
}

/// Réponse fermée `ListReports` (F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListReportsResponse {
    /// Liste des rapports visibles.
    pub items: Vec<ReportSummaryItem>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `CompareReports` (F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompareReportsQuery {
    /// Premier rapport immuable comparé.
    pub left_report_id: String,
    /// Second rapport immuable comparé.
    pub right_report_id: String,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Changement observé entre deux rapports immuables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportDiffEntry {
    /// Section ou clé de ligne comparée.
    pub key: String,
    /// Verdict à gauche.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_verdict: Option<String>,
    /// Verdict à droite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_verdict: Option<String>,
    /// Résumé factuel de l'écart.
    pub summary: String,
}

/// Réponse fermée `CompareReports` (F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompareReportsResponse {
    /// Premier rapport comparé.
    pub left_report_id: String,
    /// Second rapport comparé.
    pub right_report_id: String,
    /// Écarts paginés.
    pub entries: Vec<ReportDiffEntry>,
    /// Sections absentes ou purgées.
    pub missing_sections: Vec<String>,
    /// Indique si la comparaison est tronquée.
    pub truncated: bool,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `GetActivitySnapshot` (F016).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetActivitySnapshotQuery {
    /// Filtre run optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Filtre mission optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Limite du nombre d'entrées récentes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Réponse fermée `GetActivitySnapshot` (F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetActivitySnapshotResponse {
    /// Flux d'événements du snapshot.
    pub stream_id: StreamId,
    /// Séquence maximale incluse.
    pub sequence: Sequence,
    /// Nombre de runs actifs.
    pub active_runs: u64,
    /// Nombre de terminaux actifs.
    pub active_terminals: u64,
    /// Nombre d'actions en issue inconnue à réconcilier.
    pub unknown_outcome_actions: u64,
    /// Événements récents bornés.
    pub recent_events: Vec<EventEnvelope>,
}

/// Requête fermée `ReadEvidence` (F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadEvidenceQuery {
    /// Identifiant de la pièce de preuve immuable.
    pub evidence_id: EvidenceId,
    /// Décalage de lecture borné en octets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Nombre maximal d'octets demandés.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u32>,
}

/// Réponse fermée `ReadEvidence` (F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadEvidenceResponse {
    /// Identifiant unique de la preuve.
    pub evidence_id: EvidenceId,
    /// Nature (`observation`, `claim`, `judgment`).
    pub kind: String,
    /// Action liée si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<ActionId>,
    /// Run lié si présent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Référence de snapshot éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<String>,
    /// Empreinte SHA-256 de l'objet de preuve.
    pub object_hash: Sha256Digest,
    /// Producteur authentifié.
    pub producer_id: String,
    /// Horodatage UTC d'observation (millisecondes).
    pub observed_at_ms: i64,
    /// Disponibilité (`available`, `purged`, `unavailable`).
    pub availability: String,
    /// Résumé lisible.
    pub summary: String,
    /// Format du bloc retourné (`application/json`, `text/plain`, etc.).
    pub media_type: String,
    /// Taille totale en octets.
    pub total_bytes: u64,
    /// Décalage de départ du bloc.
    pub offset: u64,
    /// Contenu textuel ou base64 borné si disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Indique s'il reste des octets à lire.
    pub has_more: bool,
}

/// Requête fermée `SearchEvents` (F016).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchEventsQuery {
    /// Filtre par type d'événement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_type: Option<String>,
    /// Filtre par agrégat ciblé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_id: Option<uuid::Uuid>,
    /// Borne inférieure exclusive de séquence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_sequence: Option<Sequence>,
    /// Borne supérieure inclusive de séquence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_sequence: Option<Sequence>,
    /// Filtre textuel optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `SearchEvents` (F016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchEventsResponse {
    /// Événements durables correspondants.
    pub items: Vec<EventEnvelope>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

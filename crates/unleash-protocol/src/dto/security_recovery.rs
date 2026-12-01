// SPDX-License-Identifier: Apache-2.0
//! DTOs fermés V1 pour les secrets (par référence opaque uniquement), approbations humaines,
//! suspensions/révocations de sujets, réconciliation d'actions et sauvegarde/restauration
//! F017/F018 (13 opérations : 12 commandes, 1 requête).

use serde::{Deserialize, Serialize};
use unleash_domain::{
    ActionId, BackupId, EvidenceId, InvocationId, ManifestId, SecretRef, Sha256Digest,
};

use crate::dto::{RevocationScope, ScopeKind};

/// Issue factuelle admise sur la commande `ReconcileAction` (F018).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReconcileActionOutcome {
    /// Succès certain et prouvé de l'effet.
    ConfirmedSuccess,
    /// Échec certain sans aucun effet externe accompli.
    ConfirmedFailureNoEffect,
    /// L'opération distante est toujours en cours d'exécution active.
    StillRunning,
    /// Conflit détecté avec un autre acteur ou une modification concurrente.
    Conflict,
    /// Issue toujours indéterminée après examen des preuves.
    Unknown,
    /// Observation locale ou distante indisponible au moment de la réconciliation.
    ObservationUnavailable,
}

// ---------------------------------------------------------------------------
// Énumérations normatives Sécurité, Secrets & Maintenance (F017/F018)
// ---------------------------------------------------------------------------

/// Décision humaine explicite sur une action `approval_required` (`ResolveActionApproval`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalDecision {
    /// Autorise l'action pour le périmètre et le digest exacts.
    Approve,
    /// Refuse définitivement l'action.
    Deny,
}

/// État durable d'une référence de secret (`secret_references.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SecretReferenceState {
    /// Session d'import ouverte en attente de remise sur le canal privé éphémère.
    PendingImport,
    /// Référence active et disponible dans le trousseau/coffre.
    Active,
    /// Coffre ou trousseau OS actuellement verrouillé.
    Locked,
    /// Révoquée localement (jeton supprimé localement).
    RevokedLocal,
    /// Révoquée localement et confirmée révoquée à distance.
    RevokedRemote,
}

/// État de révocation distante d'un secret (`secret_references.remote_revocation_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RemoteRevocationState {
    /// Non applicable pour ce type de secret.
    NotApplicable,
    /// Le fournisseur ne supporte pas la révocation distante.
    Unsupported,
    /// Révocation distante demandée, en attente de confirmation.
    Pending,
    /// Révocation distante confirmée.
    Confirmed,
    /// Échec de la demande de révocation distante.
    Failed,
}

/// Surface de saisie client autorisée pour `BeginSecretImport` (`secret_import_sessions.client_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SecretImportClientKind {
    /// Fenêtre native hors `WebView` créée par `unleash-platform` (ADR-03).
    GuiNative,
    /// Saisie masquée en terminal TUI.
    Tui,
    /// Saisie masquée en terminal CLI.
    Cli,
}

// ---------------------------------------------------------------------------
// Commandes Secrets (1..3) — ZÉRO OCTET SECRET BRUT DANS LES ENVELOPPES
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `BeginSecretImport` (F017).
///
/// Initialise uniquement la session d'import et la surface de saisie de confiance ;
/// aucun octet secret n'est transmis dans ce DTO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeginSecretImportPayload {
    /// Espace de noms logique du secret (ex. `provider`, `connector`).
    pub namespace: String,
    /// Finalité déclarée du secret (ex. `api_key`, `oauth_byo_credential`).
    pub purpose: String,
    /// Catégorie typée de secret (`api_key`, `oauth_client_credential`, `bearer_token`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_kind: Option<String>,
    /// Catégorie de cible (`provider_profile`, `connector_account`, `native_os_prompt`, etc.).
    pub target_kind: String,
    /// Identifiant de la cible si déjà connu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    /// Portée de rattachement (`user` par défaut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Identifiant de portée (`default` par défaut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Surface de saisie client attendue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_kind: Option<SecretImportClientKind>,
}

/// Charge utile fermée de la commande `SetSecretReference` (F017).
///
/// Ne porte qu'une référence opaque (`SecretRef`), jamais de valeur brute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetSecretReferencePayload {
    /// Identifiant de référence si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_ref_id: Option<String>,
    /// Référence opaque rédigée (`SecretRef([REDACTED])` en Debug/Display).
    pub opaque_secret_ref: SecretRef,
    /// Catégorie de cible liée.
    pub target_kind: String,
    /// Identifiant de cible liée.
    pub target_id: String,
    /// Portée de liaison.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Identifiant de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Motif de la liaison.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `RevokeSecretReference` (F017).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeSecretReferencePayload {
    /// Identifiant de la référence de secret à révoquer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_ref_id: Option<String>,
    /// Portée de révocation (`local_only` ou `local_and_remote`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation: Option<RevocationScope>,
    /// Motif de révocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Commandes Autorité & AI-Guard (4..7)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `ResolveActionApproval` (F017, R7).
///
/// Décision humaine autorisée sur `approval_scope` et `payload_digest` exacts ;
/// jamais émise par un modèle ni par un agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveActionApprovalPayload {
    /// Action actuellement en état `approval_required`.
    pub action_id: ActionId,
    /// Périmètre d'approbation exact présenté à l'opérateur.
    pub approval_scope: String,
    /// Empreinte SHA-256 exacte de la charge utile de l'action.
    pub payload_digest: Sha256Digest,
    /// Décision explicite (`approve` ou `deny`).
    pub decision: ApprovalDecision,
    /// Motif explicite de la décision humaine.
    pub reason: String,
}

/// Charge utile fermée de la commande `SuspendSubject` (F017, R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuspendSubjectPayload {
    /// Catégorie typée du sujet (`agent`, `principal`, `project`, `connector_account`, `provider_profile`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_kind: Option<String>,
    /// Identifiant du sujet si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    /// Portée de la suspension (`global` ou `project`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Identifiant de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Motif explicite de suspension.
    pub reason: String,
    /// Demande la propagation vers AI-Guard si négociée par `GuardPort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propagate_to_guard: Option<bool>,
}

/// Charge utile fermée de la commande `ResumeSubject` (F017, R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeSubjectPayload {
    /// Catégorie typée du sujet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_kind: Option<String>,
    /// Identifiant du sujet si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    /// Portée de la levée de suspension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Identifiant de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Motif explicite de reprise.
    pub reason: String,
    /// Demande la propagation vers AI-Guard si négociée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propagate_to_guard: Option<bool>,
}

/// Charge utile fermée de la commande `RevokeSubject` (F017).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeSubjectPayload {
    /// Catégorie typée du sujet révoqué (distincte d'une suspension réversible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_kind: Option<String>,
    /// Identifiant du sujet si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    /// Portée de révocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Identifiant de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Motif explicite de révocation.
    pub reason: String,
    /// Demande la propagation vers AI-Guard si négociée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propagate_to_guard: Option<bool>,
}

// ---------------------------------------------------------------------------
// Commandes Réconciliation, Reprise & Sauvegarde/Restauration (8..12)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `ReconcileAction` (F018).
///
/// Applique une observation factuelle autorisée ; ne relance jamais automatiquement un effet
/// dont l'issue est inconnue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileActionPayload {
    /// Action ciblée en attente de réconciliation.
    pub action_id: ActionId,
    /// Issue factuellement observée si déjà classée (`confirmed_success`, `confirmed_failure_no_effect`, `still_running`, `conflict`, `unknown`, `observation_unavailable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ReconcileActionOutcome>,
    /// Preuve immuable d'observation rattachée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_evidence_id: Option<EvidenceId>,
    /// Référence de preuve textuelle optionnelle (TUI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    /// Motif explicite de réconciliation.
    pub reason: String,
}

/// Charge utile fermée de la commande `ResolveActionOutcome` (F018).
///
/// Enregistre une disposition humaine explicite sans jamais fabriquer un faux succès.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveActionOutcomePayload {
    /// Action dont l'issue reste documentée.
    pub action_id: ActionId,
    /// Disposition humaine explicite (ex. `acknowledge_unknown`, `confirmed_external_failure`, `compensated`).
    pub disposition: String,
    /// Référence de preuve principale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    /// Preuves complémentaires.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<EvidenceId>,
    /// Motif explicite.
    pub reason: String,
}

/// Charge utile fermée de la commande `ResumeRecoveredInvocation` (F018).
///
/// Exige la neutralisation vérifiée de l'ancien exécuteur, un contexte et un budget valides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeRecoveredInvocationPayload {
    /// Invocation récupérée à reprendre.
    pub invocation_id: InvocationId,
    /// Preuve immuable de neutralisation de l'ancien exécuteur.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neutralization_evidence_id: Option<EvidenceId>,
    /// Manifeste de contexte vérifié pour la reprise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_manifest_id: Option<ManifestId>,
    /// Confirmation explicite de disponibilité de budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_verified: Option<bool>,
    /// Motif de reprise.
    pub reason: String,
}

/// Charge utile fermée de la commande `ValidateBackup` (F018).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateBackupPayload {
    /// Identifiant de sauvegarde si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_id: Option<BackupId>,
    /// Chemin autorisé du manifeste ou de la capsule de sauvegarde.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<String>,
    /// Empreinte SHA-256 attendue du manifeste.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_manifest_digest: Option<Sha256Digest>,
}

/// Charge utile fermée de la commande `RestoreBackup` (F018).
///
/// Opération administrative exclusive faisant basculer vers une nouvelle `authority_generation`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreBackupPayload {
    /// Identifiant de sauvegarde à restaurer si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_id: Option<BackupId>,
    /// Chemin autorisé du manifeste de sauvegarde.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<String>,
    /// Empreinte SHA-256 attendue du manifeste validé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_manifest_digest: Option<Sha256Digest>,
    /// Confirmation explicite de l'exclusion de maintenance et de la bascule de lignée.
    pub confirm_exclusive_recovery: bool,
    /// Motif de restauration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Requête GetSecretReferenceStatus (13)
// ---------------------------------------------------------------------------

/// Requête fermée `GetSecretReferenceStatus` (F017).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetSecretReferenceStatusQuery {
    /// Filtre par identifiant exact de référence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_ref_id: Option<String>,
    /// Filtre par espace de noms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Filtre par catégorie de cible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<String>,
    /// Filtre par identifiant de cible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    /// Filtre par portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<ScopeKind>,
    /// Filtre par identifiant de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Projection d'état d'une référence de secret (`secret_references`, zéro valeur secrète).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretReferenceStatusProjection {
    /// Identifiant stable de la référence.
    pub secret_ref_id: String,
    /// Espace de noms logique.
    pub namespace: String,
    /// Finalité déclarée.
    pub purpose: String,
    /// Catégorie du secret.
    pub secret_kind: String,
    /// Catégorie de la cible liée.
    pub target_kind: String,
    /// Identifiant de la cible liée.
    pub target_id: String,
    /// Portée de la référence.
    pub scope_kind: ScopeKind,
    /// Identifiant de portée.
    pub scope_id: String,
    /// Backend de coffre / trousseau OS utilisé.
    pub backend_kind: String,
    /// État courant de la référence.
    pub status: SecretReferenceState,
    /// Horodatage UTC de révocation locale si révoquée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_revoked_at_ms: Option<i64>,
    /// État de révocation distante (distinct de la révocation locale).
    pub remote_revocation_state: RemoteRevocationState,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

/// Réponse fermée `GetSecretReferenceStatus` (F017).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetSecretReferenceStatusResponse {
    /// Références visibles dans la portée (aucun octet de secret).
    pub items: Vec<SecretReferenceStatusProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

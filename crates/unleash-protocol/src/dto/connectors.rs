// SPDX-License-Identifier: Apache-2.0
//! DTOs fermés V1 pour les connecteurs documentaires F013 (17 opérations : 9 commandes, 8 requêtes).
//!
//! ## Garanties sécurité
//! - Aucun token d'accès, refresh token, `client_secret` ou `PKCE verifier` n'est jamais présent
//!   dans ces DTOs ; seule une référence opaque (`secret_ref_id`) est admise.
//! - Les états, politiques de révision (`revision_policy`) et cohérences de capture
//!   (`capture_consistency`) correspondent strictement au schéma `SQLite` v33.

use serde::{Deserialize, Serialize};
use unleash_domain::{EvidenceId, ReceiptId, Sha256Digest};

use crate::dto::RevocationScope;

// ---------------------------------------------------------------------------
// Énumérations normatives F013 (alignées schéma v33 + GUI/TUI)
// ---------------------------------------------------------------------------

/// Fournisseur de connecteur documentaire (`connector_accounts.provider_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConnectorProviderKind {
    /// Google Drive.
    GoogleDrive,
    /// Microsoft Graph / `OneDrive`.
    #[serde(alias = "onedrive")]
    MicrosoftGraph,
    /// Notion.
    Notion,
    /// Serveur MCP documentaire autorisé.
    Mcp,
}

/// Profil client OAuth / d'authentification (`connector_accounts.client_profile`, Q-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConnectorClientProfile {
    /// Profil client officiel distribué par OVPT.
    OvptOfficial,
    /// Application enregistrée par l'utilisateur (`BeginSecretImport` si identifiant requis).
    BringYourOwn,
    /// Jeton interne référencé via `SecretRef`.
    InternalToken,
}

/// État durable d'un compte connecteur (`connector_accounts.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConnectorAccountState {
    /// Compte actif et utilisable.
    Active,
    /// Ré-authentification requise.
    AuthRequired,
    /// Accès révoqué côté fournisseur ou localement.
    AccessRevoked,
    /// Accès non vérifié.
    AccessUnverified,
    /// Identité distante divergente de la liaison enregistrée.
    IdentityMismatch,
    /// Compte déconnecté.
    Disconnected,
}

/// État d'une opération de connexion OAuth PKCE (`connector_account_connections.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AccountConnectionState {
    /// Flux initialisé côté daemon.
    Pending,
    /// Action utilisateur requise (consentement navigateur externe).
    UserActionRequired,
    /// Connexion aboutie et compte lié.
    Connected,
    /// Tentative annulée localement via `CancelAccountConnection`.
    Cancelled,
    /// Tentative expirée après le délai maximal (10 minutes).
    Expired,
    /// Échec observé avec remédiation.
    Failed,
}

/// Cohérence de capture d'un snapshot documentaire (`connector_resource_snapshots.capture_consistency`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CaptureConsistency {
    /// Cohérence garantie par une révision immuable côté fournisseur.
    ImmutableVersionCoherent,
    /// Cohérence non vérifiable par le fournisseur.
    Unverified,
    /// Incohérence observée pendant l'extraction.
    Inconsistent,
}

/// Mode d'accès d'une affectation documentaire (`connector_assignments.access_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConnectorAccessMode {
    /// Lecture seule bornée.
    ReadOnly,
    /// Lecture épinglée à un snapshot immuable précis.
    ReadSnapshotPinned,
}

/// Politique de révision d'une affectation documentaire (`connector_assignments.revision_policy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RevisionPolicy {
    /// Résout la dernière révision autorisée au moment de l'activation.
    LatestAtActivation,
    /// Épingle explicitement une révision/snapshot immuable précis.
    PinnedRevision,
}

/// Catégorie de propriétaire d'une affectation (`connector_assignments.owner_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConnectorOwnerType {
    /// Projet.
    Project,
    /// Mission.
    Mission,
    /// Agent.
    Agent,
    /// Run.
    Run,
    /// Rôle.
    Role,
    /// Skill.
    Skill,
    /// Workflow.
    Workflow,
}

/// État d'accès observé d'une ressource distante (`connector_resources.access_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ResourceAccessState {
    /// Ressource accessible dans la portée consentie.
    Accessible,
    /// Accès révoqué.
    Revoked,
    /// Accès non vérifié.
    Unverified,
    /// Ressource absente ou cachée (sans fuite d'existence hors mandat).
    MissingOrHidden,
}

/// État d'une veille de synchronisation (`connector_watches.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConnectorWatchState {
    /// Veille active.
    Active,
    /// Veille en pause.
    Paused,
    /// Resynchronisation complète requise.
    ResyncRequired,
    /// Veille en erreur.
    Error,
}

// ---------------------------------------------------------------------------
// Commandes Comptes & Ressources F013 (1..9)
// ---------------------------------------------------------------------------

/// Charge utile fermée de la commande `ConnectAccount` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectAccountPayload {
    /// Fournisseur documentaire ciblé.
    #[serde(alias = "provider_kind")]
    pub provider: ConnectorProviderKind,
    /// Profil client OAuth (`ovpt_official`, `bring_your_own`, `internal_token`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_profile: Option<ConnectorClientProfile>,
    /// Mode d'authentification déclaré par le client (`oauth_pkce`, `secret_ref`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    /// Référence de profil de distribution ou de configuration si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_ref: Option<String>,
    /// Scopes OAuth demandés explicitement.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requested_scopes: Vec<String>,
    /// Référence opaque vers un secret pré-importé (jamais de jeton brut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_ref_id: Option<String>,
    /// Active le flux OAuth PKCE dans le navigateur externe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pkce: Option<bool>,
    /// Identifiant de compte existant en cas de reconnexion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// Charge utile fermée de la commande `CancelAccountConnection` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelAccountConnectionPayload {
    /// Identifiant de l'opération de connexion si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    /// Motif d'annulation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `DisconnectAccount` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisconnectAccountPayload {
    /// Identifiant du compte si distinct de `aggregate_id`.
    #[serde(default, alias = "account_id", skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
    /// Portée de révocation (`local_only` ou `local_and_remote`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation: Option<RevocationScope>,
    /// Motif de déconnexion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `TestConnectorAccount` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestConnectorAccountPayload {
    /// Identifiant du compte si distinct de `aggregate_id`.
    #[serde(default, alias = "account_id", skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
    /// Fournisseur documentaire si précisé par le client.
    #[serde(
        default,
        alias = "provider_kind",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<ConnectorProviderKind>,
    /// Mode d'authentification observé par le client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    /// Confirme que le test reste strictement borné sans crawl global.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounded_check: Option<bool>,
    /// Plafond d'éléments inspectés lors du test borné.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<u32>,
}

/// Charge utile fermée de la commande `AssignResource` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignResourcePayload {
    /// Compte connecteur propriétaire de la ressource.
    pub connector_account_id: String,
    /// Identifiant exact de la ressource.
    pub resource_id: String,
    /// Catégorie du propriétaire de l'affectation.
    pub owner_type: ConnectorOwnerType,
    /// Identifiant du propriétaire.
    pub owner_id: String,
    /// Mode d'accès (`read_only` ou `read_snapshot_pinned`).
    pub access_mode: ConnectorAccessMode,
    /// Politique de révision (`latest_at_activation` ou `pinned_revision`).
    pub revision_policy: RevisionPolicy,
    /// Snapshot épinglé obligatoire lorsque `revision_policy == pinned_revision`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_snapshot_id: Option<String>,
}

/// Charge utile fermée de la commande `AssignDocumentScope` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignDocumentScopePayload {
    /// Compte connecteur associé si plusieurs comptes sont actifs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
    /// Racine documentaire autorisée (ex. `/Specs`).
    pub root: String,
    /// Filtres déclaratifs optionnels (types MIME, préfixes, profondeur).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<serde_json::Map<String, serde_json::Value>>,
    /// Catégorie du propriétaire (`project` par défaut si omis).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_type: Option<ConnectorOwnerType>,
    /// Identifiant du propriétaire si distinct de `project_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// Mode d'accès (`read_only` ou `read_snapshot_pinned`).
    pub access_mode: ConnectorAccessMode,
    /// Politique de révision (`latest_at_activation` par défaut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_policy: Option<RevisionPolicy>,
}

/// Charge utile fermée de la commande `RemoveAssignment` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveAssignmentPayload {
    /// Identifiant d'affectation si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_id: Option<String>,
    /// Motif de retrait (unpin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Charge utile fermée de la commande `ConfigureWatch` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigureWatchPayload {
    /// Compte connecteur surveillé.
    pub connector_account_id: String,
    /// Portée surveillée structurée.
    pub scope: serde_json::Map<String, serde_json::Value>,
    /// Intervalle de sondage borné en secondes (30..=86400).
    pub poll_interval_s: u32,
    /// État désiré de la veille (`active` ou `paused`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ConnectorWatchState>,
}

/// Charge utile fermée de la commande `RefreshResource` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshResourcePayload {
    /// Compte connecteur cible si distinct de `aggregate_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
    /// Ressource spécifique à rafraîchir si ciblée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    /// Mode de synchronisation (`delta_sync`, `snapshot_refresh`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Force une resynchronisation complète bornée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_full_resync: Option<bool>,
}

// ---------------------------------------------------------------------------
// Requêtes Comptes & Ressources F013 (10..17)
// ---------------------------------------------------------------------------

/// Requête fermée `BrowseResources` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowseResourcesQuery {
    /// Compte connecteur filtrant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
    /// Conteneur ou dossier parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    /// Chemin logique optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Projection d'un snapshot documentaire (`connector_resource_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorResourceSnapshotProjection {
    /// Identifiant unique du snapshot.
    pub snapshot_id: String,
    /// Ressource capturée.
    pub resource_id: String,
    /// Compte connecteur.
    pub connector_account_id: String,
    /// Génération d'authentification utilisée.
    pub auth_generation: u64,
    /// Référence de révision fournisseur.
    pub revision_ref: String,
    /// Empreinte SHA-256 du contenu capturé.
    pub content_hash: Sha256Digest,
    /// Version de l'extracteur appliqué.
    pub extraction_version: String,
    /// Cohérence de capture (`immutable_version_coherent`, `unverified`, `inconsistent`).
    pub capture_consistency: CaptureConsistency,
    /// Taille en octets.
    pub byte_count: u64,
    /// Preuve immuable associée si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<EvidenceId>,
    /// Horodatage UTC d'observation (millisecondes).
    pub observed_at_ms: i64,
}

/// Projection d'une ressource connecteur (`connector_resources`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorResourceProjection {
    /// Identifiant local unique de la ressource.
    pub resource_id: String,
    /// Compte connecteur propriétaire.
    pub connector_account_id: String,
    /// Fournisseur documentaire.
    pub provider_kind: ConnectorProviderKind,
    /// Nature de ressource (document, dossier, base, page).
    pub resource_kind: String,
    /// Identifiant d'objet côté fournisseur.
    pub provider_object_id: String,
    /// Conteneur parent éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    /// Titre affichable.
    pub title: String,
    /// Chemin ou source lisible.
    pub path: String,
    /// Type MIME observé si connu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Références parentes.
    pub parent_refs: Vec<String>,
    /// URL d'affichage externe éventuelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_url: Option<String>,
    /// Indice de révision fournisseur.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_hint: Option<String>,
    /// Capacités de rendu / lecture supportées.
    pub capabilities: Vec<String>,
    /// État d'accès observé.
    pub access_state: ResourceAccessState,
    /// Dernier snapshot capturé si disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_snapshot: Option<ConnectorResourceSnapshotProjection>,
    /// Horodatage UTC d'observation des permissions (millisecondes).
    pub permissions_observed_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

/// Réponse fermée `BrowseResources` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowseResourcesResponse {
    /// Ressources visibles dans la portée autorisée.
    pub items: Vec<ConnectorResourceProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `SearchResources` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchResourcesQuery {
    /// Compte connecteur filtrant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
    /// Terme de recherche.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Filtre par nature de ressource.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_kind: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Réponse fermée `SearchResources` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchResourcesResponse {
    /// Ressources trouvées dans la portée autorisée.
    pub items: Vec<ConnectorResourceProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `GetResource` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetResourceQuery {
    /// Identifiant exact de la ressource.
    pub resource_id: String,
    /// Compte connecteur optionnel pour validation de portée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
}

/// Requête fermée `PreviewResource` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewResourceQuery {
    /// Identifiant de la ressource.
    pub resource_id: String,
    /// Identifiant exact de snapshot si lecture d'une capture figée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// Taille maximale de l'aperçu en octets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u32>,
}

/// Réponse fermée `PreviewResource` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewResourceResponse {
    /// Identifiant de la ressource.
    pub resource_id: String,
    /// Identifiant du snapshot effectivement prévisualisé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// Cohérence de la capture prévisualisée.
    pub capture_consistency: CaptureConsistency,
    /// Type MIME de l'aperçu.
    pub media_type: String,
    /// Capacités de rendu déclarées.
    pub render_capabilities: Vec<String>,
    /// Contenu borné de l'aperçu si disponible localement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_text: Option<String>,
    /// Indique si le contenu a été tronqué.
    pub truncated: bool,
}

/// Requête fermée `ListAssignments` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListAssignmentsQuery {
    /// Filtre par catégorie de propriétaire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_type: Option<ConnectorOwnerType>,
    /// Filtre par identifiant de propriétaire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// Filtre par compte connecteur.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
    /// Filtre par état (`active`, `removed`, `access_revoked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Projection d'une affectation documentaire (`connector_assignments`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorAssignmentProjection {
    /// Identifiant unique de l'affectation.
    pub assignment_id: String,
    /// Compte connecteur associé.
    pub connector_account_id: String,
    /// Nature de cible (`resource` ou `document_scope`).
    pub target_kind: String,
    /// Identifiant de ressource si `target_kind == resource`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    /// Racine lisible (ex. `/Specs`).
    pub root: String,
    /// Descripteur de portée si `target_kind == document_scope`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_descriptor: Option<serde_json::Value>,
    /// Catégorie de propriétaire.
    pub owner_type: ConnectorOwnerType,
    /// Identifiant de propriétaire.
    pub owner_id: String,
    /// Mode d'accès (`read_only` ou `read_snapshot_pinned`).
    pub access_mode: ConnectorAccessMode,
    /// Politique de révision (`latest_at_activation` ou `pinned_revision`).
    pub revision_policy: RevisionPolicy,
    /// Snapshot épinglé si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_snapshot_id: Option<String>,
    /// État courant (`active`, `removed`, `access_revoked`).
    pub state: String,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

/// Réponse fermée `ListAssignments` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListAssignmentsResponse {
    /// Affectations visibles dans la portée.
    pub items: Vec<ConnectorAssignmentProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `ListConnectorAccounts` (F013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListConnectorAccountsQuery {
    /// Filtre par fournisseur.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_kind: Option<ConnectorProviderKind>,
    /// Filtre par état.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ConnectorAccountState>,
    /// Taille de page optionnelle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// Curseur opaque optionnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Projection d'un compte connecteur (`connector_accounts`, sans aucun jeton/secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorAccountProjection {
    /// Identifiant unique du compte connecteur.
    pub account_id: String,
    /// Fournisseur documentaire.
    pub provider: ConnectorProviderKind,
    /// Profil client OAuth utilisé.
    pub client_profile: ConnectorClientProfile,
    /// Référence de profil si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_ref: Option<String>,
    /// Émetteur d'identité du principal distant.
    pub principal_issuer: String,
    /// Type de sujet (`user`, `integration`, `service`).
    pub principal_subject_type: String,
    /// Identifiant de sujet distant.
    pub principal_subject_id: String,
    /// Locataire ou workspace distant éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_or_workspace_id: Option<String>,
    /// Empreinte de liaison.
    pub binding_digest: String,
    /// Génération d'authentification (>= 1).
    pub auth_generation: u64,
    /// Référence opaque vers le secret associé (jamais de valeur).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_ref_id: Option<String>,
    /// Scopes consentis.
    pub consented_scopes: Vec<String>,
    /// Résumé lisible de portée.
    pub scope: String,
    /// État du compte.
    pub status: ConnectorAccountState,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

/// Réponse fermée `ListConnectorAccounts` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListConnectorAccountsResponse {
    /// Liste des comptes connecteurs visibles.
    pub items: Vec<ConnectorAccountProjection>,
    /// Curseur de page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Requête fermée `GetConnectorAccount` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetConnectorAccountQuery {
    /// Identifiant du compte connecteur.
    #[serde(alias = "account_id")]
    pub connector_account_id: String,
}

/// Requête fermée `GetAccountConnection` (F013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetAccountConnectionQuery {
    /// Identifiant de l'opération de connexion (`connection_id`).
    pub connection_id: String,
}

/// Projection d'une opération de connexion OAuth PKCE (`connector_account_connections`).
///
/// Ne contient jamais de `code_verifier` PKCE, de `client_secret` ni de `refresh_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountConnectionProjection {
    /// Identifiant unique de la tentative de connexion.
    pub connection_id: String,
    /// Compte connecteur résultant une fois connecté.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_account_id: Option<String>,
    /// Fournisseur ciblé.
    pub provider_kind: ConnectorProviderKind,
    /// Profil client OAuth.
    pub client_profile: ConnectorClientProfile,
    /// Référence de profil si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_ref: Option<String>,
    /// Scopes demandés.
    pub requested_scopes: Vec<String>,
    /// État courant (`pending`, `user_action_required`, `connected`, `cancelled`, `expired`, `failed`).
    pub state: AccountConnectionState,
    /// URL de consentement navigateur externe si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_url: Option<String>,
    /// Remédiation structurée en cas d'échec ou d'expiration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<serde_json::Value>,
    /// Code de motif d'échec éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason_code: Option<String>,
    /// Reçu de commande ayant ouvert la tentative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_receipt_id: Option<ReceiptId>,
    /// Horodatage UTC d'expiration (millisecondes, plafond 10 minutes).
    pub expires_at_ms: i64,
    /// Acteur initiateur.
    pub created_by_actor: String,
    /// Révision courante.
    pub revision: u64,
    /// Horodatage UTC de création (millisecondes).
    pub created_at_ms: i64,
    /// Horodatage UTC de mise à jour (millisecondes).
    pub updated_at_ms: i64,
}

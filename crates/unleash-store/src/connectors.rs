// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle des connecteurs documentaires F013 (`connector_accounts`,
//! `connector_account_connections`, `connector_resources`, `connector_resource_snapshots`,
//! `connector_assignments` et `connector_watches`).
//!
//! Toutes les commandes passent par le writer unique `SQLite`, vérifient la lignée d'autorité,
//! l'idempotence via `command_receipts` (au format canonique [`CommandReceipt`] inspectable par
//! `inspect_command_receipt`, avec un digest excluant `request_id`), la révision optimiste et
//! inscrivent leurs événements dans `events` dans la même transaction. Aucun secret brut n'est
//! jamais stocké : seule la référence `secret_ref_id` vers une entrée `active` de
//! `secret_references` est persistée.

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, EvidenceId, ReceiptId, RequestId, Revision, Sequence,
    Sha256Digest, TimestampMs,
};
use unleash_protocol::{CommandReceipt, EventCursor, ReasonCode, ReceiptState, canonical_sha256};
use uuid::Uuid;

use crate::commands::{ensure_command_write_mode, read_daemon_state_conn, read_daemon_state_tx};
use crate::{StoreConfig, StoreError, UnleashStore, WriteCriticality};

/// Plafond maximal d'éléments par page de lecture connecteur.
pub const MAX_CONNECTOR_PAGE_SIZE: u32 = 100;
/// Taille de page par défaut pour les lectures connecteur.
pub const DEFAULT_CONNECTOR_PAGE_SIZE: u32 = 50;
/// Borne minimale de l'intervalle de polling d'un watch (en secondes).
pub const MIN_WATCH_POLL_INTERVAL_S: u32 = 30;
/// Borne maximale de l'intervalle de polling d'un watch (en secondes).
pub const MAX_WATCH_POLL_INTERVAL_S: u32 = 86_400;

/// Contexte d'autorité et d'idempotence d'une commande connecteur F013.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorCommandContext {
    /// Acteur authentifié résolu par le daemon.
    pub actor_id: ActorId,
    /// Identifiant de commande idempotent (`PRIMARY KEY (actor_id, command_id)`).
    pub command_id: CommandId,
    /// Identifiant de requête IPC de transport (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité active exigée pour la mutation.
    pub authority_generation: AuthorityGeneration,
}

/// Fournisseur de connecteur documentaire pris en charge en V1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorProviderKind {
    /// Connecteur Google Drive.
    GoogleDrive,
    /// Connecteur Microsoft Graph (`OneDrive` / `SharePoint`).
    MicrosoftGraph,
    /// Connecteur Notion.
    Notion,
    /// Connecteur MCP documentaire.
    Mcp,
}

impl ConnectorProviderKind {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::GoogleDrive => "google_drive",
            Self::MicrosoftGraph => "microsoft_graph",
            Self::Notion => "notion",
            Self::Mcp => "mcp",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "google_drive" => Ok(Self::GoogleDrive),
            "microsoft_graph" => Ok(Self::MicrosoftGraph),
            "notion" => Ok(Self::Notion),
            "mcp" => Ok(Self::Mcp),
            other => Err(StoreError::StorageCorrupt(format!(
                "provider_kind inconnu : {other}"
            ))),
        }
    }
}

/// Profil client OAuth / jeton utilisé lors de la connexion d'un compte (Q-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorClientProfile {
    /// Client officiel OVPT.
    OvptOfficial,
    /// Client fourni par l'utilisateur (`profile_ref` requis).
    BringYourOwn,
    /// Jeton interne (ex. intégration Notion).
    InternalToken,
}

impl ConnectorClientProfile {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::OvptOfficial => "ovpt_official",
            Self::BringYourOwn => "bring_your_own",
            Self::InternalToken => "internal_token",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "ovpt_official" => Ok(Self::OvptOfficial),
            "bring_your_own" => Ok(Self::BringYourOwn),
            "internal_token" => Ok(Self::InternalToken),
            other => Err(StoreError::StorageCorrupt(format!(
                "client_profile inconnu : {other}"
            ))),
        }
    }
}

/// Type de sujet d'identité fournisseur lié de façon immuable à un compte connecteur (R6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalSubjectType {
    /// Utilisateur humain fournisseur.
    User,
    /// Bot ou intégration fournisseur.
    Integration,
    /// Compte de service fournisseur.
    Service,
}

impl PrincipalSubjectType {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Integration => "integration",
            Self::Service => "service",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "user" => Ok(Self::User),
            "integration" => Ok(Self::Integration),
            "service" => Ok(Self::Service),
            other => Err(StoreError::StorageCorrupt(format!(
                "principal_subject_type inconnu : {other}"
            ))),
        }
    }
}

/// Liaison d'identité fournisseur immuable attachée à un `connector_account_id` (R6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPrincipalBinding {
    /// Émetteur d'identité (`iss` ou équivalent).
    pub principal_issuer: String,
    /// Type de sujet (`user`, `integration`, `service`).
    pub principal_subject_type: PrincipalSubjectType,
    /// Identifiant immuable du sujet (`sub`, `oid`, `bot_id`).
    pub principal_subject_id: String,
    /// Locataire ou espace fournisseur éventuel (`tid`, `workspace_id`).
    pub tenant_or_workspace_id: Option<String>,
}

impl ProviderPrincipalBinding {
    /// Calcule le digest `SHA-256` canonique RFC 8785 de la liaison fournisseur.
    ///
    /// # Errors
    /// Retourne [`StoreError::InvalidArgument`] si un champ requis est vide ou une erreur
    /// protocolaire si la canonisation échoue.
    pub fn compute_binding_digest(
        &self,
        provider_kind: ConnectorProviderKind,
    ) -> Result<Sha256Digest, StoreError> {
        validate_non_empty(&self.principal_issuer, "principal_issuer")?;
        validate_non_empty(&self.principal_subject_id, "principal_subject_id")?;
        if let Some(tenant) = &self.tenant_or_workspace_id {
            validate_non_empty(tenant, "tenant_or_workspace_id")?;
        }
        let payload = json!({
            "provider_kind": provider_kind.as_str(),
            "principal_issuer": self.principal_issuer,
            "principal_subject_type": self.principal_subject_type.as_str(),
            "principal_subject_id": self.principal_subject_id,
            "tenant_or_workspace_id": self.tenant_or_workspace_id,
        });
        Ok(canonical_sha256(&payload)?)
    }
}

/// État durable d'un compte connecteur dans `connector_accounts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorAccountState {
    /// Compte actif et utilisable.
    Active,
    /// Réauthentification humaine requise.
    AuthRequired,
    /// Accès explicitement révoqué par le fournisseur.
    AccessRevoked,
    /// Accès non vérifiable (ex. 403 de raison inconnue).
    AccessUnverified,
    /// Divergence d'identité constatée.
    IdentityMismatch,
    /// Compte déconnecté localement.
    Disconnected,
}

impl ConnectorAccountState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::AuthRequired => "auth_required",
            Self::AccessRevoked => "access_revoked",
            Self::AccessUnverified => "access_unverified",
            Self::IdentityMismatch => "identity_mismatch",
            Self::Disconnected => "disconnected",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "active" => Ok(Self::Active),
            "auth_required" => Ok(Self::AuthRequired),
            "access_revoked" => Ok(Self::AccessRevoked),
            "access_unverified" => Ok(Self::AccessUnverified),
            "identity_mismatch" => Ok(Self::IdentityMismatch),
            "disconnected" => Ok(Self::Disconnected),
            other => Err(StoreError::StorageCorrupt(format!(
                "connector_accounts.state inconnu : {other}"
            ))),
        }
    }
}

/// Verdict de vérification enregistré par `TestConnectorAccount`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorAccountTestOutcome {
    /// Accès confirmé actif avec preuve distante d'identité et de scopes.
    Active,
    /// Réauthentification nécessaire.
    AuthRequired,
    /// Accès révoqué.
    AccessRevoked,
    /// Accès non vérifiable.
    AccessUnverified,
    /// Identité distante divergente de la liaison enregistrée (`SEC-004`, `R6`).
    IdentityMismatch,
}

impl ConnectorAccountTestOutcome {
    const fn to_account_state(self) -> ConnectorAccountState {
        match self {
            Self::Active => ConnectorAccountState::Active,
            Self::AuthRequired => ConnectorAccountState::AuthRequired,
            Self::AccessRevoked => ConnectorAccountState::AccessRevoked,
            Self::AccessUnverified => ConnectorAccountState::AccessUnverified,
            Self::IdentityMismatch => ConnectorAccountState::IdentityMismatch,
        }
    }
}

/// État d'une tentative de connexion dans `connector_account_connections`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorConnectionState {
    /// Connexion préparée en attente.
    Pending,
    /// Action ou consentement utilisateur requis.
    UserActionRequired,
    /// Compte connecté et lié.
    Connected,
    /// Connexion annulée.
    Cancelled,
    /// Connexion expirée.
    Expired,
    /// Connexion en échec.
    Failed,
}

impl ConnectorConnectionState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::UserActionRequired => "user_action_required",
            Self::Connected => "connected",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Failed => "failed",
        }
    }

    const fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::UserActionRequired)
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "user_action_required" => Ok(Self::UserActionRequired),
            "connected" => Ok(Self::Connected),
            "cancelled" => Ok(Self::Cancelled),
            "expired" => Ok(Self::Expired),
            "failed" => Ok(Self::Failed),
            other => Err(StoreError::StorageCorrupt(format!(
                "connector_account_connections.state inconnu : {other}"
            ))),
        }
    }
}

/// État d'ouverture admissible pour `ConnectAccount`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorConnectionInitialState {
    /// En attente initiale.
    Pending,
    /// Consentement utilisateur requis.
    UserActionRequired,
}

impl ConnectorConnectionInitialState {
    const fn to_connection_state(self) -> ConnectorConnectionState {
        match self {
            Self::Pending => ConnectorConnectionState::Pending,
            Self::UserActionRequired => ConnectorConnectionState::UserActionRequired,
        }
    }
}

/// État d'accès d'une ressource distante dans `connector_resources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorResourceAccessState {
    /// Ressource accessible.
    Accessible,
    /// Accès révoqué (jamais divulguée en lecture ni affectée).
    Revoked,
    /// Accès non vérifié (jamais divulguée en lecture ni affectée).
    Unverified,
    /// Ressource absente ou masquée (jamais divulguée en lecture).
    MissingOrHidden,
}

impl ConnectorResourceAccessState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Accessible => "accessible",
            Self::Revoked => "revoked",
            Self::Unverified => "unverified",
            Self::MissingOrHidden => "missing_or_hidden",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "accessible" => Ok(Self::Accessible),
            "revoked" => Ok(Self::Revoked),
            "unverified" => Ok(Self::Unverified),
            "missing_or_hidden" => Ok(Self::MissingOrHidden),
            other => Err(StoreError::StorageCorrupt(format!(
                "connector_resources.access_state inconnu : {other}"
            ))),
        }
    }
}

/// Cohérence de capture canonique d'un snapshot documentaire (`connector_resource_snapshots`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureConsistency {
    /// Capture cohérente sur une version immuable du fournisseur.
    ImmutableVersionCoherent,
    /// Cohérence non vérifiée.
    Unverified,
    /// Mutation détectée pendant la capture.
    Inconsistent,
}

impl CaptureConsistency {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ImmutableVersionCoherent => "immutable_version_coherent",
            Self::Unverified => "unverified",
            Self::Inconsistent => "inconsistent",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "immutable_version_coherent" => Ok(Self::ImmutableVersionCoherent),
            "unverified" => Ok(Self::Unverified),
            "inconsistent" => Ok(Self::Inconsistent),
            other => Err(StoreError::StorageCorrupt(format!(
                "capture_consistency inconnu : {other}"
            ))),
        }
    }
}

/// Cible d'une affectation dans `connector_assignments`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorTargetKind {
    /// Ressource individuelle référencée par `resource_id`.
    Resource,
    /// Portée documentaire décrite par `scope_descriptor_json`.
    DocumentScope,
}

impl ConnectorTargetKind {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Resource => "resource",
            Self::DocumentScope => "document_scope",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "resource" => Ok(Self::Resource),
            "document_scope" => Ok(Self::DocumentScope),
            other => Err(StoreError::StorageCorrupt(format!(
                "target_kind inconnu : {other}"
            ))),
        }
    }
}

/// Type de propriétaire destinataire d'une affectation documentaire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorOwnerType {
    /// Projet.
    Project,
    /// Mission.
    Mission,
    /// Agent.
    Agent,
    /// Run de workflow.
    Run,
    /// Rôle.
    Role,
    /// Skill.
    Skill,
    /// Workflow.
    Workflow,
}

impl ConnectorOwnerType {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Mission => "mission",
            Self::Agent => "agent",
            Self::Run => "run",
            Self::Role => "role",
            Self::Skill => "skill",
            Self::Workflow => "workflow",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "project" => Ok(Self::Project),
            "mission" => Ok(Self::Mission),
            "agent" => Ok(Self::Agent),
            "run" => Ok(Self::Run),
            "role" => Ok(Self::Role),
            "skill" => Ok(Self::Skill),
            "workflow" => Ok(Self::Workflow),
            other => Err(StoreError::StorageCorrupt(format!(
                "owner_type inconnu : {other}"
            ))),
        }
    }
}

/// Mode d'accès d'une affectation documentaire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorAccessMode {
    /// Lecture seule.
    ReadOnly,
    /// Lecture épinglée sur un snapshot précis.
    ReadSnapshotPinned,
}

impl ConnectorAccessMode {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ReadSnapshotPinned => "read_snapshot_pinned",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "read_only" => Ok(Self::ReadOnly),
            "read_snapshot_pinned" => Ok(Self::ReadSnapshotPinned),
            other => Err(StoreError::StorageCorrupt(format!(
                "access_mode inconnu : {other}"
            ))),
        }
    }
}

/// Politique de résolution de révision d'une affectation documentaire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorRevisionPolicy {
    /// Dernière révision connue lors de l'activation (`pinned_snapshot_id` doit être `None`).
    LatestAtActivation,
    /// Révision épinglée à un `pinned_snapshot_id` précis.
    PinnedRevision,
}

impl ConnectorRevisionPolicy {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::LatestAtActivation => "latest_at_activation",
            Self::PinnedRevision => "pinned_revision",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "latest_at_activation" => Ok(Self::LatestAtActivation),
            "pinned_revision" => Ok(Self::PinnedRevision),
            other => Err(StoreError::StorageCorrupt(format!(
                "revision_policy inconnu : {other}"
            ))),
        }
    }
}

/// État durable d'une affectation dans `connector_assignments`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorAssignmentState {
    /// Affectation active.
    Active,
    /// Affectation retirée.
    Removed,
    /// Accès fournisseur révoqué.
    AccessRevoked,
}

impl ConnectorAssignmentState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Removed => "removed",
            Self::AccessRevoked => "access_revoked",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "active" => Ok(Self::Active),
            "removed" => Ok(Self::Removed),
            "access_revoked" => Ok(Self::AccessRevoked),
            other => Err(StoreError::StorageCorrupt(format!(
                "connector_assignments.state inconnu : {other}"
            ))),
        }
    }
}

/// État durable d'une surveillance dans `connector_watches`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorWatchState {
    /// Surveillance active.
    Active,
    /// Surveillance en pause.
    Paused,
    /// Resynchronisation bornée interne requise.
    ResyncRequired,
    /// Surveillance en erreur.
    Error,
}

impl ConnectorWatchState {
    /// Représentation `SQLite` canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::ResyncRequired => "resync_required",
            Self::Error => "error",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "resync_required" => Ok(Self::ResyncRequired),
            "error" => Ok(Self::Error),
            other => Err(StoreError::StorageCorrupt(format!(
                "connector_watches.state inconnu : {other}"
            ))),
        }
    }
}

/// Provenance d'une page de lecture connecteur (`local` depuis `SQLite` ou `remote`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorListSourceKind {
    /// Projection locale stockée dans `SQLite`.
    Local,
    /// Collecte distante auprès du fournisseur.
    Remote,
}

/// Couverture d'une liste connecteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorListCoverage {
    /// Tous les éléments autorisés du filtre ont été considérés.
    Complete,
    /// Couverture partielle signalée explicitement.
    Partial,
}

/// Enregistrement durable d'un compte connecteur (`connector_accounts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorAccountRecord {
    /// Identifiant unique du compte connecteur.
    pub connector_account_id: String,
    /// Fournisseur documentaire.
    pub provider_kind: ConnectorProviderKind,
    /// Profil client utilisé.
    pub client_profile: ConnectorClientProfile,
    /// Référence de profil BYO éventuelle.
    pub profile_ref: Option<String>,
    /// Identité fournisseur immuable liée à ce compte.
    pub principal_binding: ProviderPrincipalBinding,
    /// Empreinte `SHA-256` canonique de la liaison d'identité.
    pub binding_digest: String,
    /// Génération d'authentification monotone (`>= 1`).
    pub auth_generation: u64,
    /// Référence opaque dans `secret_references` (zéro octet secret).
    pub secret_ref_id: Option<String>,
    /// Scopes consentis par l'utilisateur.
    pub consented_scopes: Vec<String>,
    /// État courant du compte.
    pub state: ConnectorAccountState,
    /// Révision optimiste du compte.
    pub revision: Revision,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Enregistrement durable d'une tentative de connexion (`connector_account_connections`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorConnectionRecord {
    /// Identifiant unique de la tentative de connexion.
    pub connection_id: String,
    /// Compte connecteur lié une fois connecté ou en réauthentification.
    pub connector_account_id: Option<String>,
    /// Fournisseur documentaire ciblé.
    pub provider_kind: ConnectorProviderKind,
    /// Profil client demandé.
    pub client_profile: ConnectorClientProfile,
    /// Référence de profil BYO éventuelle.
    pub profile_ref: Option<String>,
    /// Scopes demandés lors de la connexion.
    pub requested_scopes: Vec<String>,
    /// État courant de la tentative.
    pub state: ConnectorConnectionState,
    /// URL de consentement éventuelle (jamais un secret).
    pub consent_url: Option<String>,
    /// Instructions de remédiation structurées éventuelles.
    pub remediation: Option<Value>,
    /// Code d'échec ou d'annulation éventuel.
    pub failure_reason_code: Option<String>,
    /// Reçu de commande ayant créé ou mis à jour cette connexion.
    pub command_receipt_id: Option<ReceiptId>,
    /// Échéance de validité de la tentative (ms UTC).
    pub expires_at_ms: TimestampMs,
    /// Acteur ayant initié la connexion.
    pub created_by_actor: String,
    /// Révision optimiste de la connexion.
    pub revision: Revision,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Enregistrement durable d'une ressource distante observée (`connector_resources`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorResourceRecord {
    /// Identifiant interne durable de la ressource.
    pub resource_id: String,
    /// Compte connecteur propriétaire de l'observation.
    pub connector_account_id: String,
    /// Fournisseur documentaire.
    pub provider_kind: ConnectorProviderKind,
    /// Nature de la ressource (`file`, `folder`, `page`, `database`, etc.).
    pub resource_kind: String,
    /// Identifiant natif côté fournisseur.
    pub provider_object_id: String,
    /// Conteneur ou drive fournisseur éventuel.
    pub container_id: Option<String>,
    /// Titre affichable observé.
    pub title: String,
    /// Type MIME observé éventuel.
    pub mime_type: Option<String>,
    /// Références vers les parents directs.
    pub parent_refs: Vec<String>,
    /// URL affichable éventuelle (non utilisée comme clé de reproductibilité).
    pub display_url: Option<String>,
    /// Indice de révision fournisseur (etag / version).
    pub revision_hint: Option<String>,
    /// Capacités observées sur la ressource.
    pub capabilities: Vec<String>,
    /// État d'accès observé.
    pub access_state: ConnectorResourceAccessState,
    /// Horodatage d'observation des permissions (ms UTC).
    pub permissions_observed_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour locale (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Snapshot immuable d'une ressource documentaire (`connector_resource_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorResourceSnapshotRecord {
    /// Identifiant unique du snapshot.
    pub snapshot_id: String,
    /// Ressource source du snapshot.
    pub resource_id: String,
    /// Compte connecteur ayant capturé le snapshot.
    pub connector_account_id: String,
    /// Génération d'authentification active au moment de la capture.
    pub auth_generation: u64,
    /// Référence de révision fournisseur capturée.
    pub revision_ref: String,
    /// Empreinte `SHA-256` de l'objet durable dans `object_records`.
    pub content_hash: Sha256Digest,
    /// Version de l'extracteur utilisé.
    pub extraction_version: String,
    /// Cohérence de capture canonique.
    pub capture_consistency: CaptureConsistency,
    /// Taille originale en octets.
    pub byte_count: u64,
    /// Preuve éventuelle rattachée dans `evidence`.
    pub evidence_ref: Option<EvidenceId>,
    /// Horodatage de capture (ms UTC).
    pub observed_at_ms: TimestampMs,
}

/// Affectation durable d'une ressource ou portée documentaire (`connector_assignments`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorAssignmentRecord {
    /// Identifiant unique de l'affectation.
    pub assignment_id: String,
    /// Compte connecteur source.
    pub connector_account_id: String,
    /// Type de cible (`resource` ou `document_scope`).
    pub target_kind: ConnectorTargetKind,
    /// Identifiant de ressource lorsque `target_kind = resource`.
    pub resource_id: Option<String>,
    /// Descripteur `JSON` lorsque `target_kind = document_scope`.
    pub scope_descriptor: Option<Value>,
    /// Type d'entité bénéficiaire.
    pub owner_type: ConnectorOwnerType,
    /// Identifiant de l'entité bénéficiaire.
    pub owner_id: String,
    /// Mode d'accès accordé.
    pub access_mode: ConnectorAccessMode,
    /// Politique de révision appliquée.
    pub revision_policy: ConnectorRevisionPolicy,
    /// Snapshot épinglé éventuel (obligatoire pour `pinned_revision`).
    pub pinned_snapshot_id: Option<String>,
    /// État courant de l'affectation.
    pub state: ConnectorAssignmentState,
    /// Révision optimiste.
    pub revision: Revision,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Surveillance de fraîcheur connecteur (`connector_watches`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWatchRecord {
    /// Identifiant unique de la surveillance.
    pub watch_id: String,
    /// Compte connecteur surveillé.
    pub connector_account_id: String,
    /// Portée `JSON` surveillée.
    pub scope: Value,
    /// Curseur fournisseur opaque éventuel.
    pub provider_cursor: Option<String>,
    /// Intervalle de polling en secondes (`30..=86400`).
    pub poll_interval_s: u32,
    /// État de la surveillance.
    pub state: ConnectorWatchState,
    /// Dernier polling observé (ms UTC).
    pub last_poll_at_ms: Option<TimestampMs>,
    /// Dernier code d'erreur éventuel.
    pub last_error_code: Option<String>,
    /// Révision optimiste.
    pub revision: Revision,
    /// Horodatage de dernière mise à jour (ms UTC).
    pub updated_at_ms: TimestampMs,
}

/// Requête de création ou mise à jour d'une tentative de connexion (`ConnectAccount`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectAccountRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Identifiant de la tentative de connexion.
    pub connection_id: String,
    /// Compte existant en cas de réauthentification explicite.
    pub connector_account_id: Option<String>,
    /// Fournisseur ciblé.
    pub provider_kind: ConnectorProviderKind,
    /// Profil client (Q-08).
    pub client_profile: ConnectorClientProfile,
    /// Référence de profil BYO (requise si `client_profile = bring_your_own`).
    pub profile_ref: Option<String>,
    /// Scopes demandés.
    pub requested_scopes: Vec<String>,
    /// État initial ou mis à jour (`pending` ou `user_action_required`).
    pub initial_state: ConnectorConnectionInitialState,
    /// URL de consentement éventuelle.
    pub consent_url: Option<String>,
    /// Remédiation structurée éventuelle.
    pub remediation: Option<Value>,
    /// Horodatage d'expiration de la tentative (ms UTC).
    pub expires_at_ms: TimestampMs,
    /// Révision attendue (`0` lors de la création).
    pub expected_revision: Revision,
}

/// Résultat d'une commande portant sur une connexion connecteur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorConnectionResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// État engagé de la connexion.
    pub connection: ConnectorConnectionRecord,
}

/// Requête de finalisation d'une connexion et liaison à `connector_accounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteAccountConnectionRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Connexion ouverte à finaliser.
    pub connection_id: String,
    /// Identifiant du compte connecteur créé ou réauthentifié.
    pub connector_account_id: String,
    /// Révision attendue de la connexion.
    pub expected_connection_revision: Revision,
    /// Révision attendue du compte existant en cas de réauthentification.
    pub expected_account_revision: Option<Revision>,
    /// Identité fournisseur vérifiée à lier de manière immuable.
    pub principal_binding: ProviderPrincipalBinding,
    /// Référence opaque de secret `active` déjà enregistrée dans `secret_references`.
    pub secret_ref_id: Option<String>,
    /// Scopes effectivement consentis.
    pub consented_scopes: Vec<String>,
}

/// Résultat d'une commande portant sur un compte connecteur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorAccountResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// État engagé du compte connecteur.
    pub account: ConnectorAccountRecord,
}

/// Requête d'annulation d'une tentative de connexion (`CancelAccountConnection`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelAccountConnectionRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Connexion à annuler.
    pub connection_id: String,
    /// Révision attendue de la connexion.
    pub expected_revision: Revision,
    /// Motif ou code d'annulation optionnel.
    pub reason_code: Option<String>,
}

/// Requête de déconnexion d'un compte connecteur (`DisconnectAccount`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisconnectAccountRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Compte à déconnecter.
    pub connector_account_id: String,
    /// Révision attendue du compte.
    pub expected_revision: Revision,
}

/// Preuve distante attribuée et scopée exigée pour toute activation par `TestConnectorAccount`
/// (`SEC-004`, `R6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttributedAccountVerification {
    /// Identité fournisseur effectivement observée lors du contrôle distant.
    pub observed_binding: ProviderPrincipalBinding,
    /// Empreinte canonique `RFC 8785` + `SHA-256` calculée pour cette liaison.
    pub binding_digest: Sha256Digest,
    /// Scopes effectivement observés auprès du fournisseur (obligatoires et non vides).
    pub observed_scopes: Vec<String>,
    /// Résumé non sensible de la preuve distante d'identité/accès.
    pub identity_proof: String,
}

/// Requête attribuée et fail-closed d'enregistrement de `TestConnectorAccount` (`SEC-004`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestConnectorAccountAttributedRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Compte vérifié.
    pub connector_account_id: String,
    /// Révision attendue du compte.
    pub expected_revision: Revision,
    /// Résultat observé de la vérification distante.
    pub outcome: ConnectorAccountTestOutcome,
    /// Preuve distante attribuée (obligatoire si `outcome == Active`).
    pub verification: Option<AttributedAccountVerification>,
    /// Mode d'authentification demandé par l'appelant (conservé dans l'empreinte d'idempotence).
    pub auth_mode: Option<String>,
    /// Détail diagnostique non sensible éventuel.
    pub detail: Option<String>,
}

/// Requête atomique de finalisation d'une connexion `OAuth` `PKCE` avec création de la référence
/// opaque dans `secret_references` (`FUN-006`, `R6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteOAuthConnectionRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Connexion ouverte à finaliser.
    pub connection_id: String,
    /// Compte créé ou réauthentifié.
    pub connector_account_id: String,
    /// Révision attendue de la connexion.
    pub expected_connection_revision: Revision,
    /// Révision attendue du compte existant en cas de réauthentification.
    pub expected_account_revision: Option<Revision>,
    /// Identité fournisseur cryptographiquement vérifiée (OIDC `id_token`).
    pub principal_binding: ProviderPrincipalBinding,
    /// Scopes effectivement consentis/observés par le fournisseur.
    pub consented_scopes: Vec<String>,
    /// Identifiant de la référence dans `secret_references`.
    pub secret_ref_id: String,
    /// Référence opaque dans le coffre OS (sans octet secret).
    pub opaque_secret_ref: String,
    /// Nature du backend OS ayant stocké le `refresh_token` (`local_keyring`, `macos_keychain`, etc.).
    pub backend_kind: String,
}

/// État terminal non abouti d'une tentative de connexion `OAuth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionTerminationOutcome {
    /// Tentative expirée après écoulement du délai PKCE.
    Expired,
    /// Échec OAuth / échange de jeton / validation.
    Failed,
}

/// Requête de clôture en échec ou expiration d'une tentative de connexion ouverte (`FUN-006`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminateAccountConnectionRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Connexion ouverte à clôturer.
    pub connection_id: String,
    /// Révision attendue de la connexion.
    pub expected_revision: Revision,
    /// Verdict terminal (`expired` ou `failed`).
    pub outcome: ConnectionTerminationOutcome,
    /// Code de motif non sensible éventuel.
    pub failure_reason_code: Option<String>,
    /// Remédiation JSON structurée optionnelle (sans secret).
    pub remediation: Option<Value>,
}

/// Requête d'enregistrement d'une divergence d'identité lors d'une réauthentification OAuth (`FUN-006`, `R6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordConnectionIdentityMismatchRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Connexion ouverte à passer en `failed`.
    pub connection_id: String,
    /// Compte existant dont l'identité attendue diverge.
    pub connector_account_id: String,
    /// Révision attendue de la connexion.
    pub expected_connection_revision: Revision,
    /// Résumé expurgé du principal attendu (sans secret).
    pub expected_principal_summary: String,
    /// Résumé expurgé du principal observé (sans secret).
    pub observed_principal_summary: String,
}

/// Requête d'affectation d'une ressource individuelle (`AssignResource`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignResourceRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Identifiant d'affectation souhaité (dédupliqué si une affectation active équivalente existe).
    pub assignment_id: String,
    /// Compte connecteur propriétaire de la ressource.
    pub connector_account_id: String,
    /// Ressource ciblée.
    pub resource_id: String,
    /// Type de bénéficiaire.
    pub owner_type: ConnectorOwnerType,
    /// Identifiant du bénéficiaire.
    pub owner_id: String,
    /// Mode d'accès accordé.
    pub access_mode: ConnectorAccessMode,
    /// Politique de révision.
    pub revision_policy: ConnectorRevisionPolicy,
    /// Snapshot épinglé (requis si `revision_policy = pinned_revision`, interdit sinon).
    pub pinned_snapshot_id: Option<String>,
    /// Révision attendue (`0` pour création).
    pub expected_revision: Revision,
}

/// Requête d'affectation d'une portée documentaire (`AssignDocumentScope`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignDocumentScopeRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Identifiant d'affectation souhaité.
    pub assignment_id: String,
    /// Compte connecteur source.
    pub connector_account_id: String,
    /// Descripteur `JSON` objet de la portée documentaire.
    pub scope_descriptor: Value,
    /// Type de bénéficiaire.
    pub owner_type: ConnectorOwnerType,
    /// Identifiant du bénéficiaire.
    pub owner_id: String,
    /// Mode d'accès accordé.
    pub access_mode: ConnectorAccessMode,
    /// Politique de révision.
    pub revision_policy: ConnectorRevisionPolicy,
    /// Snapshot épinglé (requis si `revision_policy = pinned_revision`, interdit sinon).
    pub pinned_snapshot_id: Option<String>,
    /// Révision attendue (`0` pour création).
    pub expected_revision: Revision,
}

/// Requête de retrait d'une affectation (`RemoveAssignment`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveAssignmentRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Affectation à retirer.
    pub assignment_id: String,
    /// Révision attendue.
    pub expected_revision: Revision,
}

/// Résultat d'une commande portant sur une affectation connecteur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorAssignmentResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// État engagé de l'affectation.
    pub assignment: ConnectorAssignmentRecord,
}

/// Requête d'upsert d'une surveillance (`ConfigureWatch`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigureWatchRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Identifiant de la surveillance.
    pub watch_id: String,
    /// Compte connecteur surveillé (doit être `active`).
    pub connector_account_id: String,
    /// Portée `JSON` objet de la surveillance.
    pub scope: Value,
    /// Curseur fournisseur opaque éventuel.
    pub provider_cursor: Option<String>,
    /// Intervalle de polling en secondes (`30..=86400`).
    pub poll_interval_s: u32,
    /// État souhaité du watch.
    pub state: ConnectorWatchState,
    /// Horodatage de dernier polling éventuel (ms UTC).
    pub last_poll_at_ms: Option<TimestampMs>,
    /// Dernier code d'erreur éventuel.
    pub last_error_code: Option<String>,
    /// Révision attendue (`0` pour création).
    pub expected_revision: Revision,
}

/// Résultat d'une commande `ConfigureWatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWatchResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// État engagé de la surveillance.
    pub watch: ConnectorWatchRecord,
}

/// Requête de rafraîchissement d'une ressource et capture d'un snapshot immuable (`RefreshResource`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshResourceRequest {
    /// Contexte d'autorité et d'idempotence.
    pub command: ConnectorCommandContext,
    /// Identifiant interne de la ressource.
    pub resource_id: String,
    /// Compte connecteur ayant observé la ressource (doit être `active`).
    pub connector_account_id: String,
    /// Fournisseur documentaire (doit correspondre au compte).
    pub provider_kind: ConnectorProviderKind,
    /// Nature de la ressource.
    pub resource_kind: String,
    /// Identifiant natif côté fournisseur (immuable sur un `resource_id` existant).
    pub provider_object_id: String,
    /// Conteneur éventuel côté fournisseur (immuable sur un `resource_id` existant).
    pub container_id: Option<String>,
    /// Titre observé.
    pub title: String,
    /// Type MIME observé éventuel.
    pub mime_type: Option<String>,
    /// Références vers les parents directs.
    pub parent_refs: Vec<String>,
    /// URL affichable éventuelle.
    pub display_url: Option<String>,
    /// Indice de révision fournisseur éventuel.
    pub revision_hint: Option<String>,
    /// Capacités observées sur la ressource.
    pub capabilities: Vec<String>,
    /// État d'accès observé (`revoked` révoque atomiquement les affectations actives).
    pub access_state: ConnectorResourceAccessState,
    /// Horodatage d'observation des permissions (ms UTC).
    pub permissions_observed_at_ms: TimestampMs,
    /// Identifiant unique du snapshot immuable à enregistrer.
    pub snapshot_id: String,
    /// Référence de révision fournisseur du snapshot.
    pub revision_ref: String,
    /// Empreinte `SHA-256` d'un objet `live` présent dans `object_records`.
    pub content_hash: Sha256Digest,
    /// Version d'extraction utilisée.
    pub extraction_version: String,
    /// Cohérence de capture canonique.
    pub capture_consistency: CaptureConsistency,
    /// Taille originale en octets (doit égaler `object_records.byte_length`).
    pub byte_count: u64,
    /// Preuve éventuelle dans `evidence`.
    pub evidence_ref: Option<EvidenceId>,
}

/// Résultat d'une commande `RefreshResource`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshResourceResult {
    /// Reçu durable de la commande.
    pub receipt_id: ReceiptId,
    /// Ressource créée ou mise à jour.
    pub resource: ConnectorResourceRecord,
    /// Snapshot immuable nouvellement enregistré.
    pub snapshot: ConnectorResourceSnapshotRecord,
}

/// Changement documentaire observé lors d'une page `list_changes` (`ASTRA-142`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchPageChangeSpec {
    /// Identifiant interne proposé si la ressource est nouvelle.
    pub resource_id: String,
    /// Nature de ressource (`document`, `spreadsheet`, `page`, etc.).
    pub resource_kind: String,
    /// Identifiant natif côté fournisseur.
    pub provider_object_id: String,
    /// Conteneur éventuel (`drive_id`, etc.).
    pub container_id: Option<String>,
    /// Titre observé.
    pub title: String,
    /// Type MIME observé.
    pub mime_type: Option<String>,
    /// Références vers les parents directs.
    pub parent_refs: Vec<String>,
    /// URL affichable éventuelle.
    pub display_url: Option<String>,
    /// Capacités observées.
    pub capabilities: Vec<String>,
    /// Révision fournisseur exacte (utilisée pour la déduplication idempotente).
    pub revision_ref: String,
    /// Empreinte `SHA-256` de l'objet déjà publié `live` dans `object_records`.
    pub content_hash: Sha256Digest,
    /// Version d'extracteur appliquée.
    pub extraction_version: String,
    /// Cohérence de capture observée.
    pub capture_consistency: CaptureConsistency,
    /// Taille exacte en octets de l'objet publié.
    pub byte_count: u64,
    /// Horodatage distant d'observation (ms UTC).
    pub observed_at_ms: TimestampMs,
}

/// Requête d'engagement transactionnel d'une page de surveillance `list_changes` (`ASTRA-142`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchPollPageCommitRequest {
    /// Identifiant de la surveillance concernée.
    pub watch_id: String,
    /// Révision attendue de `connector_watches` (rejette un passage devenu caduc après pause/modif).
    pub expected_watch_revision: Revision,
    /// Changements documentaires de la page.
    pub changes: Vec<WatchPageChangeSpec>,
    /// Identifiants natifs supprimés (`tombstones`) explicitement rapportés par le fournisseur.
    pub tombstone_provider_object_ids: Vec<String>,
    /// Curseur opaque suivant retourné par le fournisseur.
    pub next_cursor: Option<String>,
    /// Indique si le cycle complet est achevé (`!page.has_more`) ; seul un cycle complet avance `last_poll_at_ms`.
    pub cycle_completed: bool,
    /// Horodatage d'observation de la page.
    pub observed_at_ms: Option<TimestampMs>,
}

/// Résultat d'engagement d'une page de surveillance (`ASTRA-142`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchPollPageCommitResult {
    /// Identifiant de la surveillance engagée.
    pub watch_id: String,
    /// Nouvelle révision monotone de `connector_watches`.
    pub new_revision: Revision,
    /// Nombre de changements appliqués (nouvelles révisions uniquement).
    pub applied_changes: usize,
    /// Nombre de changements ignorés car déjà acquis (déduplication par révision).
    pub skipped_duplicates: usize,
    /// Nombre de suppressions (`tombstones`) appliquées.
    pub applied_tombstones: usize,
    /// Nombre de générations d'index dérivé F009 invalidées (`obsolete`).
    pub invalidated_index_generations: usize,
    /// Indique si le cycle de surveillance complet s'est terminé.
    pub cycle_completed: bool,
}

/// Filtre de navigation hiérarchique (`BrowseResources`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowseResourcesQuery {
    /// Compte connecteur `active` à parcourir.
    pub connector_account_id: String,
    /// Filtre optionnel sur le conteneur.
    pub container_id: Option<String>,
    /// Filtre optionnel sur une référence de parent direct.
    pub parent_ref: Option<String>,
    /// Nombre maximal d'éléments (`1..=100`).
    pub limit: Option<u32>,
    /// Curseur opaque de pagination.
    pub opaque_cursor: Option<String>,
}

/// Filtre de recherche textuelle (`SearchResources`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchResourcesQuery {
    /// Compte connecteur optionnel (s'il est fourni, doit être `active`).
    pub connector_account_id: Option<String>,
    /// Fournisseur optionnel.
    pub provider_kind: Option<ConnectorProviderKind>,
    /// Nature de ressource optionnelle.
    pub resource_kind: Option<String>,
    /// Chaîne de recherche (insensible à la casse sur titre, objet fournisseur et MIME).
    pub query: String,
    /// Nombre maximal d'éléments (`1..=100`).
    pub limit: Option<u32>,
    /// Curseur opaque de pagination.
    pub opaque_cursor: Option<String>,
}

/// Page de ressources connecteur retournée par `BrowseResources` et `SearchResources`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorResourcePage {
    /// Ressources `accessible` d'un compte `active` uniquement.
    pub items: Vec<ConnectorResourceRecord>,
    /// Curseur opaque de la page suivante s'il reste des résultats.
    pub opaque_next_cursor: Option<String>,
    /// Couverture de la collecte.
    pub coverage: ConnectorListCoverage,
    /// Horodatage d'observation de la projection (ms UTC).
    pub observed_at_ms: TimestampMs,
    /// Source de lecture (`local`).
    pub source_kind: ConnectorListSourceKind,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

/// Vue détaillée d'une ressource (`GetResource`) incluant son dernier snapshot s'il existe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorResourceDetail {
    /// Métadonnées de la ressource.
    pub resource: ConnectorResourceRecord,
    /// Dernier snapshot immuable capturé pour cette ressource.
    pub latest_snapshot: Option<ConnectorResourceSnapshotRecord>,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

/// Requête de prévisualisation bornée d'une ressource (`PreviewResource`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewResourceQuery {
    /// Ressource à prévisualiser.
    pub resource_id: String,
    /// Snapshot précis à prévisualiser (ou dernier snapshot si absent).
    pub snapshot_id: Option<String>,
}

/// Projection de prévisualisation d'une ressource (`PreviewResource`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorResourcePreview {
    /// Ressource prévisualisée.
    pub resource: ConnectorResourceRecord,
    /// Snapshot matérialisé sélectionné.
    pub snapshot: ConnectorResourceSnapshotRecord,
    /// Type MIME stocké dans `object_records`.
    pub object_media_type: String,
    /// Taille stockée dans `object_records` en octets.
    pub object_byte_length: u64,
    /// État courant de l'objet (`live`, `tombstone`, etc.).
    pub object_state: String,
    /// Avertissements explicites de contenu manquant ou cohérence non vérifiée.
    pub warnings: Vec<String>,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

/// Filtre de liste des affectations (`ListAssignments`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListAssignmentsQuery {
    /// Filtre optionnel sur le compte connecteur.
    pub connector_account_id: Option<String>,
    /// Filtre optionnel sur le type de propriétaire.
    pub owner_type: Option<ConnectorOwnerType>,
    /// Filtre optionnel sur l'identifiant du propriétaire.
    pub owner_id: Option<String>,
    /// Filtre optionnel sur l'état de l'affectation.
    pub state: Option<ConnectorAssignmentState>,
    /// Filtre optionnel sur le type de cible.
    pub target_kind: Option<ConnectorTargetKind>,
    /// Nombre maximal d'éléments (`1..=100`).
    pub limit: Option<u32>,
    /// Curseur opaque de pagination.
    pub opaque_cursor: Option<String>,
}

/// Page d'affectations retournée par `ListAssignments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorAssignmentPage {
    /// Affectations de la page.
    pub items: Vec<ConnectorAssignmentRecord>,
    /// Curseur opaque suivant éventuel.
    pub opaque_next_cursor: Option<String>,
    /// Couverture de la lecture.
    pub coverage: ConnectorListCoverage,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

/// Filtre de liste des comptes connecteurs (`ListConnectorAccounts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListConnectorAccountsQuery {
    /// Filtre optionnel sur le fournisseur.
    pub provider_kind: Option<ConnectorProviderKind>,
    /// Filtre optionnel sur l'état du compte.
    pub state: Option<ConnectorAccountState>,
    /// Nombre maximal d'éléments (`1..=100`).
    pub limit: Option<u32>,
    /// Curseur opaque de pagination.
    pub opaque_cursor: Option<String>,
}

/// Page de comptes connecteurs retournée par `ListConnectorAccounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorAccountPage {
    /// Comptes de la page (sans aucun octet secret).
    pub items: Vec<ConnectorAccountRecord>,
    /// Curseur opaque suivant éventuel.
    pub opaque_next_cursor: Option<String>,
    /// Couverture de la lecture.
    pub coverage: ConnectorListCoverage,
    /// Watermark `SQLite` de la vue lectrice.
    pub watermark: EventCursor,
}

struct ReplayedReceipt {
    receipt: CommandReceipt,
    aggregate_id: String,
}

impl UnleashStore {
    /// Crée ou met à jour une tentative de connexion connecteur (`ConnectAccount`, F013).
    ///
    /// # Errors
    /// Refuse une lignée obsolète, un conflit d'idempotence ou de révision, un profil BYO sans
    /// `profile_ref`, une mutation de `provider_kind`/`client_profile`/`profile_ref` sur une
    /// connexion existante, un compte de réauthentification incompatible ou une expiration invalide.
    pub fn connect_account(
        &self,
        request: ConnectAccountRequest,
    ) -> Result<ConnectorConnectionResult, StoreError> {
        validate_connect_account_request(&request)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("ConnectAccount", &request)?;
            if let Some(replayed) = check_replay_tx(tx, &request.command, "ConnectAccount", digest)?
            {
                let connection =
                    read_connection_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("connexion absente au rejeu".to_owned())
                    })?;
                return Ok(ConnectorConnectionResult {
                    receipt_id: replayed.receipt.receipt_id,
                    connection,
                });
            }
            tx_connect_account(tx, &config, now, &request, digest)
        })
    }

    /// Finalise une connexion ouverte et crée ou réauthentifie le compte `connector_accounts`.
    ///
    /// Refuse toute tentative de remplacement par une autre identité fournisseur avec
    /// `CapabilityDenied/ACCOUNT_IDENTITY_MISMATCH` (contrat R6).
    ///
    /// # Errors
    /// Refuse une connexion absente, fermée ou expirée, un changement d'identité fournisseur
    /// (`AccountIdentityMismatch`), une référence de secret absente ou inactive, ou un conflit de
    /// révision/idempotence.
    pub fn complete_account_connection(
        &self,
        request: CompleteAccountConnectionRequest,
    ) -> Result<ConnectorAccountResult, StoreError> {
        validate_non_empty(&request.connection_id, "connection_id")?;
        validate_non_empty(&request.connector_account_id, "connector_account_id")?;
        if let Some(secret_ref_id) = &request.secret_ref_id {
            validate_non_empty(secret_ref_id, "secret_ref_id")?;
        }
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("CompleteAccountConnection", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "CompleteAccountConnection", digest)?
            {
                let account =
                    read_connector_account_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("compte absent au rejeu".to_owned())
                    })?;
                return Ok(ConnectorAccountResult {
                    receipt_id: replayed.receipt.receipt_id,
                    account,
                });
            }
            tx_complete_account_connection(tx, &config, now, &request, digest)
        })
    }

    /// Annule une tentative de connexion encore ouverte (`CancelAccountConnection`, F013).
    ///
    /// # Errors
    /// Refuse une connexion inconnue, déjà terminale, une révision obsolète ou un conflit
    /// d'idempotence.
    pub fn cancel_account_connection(
        &self,
        request: CancelAccountConnectionRequest,
    ) -> Result<ConnectorConnectionResult, StoreError> {
        validate_non_empty(&request.connection_id, "connection_id")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("CancelAccountConnection", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "CancelAccountConnection", digest)?
            {
                let connection =
                    read_connection_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("connexion absente au rejeu".to_owned())
                    })?;
                return Ok(ConnectorConnectionResult {
                    receipt_id: replayed.receipt.receipt_id,
                    connection,
                });
            }
            tx_cancel_account_connection(tx, &config, now, &request, digest)
        })
    }

    /// Déconnecte un compte connecteur sans altérer les snapshots ou manifests passés (`DisconnectAccount`).
    ///
    /// # Errors
    /// Refuse un compte inexistant, un conflit de révision ou d'idempotence.
    pub fn disconnect_account(
        &self,
        request: DisconnectAccountRequest,
    ) -> Result<ConnectorAccountResult, StoreError> {
        validate_non_empty(&request.connector_account_id, "connector_account_id")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("DisconnectAccount", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "DisconnectAccount", digest)?
            {
                let account =
                    read_connector_account_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("compte absent au rejeu".to_owned())
                    })?;
                return Ok(ConnectorAccountResult {
                    receipt_id: replayed.receipt.receipt_id,
                    account,
                });
            }
            tx_disconnect_account(tx, &config, now, &request, digest)
        })
    }

    /// Enregistre le verdict attribué et vérifié auprès du fournisseur pour `TestConnectorAccount`
    /// (`SEC-004`, `R6`).
    ///
    /// Exige obligatoirement une [`AttributedAccountVerification`] (liaison d'identité + scopes
    /// observés non vides) et une `secret_references` active pour toute transition vers `Active`.
    ///
    /// # Errors
    /// Refuse un compte inexistant, déconnecté, révoqué, une activation sans preuve distante,
    /// une rétrogradation d'`IdentityMismatch` vers `AccessUnverified`, un conflit de révision
    /// ou d'idempotence.
    pub fn test_connector_account_attributed(
        &self,
        request: TestConnectorAccountAttributedRequest,
    ) -> Result<ConnectorAccountResult, StoreError> {
        validate_non_empty(&request.connector_account_id, "connector_account_id")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("TestConnectorAccount", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "TestConnectorAccount", digest)?
            {
                let account =
                    read_connector_account_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("compte absent au rejeu".to_owned())
                    })?;
                return Ok(ConnectorAccountResult {
                    receipt_id: replayed.receipt.receipt_id,
                    account,
                });
            }
            tx_test_connector_account_attributed(tx, &config, now, &request, digest)
        })
    }

    /// Finalise atomiquement une connexion OAuth `PKCE` en enregistrant la référence opaque
    /// dans `secret_references`, en révoquant l'éventuelle génération précédente, et en liant
    /// le compte `connector_accounts` (`FUN-006`, `R6`).
    ///
    /// # Errors
    /// Refuse une connexion absente/fermée/expirée, un changement d'identité fournisseur
    /// (`AccountIdentityMismatch`), un backend `unavailable`, ou un conflit de révision/idempotence.
    pub fn complete_oauth_connection(
        &self,
        request: CompleteOAuthConnectionRequest,
    ) -> Result<ConnectorAccountResult, StoreError> {
        validate_non_empty(&request.connection_id, "connection_id")?;
        validate_non_empty(&request.connector_account_id, "connector_account_id")?;
        validate_non_empty(&request.secret_ref_id, "secret_ref_id")?;
        validate_non_empty(&request.opaque_secret_ref, "opaque_secret_ref")?;
        validate_non_empty(&request.backend_kind, "backend_kind")?;
        if request.backend_kind == "unavailable" {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::SecretAccessDenied,
                message: "backend de secrets OS indisponible pour finaliser OAuth".to_owned(),
            });
        }
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("CompleteOAuthConnection", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "CompleteOAuthConnection", digest)?
            {
                let account =
                    read_connector_account_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("compte absent au rejeu".to_owned())
                    })?;
                return Ok(ConnectorAccountResult {
                    receipt_id: replayed.receipt.receipt_id,
                    account,
                });
            }
            tx_complete_oauth_connection(tx, &config, now, &request, digest)
        })
    }

    /// Clôture une tentative de connexion ouverte en `expired` ou `failed` (`FUN-006`).
    ///
    /// # Errors
    /// Refuse une connexion absente, déjà terminale, ou un conflit de révision/idempotence.
    pub fn terminate_account_connection(
        &self,
        request: TerminateAccountConnectionRequest,
    ) -> Result<ConnectorConnectionResult, StoreError> {
        validate_non_empty(&request.connection_id, "connection_id")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("TerminateAccountConnection", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "TerminateAccountConnection", digest)?
            {
                let connection =
                    read_connection_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("connexion absente au rejeu".to_owned())
                    })?;
                return Ok(ConnectorConnectionResult {
                    receipt_id: replayed.receipt.receipt_id,
                    connection,
                });
            }
            tx_terminate_account_connection(tx, &config, now, &request, digest)
        })
    }

    /// Enregistre une divergence d'identité observée au callback `OAuth` sans remplacer la
    /// liaison ni les identifiants du compte existant, en suspendant les veilles actives (`FUN-006`, `R6`).
    ///
    /// # Errors
    /// Refuse une connexion absente/fermée, un compte absent ou un conflit de révision/idempotence.
    pub fn record_connection_identity_mismatch(
        &self,
        request: RecordConnectionIdentityMismatchRequest,
    ) -> Result<ConnectorConnectionResult, StoreError> {
        validate_non_empty(&request.connection_id, "connection_id")?;
        validate_non_empty(&request.connector_account_id, "connector_account_id")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("RecordConnectionIdentityMismatch", &request)?;
            if let Some(replayed) = check_replay_tx(
                tx,
                &request.command,
                "RecordConnectionIdentityMismatch",
                digest,
            )? {
                let connection =
                    read_connection_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("connexion absente au rejeu".to_owned())
                    })?;
                return Ok(ConnectorConnectionResult {
                    receipt_id: replayed.receipt.receipt_id,
                    connection,
                });
            }
            tx_record_connection_identity_mismatch(tx, &config, now, &request, digest)
        })
    }

    /// Affecte une ressource individuelle accessible à une entité (`AssignResource`, F013).
    ///
    /// # Errors
    /// Refuse un compte inactif, une ressource absente ou non `accessible`, une réactivation
    /// d'affectation `removed`/`access_revoked`, une incohérence `revision_policy`/`access_mode`,
    /// ou un conflit de révision/idempotence.
    pub fn assign_resource(
        &self,
        request: AssignResourceRequest,
    ) -> Result<ConnectorAssignmentResult, StoreError> {
        validate_non_empty(&request.assignment_id, "assignment_id")?;
        validate_non_empty(&request.connector_account_id, "connector_account_id")?;
        validate_non_empty(&request.resource_id, "resource_id")?;
        validate_non_empty(&request.owner_id, "owner_id")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("AssignResource", &request)?;
            if let Some(replayed) = check_replay_tx(tx, &request.command, "AssignResource", digest)?
            {
                let assignment =
                    read_assignment_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("affectation absente au rejeu".to_owned())
                    })?;
                return Ok(ConnectorAssignmentResult {
                    receipt_id: replayed.receipt.receipt_id,
                    assignment,
                });
            }
            tx_assign_resource(tx, &config, now, &request, digest)
        })
    }

    /// Affecte une portée documentaire à une entité (`AssignDocumentScope`, F013).
    ///
    /// # Errors
    /// Refuse un descripteur non-objet, un compte inactif, une réactivation d'affectation
    /// `removed`/`access_revoked`, une incohérence `revision_policy`/`access_mode` ou un conflit
    /// de révision/idempotence.
    pub fn assign_document_scope(
        &self,
        request: AssignDocumentScopeRequest,
    ) -> Result<ConnectorAssignmentResult, StoreError> {
        validate_non_empty(&request.assignment_id, "assignment_id")?;
        validate_non_empty(&request.connector_account_id, "connector_account_id")?;
        validate_non_empty(&request.owner_id, "owner_id")?;
        ensure_json_object(&request.scope_descriptor, "scope_descriptor")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("AssignDocumentScope", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "AssignDocumentScope", digest)?
            {
                let assignment =
                    read_assignment_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("affectation absente au rejeu".to_owned())
                    })?;
                return Ok(ConnectorAssignmentResult {
                    receipt_id: replayed.receipt.receipt_id,
                    assignment,
                });
            }
            tx_assign_document_scope(tx, &config, now, &request, digest)
        })
    }

    /// Retire une affectation documentaire existante (`RemoveAssignment`, F013).
    ///
    /// # Errors
    /// Refuse une affectation absente, déjà retirée, un conflit de révision ou d'idempotence.
    pub fn remove_assignment(
        &self,
        request: RemoveAssignmentRequest,
    ) -> Result<ConnectorAssignmentResult, StoreError> {
        validate_non_empty(&request.assignment_id, "assignment_id")?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("RemoveAssignment", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "RemoveAssignment", digest)?
            {
                let assignment =
                    read_assignment_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("affectation absente au rejeu".to_owned())
                    })?;
                return Ok(ConnectorAssignmentResult {
                    receipt_id: replayed.receipt.receipt_id,
                    assignment,
                });
            }
            tx_remove_assignment(tx, &config, now, &request, digest)
        })
    }

    /// Crée ou met à jour une surveillance de fraîcheur (`ConfigureWatch`, F013).
    ///
    /// # Errors
    /// Refuse `poll_interval_s` hors `[30..=86400]`, un compte absent ou non `active`, une portée
    /// non-objet ou un conflit de révision/idempotence.
    pub fn configure_watch(
        &self,
        request: ConfigureWatchRequest,
    ) -> Result<ConnectorWatchResult, StoreError> {
        validate_non_empty(&request.watch_id, "watch_id")?;
        validate_non_empty(&request.connector_account_id, "connector_account_id")?;
        ensure_json_object(&request.scope, "scope")?;
        if !(MIN_WATCH_POLL_INTERVAL_S..=MAX_WATCH_POLL_INTERVAL_S)
            .contains(&request.poll_interval_s)
        {
            return Err(invalid_arg(format!(
                "poll_interval_s '{}' hors borne [{MIN_WATCH_POLL_INTERVAL_S}..={MAX_WATCH_POLL_INTERVAL_S}]",
                request.poll_interval_s
            )));
        }
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("ConfigureWatch", &request)?;
            if let Some(replayed) = check_replay_tx(tx, &request.command, "ConfigureWatch", digest)?
            {
                let watch = read_watch_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                    StoreError::StorageCorrupt("watch absent au rejeu".to_owned())
                })?;
                return Ok(ConnectorWatchResult {
                    receipt_id: replayed.receipt.receipt_id,
                    watch,
                });
            }
            tx_configure_watch(tx, &config, now, &request, digest)
        })
    }

    /// Met à jour `connector_resources` et crée un snapshot immuable `connector_resource_snapshots`
    /// (`RefreshResource`, F013). Si `access_state == Revoked`, bascule atomiquement les
    /// `connector_assignments` actives de la ressource en `access_revoked`.
    ///
    /// # Errors
    /// Refuse un compte absent/non `active` ou de fournisseur divergent, une mutation de
    /// `(provider_object_id, container_id)` sur un `resource_id` existant, un objet `content_hash`
    /// absent/non `live` ou de taille divergente, une preuve absente ou un conflit d'idempotence.
    pub fn refresh_resource(
        &self,
        request: RefreshResourceRequest,
    ) -> Result<RefreshResourceResult, StoreError> {
        self.refresh_resource_with_observed_at(request, None, false)
    }

    /// Variante de [`Self::refresh_resource`] séparant explicitement l'horodatage d'observation
    /// distante (`snapshot_observed_at_ms`) de la date de traitement local (`ASTRA-141`).
    ///
    /// Lorsque `remote_source_observed` vaut `false`, l'événement indique explicitement une
    /// revalidation locale sans fabriquer de date distante.
    ///
    /// # Errors
    /// Identiques à [`Self::refresh_resource`].
    pub fn refresh_resource_with_observed_at(
        &self,
        request: RefreshResourceRequest,
        snapshot_observed_at_ms: Option<TimestampMs>,
        remote_source_observed: bool,
    ) -> Result<RefreshResourceResult, StoreError> {
        validate_refresh_resource_request(&request)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let digest = compute_digest("RefreshResource", &request)?;
            if let Some(replayed) =
                check_replay_tx(tx, &request.command, "RefreshResource", digest)?
            {
                let resource =
                    read_resource_any_conn(tx, &replayed.aggregate_id)?.ok_or_else(|| {
                        StoreError::StorageCorrupt("ressource absente au rejeu".to_owned())
                    })?;
                let snap_id = replayed
                    .receipt
                    .result_ref
                    .as_deref()
                    .and_then(|r| r.strip_prefix("connector-snapshot:"))
                    .ok_or_else(|| {
                        StoreError::StorageCorrupt("result_ref snapshot absent au rejeu".to_owned())
                    })?;
                let snapshot = read_snapshot_conn(tx, snap_id)?.ok_or_else(|| {
                    StoreError::StorageCorrupt("snapshot absent au rejeu".to_owned())
                })?;
                return Ok(RefreshResourceResult {
                    receipt_id: replayed.receipt.receipt_id,
                    resource,
                    snapshot,
                });
            }
            tx_refresh_resource(
                tx,
                &config,
                now,
                &request,
                digest,
                snapshot_observed_at_ms,
                remote_source_observed,
            )
        })
    }

    /// Liste les surveillances documentaires actives dues à l'instant `now_ms` (`ASTRA-142`).
    ///
    /// Inclut toute surveillance `active` dont `last_poll_at_ms IS NULL` (premier passage ou reprise
    /// après activation) ou dont `last_poll_at_ms + poll_interval_s * 1000 <= now_ms`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture `SQLite` échoue.
    pub fn list_due_connector_watches(
        &self,
        now_ms: TimestampMs,
    ) -> Result<Vec<ConnectorWatchRecord>, StoreError> {
        self.read_snapshot(|conn, _| {
            let mut stmt = conn.prepare(
                "SELECT w.watch_id, w.connector_account_id, w.scope_json, w.provider_cursor,
                        w.poll_interval_s, w.state, w.last_poll_at_ms, w.last_error_code,
                        w.revision, w.updated_at_ms
                   FROM connector_watches w
                   JOIN connector_accounts a ON a.connector_account_id = w.connector_account_id
                  WHERE w.state = 'active'
                    AND a.state = 'active'
                    AND (w.last_poll_at_ms IS NULL
                         OR (w.last_poll_at_ms + (w.poll_interval_s * 1000)) <= ?1)
                  ORDER BY COALESCE(w.last_poll_at_ms, 0) ASC, w.watch_id ASC",
            )?;
            let rows = stmt.query_map([now_ms.as_i64()], map_watch_row)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item??);
            }
            Ok(out)
        })
    }

    /// Indique si une révision fournisseur exacte est déjà acquise pour une ressource (`ASTRA-142`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture `SQLite` échoue.
    pub fn has_connector_resource_revision(
        &self,
        connector_account_id: &str,
        provider_object_id: &str,
        revision_ref: &str,
    ) -> Result<bool, StoreError> {
        let acc = connector_account_id.to_owned();
        let pid = provider_object_id.to_owned();
        let rev = revision_ref.to_owned();
        self.read_snapshot(move |conn, _| {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1
                      FROM connector_resource_snapshots s
                      JOIN connector_resources r ON r.resource_id = s.resource_id
                     WHERE s.connector_account_id = ?1
                       AND r.provider_object_id = ?2
                       AND s.revision_ref = ?3
                )",
                params![acc, pid, rev],
                |r| r.get(0),
            )?;
            Ok(exists)
        })
    }

    /// Engage atomiquement une page de surveillance `list_changes` (`ASTRA-142`) : vérifie que la
    /// surveillance reste `active` à la révision attendue (sinon rejette un passage obsolète après
    /// pause/déconnexion), déduplique les révisions déjà acquises, enregistre les instantanés et
    /// tombstones, invalide les générations d'index dérivé F009 des projets couverts et avance le
    /// curseur durable (en distinguant progression de page et fin de cycle complet).
    ///
    /// # Errors
    /// Retourne [`StoreError::RevisionConflict`] ou [`StoreError::ContractViolation`] si la
    /// surveillance a été mise en pause, modifiée ou déconnectée avant commit.
    #[expect(
        clippy::too_many_lines,
        reason = "Commit transactionnel atomique d'une page watch F013 (changements, tombstones, invalidation F009 et curseur)"
    )]
    pub fn apply_connector_watch_page(
        &self,
        req: WatchPollPageCommitRequest,
    ) -> Result<WatchPollPageCommitResult, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let watch = read_watch_conn(tx, &req.watch_id)?
                .ok_or_else(|| StoreError::NotFound(format!("watch '{}'", req.watch_id)))?;
            if watch.state != ConnectorWatchState::Active {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: format!("surveillance '{}' n'est plus active", req.watch_id),
                });
            }
            if watch.revision != req.expected_watch_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: watch.revision,
                    expected_revision: req.expected_watch_revision,
                    command_id: None,
                });
            }
            let account = ensure_active_account_conn(tx, &watch.connector_account_id)?;
            let effective_now = req.observed_at_ms.unwrap_or(now);

            let mut applied_changes = 0usize;
            let mut skipped_duplicates = 0usize;
            let mut applied_tombstones = 0usize;
            let mut touched_resource_ids: Vec<String> = Vec::new();

            for change in &req.changes {
                let already_acquired: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1
                          FROM connector_resource_snapshots s
                          JOIN connector_resources r ON r.resource_id = s.resource_id
                         WHERE s.connector_account_id = ?1
                           AND r.provider_object_id = ?2
                           AND s.revision_ref = ?3
                    )",
                    params![
                        watch.connector_account_id,
                        change.provider_object_id,
                        change.revision_ref
                    ],
                    |r| r.get(0),
                )?;
                if already_acquired {
                    skipped_duplicates += 1;
                    continue;
                }
                ensure_live_object_with_size_tx(tx, change.content_hash, change.byte_count)?;
                let existing_res_id: Option<String> = tx
                    .query_row(
                        "SELECT resource_id FROM connector_resources
                          WHERE connector_account_id = ?1 AND provider_object_id = ?2
                          ORDER BY resource_id ASC LIMIT 1",
                        params![watch.connector_account_id, change.provider_object_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let resource_id = existing_res_id.unwrap_or_else(|| change.resource_id.clone());
                let parent_refs_json = serde_json::to_string(&change.parent_refs)?;
                let capabilities_json = serde_json::to_string(&change.capabilities)?;
                let exists_by_id: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM connector_resources WHERE resource_id = ?1)",
                    [&resource_id],
                    |r| r.get(0),
                )?;
                if exists_by_id {
                    tx.execute(
                        "UPDATE connector_resources
                            SET title = ?1, mime_type = ?2, parent_refs_json = ?3,
                                display_url = ?4, revision_hint = ?5, capabilities_json = ?6,
                                access_state = 'accessible', permissions_observed_at_ms = ?7,
                                updated_at_ms = ?8
                          WHERE resource_id = ?9",
                        params![
                            change.title,
                            change.mime_type,
                            parent_refs_json,
                            change.display_url,
                            change.revision_ref,
                            capabilities_json,
                            change.observed_at_ms.as_i64(),
                            now.as_i64(),
                            resource_id
                        ],
                    )?;
                } else {
                    tx.execute(
                        "INSERT INTO connector_resources(
                            resource_id, connector_account_id, provider_kind, resource_kind,
                            provider_object_id, container_id, title, mime_type, parent_refs_json,
                            display_url, revision_hint, capabilities_json, access_state,
                            permissions_observed_at_ms, updated_at_ms
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'accessible', ?13, ?14)",
                        params![
                            resource_id,
                            watch.connector_account_id,
                            account.provider_kind.as_str(),
                            change.resource_kind,
                            change.provider_object_id,
                            change.container_id,
                            change.title,
                            change.mime_type,
                            parent_refs_json,
                            change.display_url,
                            change.revision_ref,
                            capabilities_json,
                            change.observed_at_ms.as_i64(),
                            now.as_i64(),
                        ],
                    )?;
                }
                let snap_id = format!("watch-snap-{}", config.id_generator.new_uuid());
                tx.execute(
                    "INSERT INTO connector_resource_snapshots(
                        snapshot_id, resource_id, connector_account_id, auth_generation, revision_ref,
                        content_hash, extraction_version, capture_consistency, byte_count, evidence_ref,
                        observed_at_ms
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10)",
                    params![
                        snap_id,
                        resource_id,
                        watch.connector_account_id,
                        u64_to_i64(account.auth_generation, "auth_generation")?,
                        change.revision_ref,
                        change.content_hash.as_prefixed_str(),
                        change.extraction_version,
                        change.capture_consistency.as_str(),
                        u64_to_i64(change.byte_count, "byte_count")?,
                        change.observed_at_ms.as_i64(),
                    ],
                )?;
                let event_rev =
                    next_event_aggregate_revision_tx(tx, "connector_resource", &resource_id)?;
                let daemon = read_daemon_state_tx(tx)?;
                let _ = append_watch_system_event_tx(
                    tx,
                    &config,
                    &daemon,
                    now,
                    "connector_resource",
                    &resource_id,
                    event_rev,
                    "DocumentSnapshotCreated",
                    &json!({
                        "resource_id": resource_id,
                        "snapshot_id": snap_id,
                        "watch_id": req.watch_id,
                        "revision_ref": change.revision_ref,
                        "observation_source": "remote_watch_poll",
                        "snapshot_observed_at_ms": change.observed_at_ms.as_i64(),
                        "processed_at_ms": now.as_i64(),
                    }),
                )?;
                touched_resource_ids.push(resource_id);
                applied_changes += 1;
            }

            for tomb_pid in &req.tombstone_provider_object_ids {
                let mut rstmt = tx.prepare(
                    "SELECT resource_id FROM connector_resources
                      WHERE connector_account_id = ?1 AND provider_object_id = ?2
                        AND access_state != 'missing_or_hidden'",
                )?;
                let rids: Vec<String> = rstmt
                    .query_map(params![watch.connector_account_id, tomb_pid], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                drop(rstmt);
                for rid in rids {
                    tx.execute(
                        "UPDATE connector_resources
                            SET access_state = 'missing_or_hidden',
                                permissions_observed_at_ms = ?1,
                                updated_at_ms = ?2
                          WHERE resource_id = ?3",
                        params![effective_now.as_i64(), now.as_i64(), rid],
                    )?;
                    tx.execute(
                        "UPDATE connector_assignments
                            SET state = 'access_revoked', revision = revision + 1, updated_at_ms = ?1
                          WHERE resource_id = ?2 AND state = 'active'",
                        params![now.as_i64(), rid],
                    )?;
                    let event_rev =
                        next_event_aggregate_revision_tx(tx, "connector_resource", &rid)?;
                    let daemon = read_daemon_state_tx(tx)?;
                    let _ = append_watch_system_event_tx(
                        tx,
                        &config,
                        &daemon,
                        now,
                        "connector_resource",
                        &rid,
                        event_rev,
                        "DocumentAccessRevoked",
                        &json!({
                            "resource_id": rid,
                            "watch_id": req.watch_id,
                            "reason": "remote_tombstone",
                        }),
                    )?;
                    touched_resource_ids.push(rid);
                    applied_tombstones += 1;
                }
            }

            let invalidated_index_generations = if touched_resource_ids.is_empty() {
                0
            } else {
                invalidate_derived_indexes_for_connector_account_tx(
                    tx,
                    &watch.connector_account_id,
                    &touched_resource_ids,
                    now,
                )?
            };

            let next_rev = watch.revision.next();
            let next_last_poll_at = if req.cycle_completed {
                Some(effective_now.as_i64())
            } else {
                watch.last_poll_at_ms.map(|ts| ts.as_i64())
            };
            tx.execute(
                "UPDATE connector_watches
                    SET provider_cursor = ?1,
                        last_poll_at_ms = ?2,
                        last_error_code = NULL,
                        revision = ?3,
                        updated_at_ms = ?4
                  WHERE watch_id = ?5",
                params![
                    req.next_cursor,
                    next_last_poll_at,
                    rev_to_i64(next_rev)?,
                    now.as_i64(),
                    req.watch_id,
                ],
            )?;

            Ok(WatchPollPageCommitResult {
                watch_id: req.watch_id,
                new_revision: next_rev,
                applied_changes,
                skipped_duplicates,
                applied_tombstones,
                invalidated_index_generations,
                cycle_completed: req.cycle_completed,
            })
        })
    }

    /// Bascule une surveillance active vers `resync_required` (curseur effacé) après expiration du
    /// curseur fournisseur (`ASTRA-142`) sans jamais élargir la portée sélectionnée.
    ///
    /// # Errors
    /// Retourne [`StoreError::RevisionConflict`] si la surveillance a été modifiée entre-temps.
    pub fn mark_connector_watch_resync_required(
        &self,
        watch_id: &str,
        expected_watch_revision: Revision,
        error_code: &str,
    ) -> Result<ConnectorWatchRecord, StoreError> {
        let wid = watch_id.to_owned();
        let code = error_code.to_owned();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let mut watch = read_watch_conn(tx, &wid)?
                .ok_or_else(|| StoreError::NotFound(format!("watch '{wid}'")))?;
            if watch.state != ConnectorWatchState::Active {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: format!("surveillance '{wid}' n'est plus active"),
                });
            }
            if watch.revision != expected_watch_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: watch.revision,
                    expected_revision: expected_watch_revision,
                    command_id: None,
                });
            }
            let next_rev = watch.revision.next();
            tx.execute(
                "UPDATE connector_watches
                    SET state = 'resync_required',
                        provider_cursor = NULL,
                        last_error_code = ?1,
                        revision = ?2,
                        updated_at_ms = ?3
                  WHERE watch_id = ?4",
                params![code, rev_to_i64(next_rev)?, now.as_i64(), wid],
            )?;
            watch.state = ConnectorWatchState::ResyncRequired;
            watch.provider_cursor = None;
            watch.last_error_code = Some(code);
            watch.revision = next_rev;
            watch.updated_at_ms = now;
            Ok(watch)
        })
    }

    /// Journalise une erreur transitoire ou limitation de quota sur une surveillance active tout en
    /// préservant intégralement son `provider_cursor` antérieur (`ASTRA-142`).
    ///
    /// # Errors
    /// Retourne [`StoreError::RevisionConflict`] si la surveillance a changé de révision.
    pub fn record_connector_watch_transient_error(
        &self,
        watch_id: &str,
        expected_watch_revision: Revision,
        error_code: &str,
    ) -> Result<ConnectorWatchRecord, StoreError> {
        let wid = watch_id.to_owned();
        let code = error_code.to_owned();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let mut watch = read_watch_conn(tx, &wid)?
                .ok_or_else(|| StoreError::NotFound(format!("watch '{wid}'")))?;
            if watch.state != ConnectorWatchState::Active {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: format!("surveillance '{wid}' n'est plus active"),
                });
            }
            if watch.revision != expected_watch_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: watch.revision,
                    expected_revision: expected_watch_revision,
                    command_id: None,
                });
            }
            let next_rev = watch.revision.next();
            tx.execute(
                "UPDATE connector_watches
                    SET last_error_code = ?1,
                        revision = ?2,
                        updated_at_ms = ?3
                  WHERE watch_id = ?4",
                params![code, rev_to_i64(next_rev)?, now.as_i64(), wid],
            )?;
            watch.last_error_code = Some(code);
            watch.revision = next_rev;
            watch.updated_at_ms = now;
            Ok(watch)
        })
    }

    /// Parcourt les ressources `accessible` d'un compte `active` (`BrowseResources`, F013).
    ///
    /// # Errors
    /// Refuse un `connector_account_id` vide, une limite ou un curseur invalide, ou un compte
    /// inexistant ou non `active`.
    pub fn browse_resources(
        &self,
        query: BrowseResourcesQuery,
    ) -> Result<ConnectorResourcePage, StoreError> {
        validate_non_empty(&query.connector_account_id, "connector_account_id")?;
        let limit = parse_limit(query.limit)?;
        let offset = parse_cursor(query.opaque_cursor.as_deref())?;
        let snapshot = self.project_snapshot(move |conn| {
            let _ = ensure_active_account_conn(conn, &query.connector_account_id)?;
            read_browse_resources_conn(conn, &query, limit, offset)
        })?;
        let (items, next_cursor, observed_at_ms) = snapshot.value;
        Ok(ConnectorResourcePage {
            items,
            opaque_next_cursor: next_cursor,
            coverage: ConnectorListCoverage::Complete,
            observed_at_ms,
            source_kind: ConnectorListSourceKind::Local,
            watermark: snapshot.cursor,
        })
    }

    /// Recherche dans les ressources `accessible` appartenant à un compte `active` (`SearchResources`, F013).
    ///
    /// # Errors
    /// Refuse une limite ou un curseur invalide, un compte explicitement filtré absent/inactif,
    /// ou une erreur de lecture `SQLite`.
    pub fn search_resources(
        &self,
        query: SearchResourcesQuery,
    ) -> Result<ConnectorResourcePage, StoreError> {
        let limit = parse_limit(query.limit)?;
        let offset = parse_cursor(query.opaque_cursor.as_deref())?;
        let snapshot = self.project_snapshot(move |conn| {
            if let Some(account_id) = &query.connector_account_id {
                let _ = ensure_active_account_conn(conn, account_id)?;
            }
            read_search_resources_conn(conn, &query, limit, offset)
        })?;
        let (items, next_cursor, observed_at_ms) = snapshot.value;
        Ok(ConnectorResourcePage {
            items,
            opaque_next_cursor: next_cursor,
            coverage: ConnectorListCoverage::Complete,
            observed_at_ms,
            source_kind: ConnectorListSourceKind::Local,
            watermark: snapshot.cursor,
        })
    }

    /// Lit une ressource `accessible` d'un compte `active` et son dernier snapshot (`GetResource`, F013).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la ressource est absente ou `missing_or_hidden`, et
    /// [`StoreError::CapabilityDenied`] si son accès ou son compte parent est révoqué/non vérifié/inactif.
    pub fn get_resource(&self, resource_id: &str) -> Result<ConnectorResourceDetail, StoreError> {
        validate_non_empty(resource_id, "resource_id")?;
        let target = resource_id.to_owned();
        let snapshot = self.project_snapshot(move |conn| {
            let resource = read_accessible_resource_conn(conn, &target)?;
            let latest_snapshot = read_latest_snapshot_conn(conn, &target)?;
            Ok((resource, latest_snapshot))
        })?;
        Ok(ConnectorResourceDetail {
            resource: snapshot.value.0,
            latest_snapshot: snapshot.value.1,
            watermark: snapshot.cursor,
        })
    }

    /// Retourne la projection de prévisualisation d'une ressource `accessible` d'un compte `active`
    /// (`PreviewResource`, F013).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la ressource ou le snapshot est absent/masqué,
    /// [`StoreError::CapabilityDenied`] si la ressource ou le compte parent est révoqué/non
    /// vérifié/inactif, ou [`StoreError::EvidenceUnavailable`] si aucun snapshot n'existe.
    pub fn preview_resource(
        &self,
        query: PreviewResourceQuery,
    ) -> Result<ConnectorResourcePreview, StoreError> {
        validate_non_empty(&query.resource_id, "resource_id")?;
        if let Some(snap_id) = &query.snapshot_id {
            validate_non_empty(snap_id, "snapshot_id")?;
        }
        let snapshot =
            self.project_snapshot(move |conn| read_preview_resource_conn(conn, &query))?;
        let (resource, snap, media_type, byte_length, obj_state, warnings) = snapshot.value;
        Ok(ConnectorResourcePreview {
            resource,
            snapshot: snap,
            object_media_type: media_type,
            object_byte_length: byte_length,
            object_state: obj_state,
            warnings,
            watermark: snapshot.cursor,
        })
    }

    /// Liste les affectations documentaires avec pagination (`ListAssignments`, F013).
    ///
    /// # Errors
    /// Refuse une limite ou un curseur invalide, ou une erreur de lecture `SQLite`.
    pub fn list_assignments(
        &self,
        query: ListAssignmentsQuery,
    ) -> Result<ConnectorAssignmentPage, StoreError> {
        let limit = parse_limit(query.limit)?;
        let offset = parse_cursor(query.opaque_cursor.as_deref())?;
        let snapshot =
            self.project_snapshot(move |conn| read_assignments_conn(conn, &query, limit, offset))?;
        Ok(ConnectorAssignmentPage {
            items: snapshot.value.0,
            opaque_next_cursor: snapshot.value.1,
            coverage: ConnectorListCoverage::Complete,
            watermark: snapshot.cursor,
        })
    }

    /// Liste les comptes connecteurs enregistrés sans jamais exposer de secret (`ListConnectorAccounts`).
    ///
    /// # Errors
    /// Refuse une limite ou un curseur invalide, ou une erreur de lecture `SQLite`.
    pub fn list_connector_accounts(
        &self,
        query: ListConnectorAccountsQuery,
    ) -> Result<ConnectorAccountPage, StoreError> {
        let limit = parse_limit(query.limit)?;
        let offset = parse_cursor(query.opaque_cursor.as_deref())?;
        let snapshot = self.project_snapshot(move |conn| {
            read_connector_accounts_conn(conn, &query, limit, offset)
        })?;
        Ok(ConnectorAccountPage {
            items: snapshot.value.0,
            opaque_next_cursor: snapshot.value.1,
            coverage: ConnectorListCoverage::Complete,
            watermark: snapshot.cursor,
        })
    }

    /// Lit un compte connecteur par identifiant (`GetConnectorAccount`, F013).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le compte est introuvable.
    pub fn get_connector_account(
        &self,
        connector_account_id: &str,
    ) -> Result<ConnectorAccountRecord, StoreError> {
        validate_non_empty(connector_account_id, "connector_account_id")?;
        let target = connector_account_id.to_owned();
        self.read_snapshot(move |conn, _| {
            let _ = read_daemon_state_conn(conn)?;
            read_connector_account_conn(conn, &target)?
                .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))
        })
    }

    /// Lit une tentative de connexion par identifiant (`GetAccountConnection`, F013).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la connexion est introuvable.
    pub fn get_account_connection(
        &self,
        connection_id: &str,
    ) -> Result<ConnectorConnectionRecord, StoreError> {
        validate_non_empty(connection_id, "connection_id")?;
        let target = connection_id.to_owned();
        self.read_snapshot(move |conn, _| {
            let _ = read_daemon_state_conn(conn)?;
            read_connection_conn(conn, &target)?
                .ok_or_else(|| StoreError::NotFound("connexion connecteur".to_owned()))
        })
    }
}

// ============================================================================
// Implémentations transactionnelles d'écriture
// ============================================================================

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique ConnectAccount (validations, upsert, événement et reçu)"
)]
fn tx_connect_account(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &ConnectAccountRequest,
    digest: Sha256Digest,
) -> Result<ConnectorConnectionResult, StoreError> {
    if req.expires_at_ms.as_i64() <= now.as_i64() {
        return Err(invalid_arg(
            "expires_at_ms doit être postérieur à l'horloge courante",
        ));
    }
    if let Some(account_id) = &req.connector_account_id {
        let existing_account = read_connector_account_conn(tx, account_id)?
            .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
        if existing_account.provider_kind != req.provider_kind {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::AccountIdentityMismatch,
                message: "le fournisseur de réauthentification diffère du compte existant"
                    .to_owned(),
            });
        }
    }

    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let scopes_json = serde_json::to_string(&req.requested_scopes)?;
    let remediation_json = req
        .remediation
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let target_state = req.initial_state.to_connection_state();

    let (new_rev, created_at_ms, created_by_actor) = if let Some(current) =
        read_connection_conn(tx, &req.connection_id)?
    {
        ensure_revision(
            current.revision,
            req.expected_revision,
            req.command.command_id,
        )?;
        if !current.state.is_open() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!(
                    "connexion '{}' déjà terminale ({})",
                    req.connection_id,
                    current.state.as_str()
                ),
            });
        }
        if current.provider_kind != req.provider_kind
            || current.client_profile != req.client_profile
            || current.profile_ref != req.profile_ref
        {
            return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message:
                        "provider_kind, client_profile et profile_ref sont immuables sur une connexion existante"
                            .to_owned(),
                });
        }
        let next_rev = current.revision.next();
        tx.execute(
            "UPDATE connector_account_connections
                SET connector_account_id = ?1,
                    requested_scopes_json = ?2,
                    state = ?3,
                    consent_url = ?4,
                    remediation_json = ?5,
                    command_receipt_id = ?6,
                    expires_at_ms = ?7,
                    revision = ?8,
                    updated_at_ms = ?9
              WHERE connection_id = ?10",
            params![
                req.connector_account_id,
                scopes_json,
                target_state.as_str(),
                req.consent_url,
                remediation_json,
                receipt_id.to_string(),
                req.expires_at_ms.as_i64(),
                rev_to_i64(next_rev)?,
                now.as_i64(),
                req.connection_id,
            ],
        )?;
        (next_rev, current.created_at_ms, current.created_by_actor)
    } else {
        ensure_revision(
            Revision::INITIAL,
            req.expected_revision,
            req.command.command_id,
        )?;
        let next_rev = Revision::new(1);
        tx.execute(
            "INSERT INTO connector_account_connections(
                connection_id, connector_account_id, provider_kind, client_profile, profile_ref,
                requested_scopes_json, state, consent_url, remediation_json, failure_reason_code,
                command_receipt_id, expires_at_ms, created_by_actor, revision, created_at_ms,
                updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11, ?12, ?13, ?14, ?14)",
            params![
                req.connection_id,
                req.connector_account_id,
                req.provider_kind.as_str(),
                req.client_profile.as_str(),
                req.profile_ref,
                scopes_json,
                target_state.as_str(),
                req.consent_url,
                remediation_json,
                receipt_id.to_string(),
                req.expires_at_ms.as_i64(),
                req.command.actor_id.as_str(),
                rev_to_i64(next_rev)?,
                now.as_i64(),
            ],
        )?;
        (next_rev, now, req.command.actor_id.to_string())
    };

    let connection = ConnectorConnectionRecord {
        connection_id: req.connection_id.clone(),
        connector_account_id: req.connector_account_id.clone(),
        provider_kind: req.provider_kind,
        client_profile: req.client_profile,
        profile_ref: req.profile_ref.clone(),
        requested_scopes: req.requested_scopes.clone(),
        state: target_state,
        consent_url: req.consent_url.clone(),
        remediation: req.remediation.clone(),
        failure_reason_code: None,
        command_receipt_id: Some(receipt_id),
        expires_at_ms: req.expires_at_ms,
        created_by_actor,
        revision: new_rev,
        created_at_ms,
        updated_at_ms: now,
    };
    let event_payload = json!({
        "connection_id": req.connection_id,
        "provider_kind": req.provider_kind.as_str(),
        "state": target_state.as_str(),
        "revision": new_rev.as_u64(),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_connection",
        &req.connection_id,
        new_rev,
        "ConnectorAccountConnectionUpdated",
        None,
        &event_payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "ConnectAccount",
        digest,
        &req.connection_id,
        new_rev,
        Some(seq),
        Some(format!("connector-connection:{}", req.connection_id)),
    )?;
    Ok(ConnectorConnectionResult {
        receipt_id,
        connection,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Finalisation atomique de connexion, vérification de secret actif et liaison d'identité F013"
)]
fn tx_complete_account_connection(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &CompleteAccountConnectionRequest,
    digest: Sha256Digest,
) -> Result<ConnectorAccountResult, StoreError> {
    let conn_row = read_connection_conn(tx, &req.connection_id)?
        .ok_or_else(|| StoreError::NotFound("connexion connecteur".to_owned()))?;
    ensure_revision(
        conn_row.revision,
        req.expected_connection_revision,
        req.command.command_id,
    )?;
    if !conn_row.state.is_open() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "connexion '{}' n'est pas ouverte ({})",
                req.connection_id,
                conn_row.state.as_str()
            ),
        });
    }
    if now.as_i64() > conn_row.expires_at_ms.as_i64() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("connexion '{}' expirée", req.connection_id),
        });
    }
    if let Some(bound_account) = &conn_row.connector_account_id
        && bound_account != &req.connector_account_id
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccountIdentityMismatch,
            message: "la connexion de réauthentification cible un autre compte connecteur"
                .to_owned(),
        });
    }
    if let Some(secret_ref_id) = &req.secret_ref_id {
        ensure_active_secret_reference_tx(tx, secret_ref_id)?;
    }

    let binding_digest = req
        .principal_binding
        .compute_binding_digest(conn_row.provider_kind)?
        .as_prefixed_str();
    let scopes_json = serde_json::to_string(&req.consented_scopes)?;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());

    let account =
        upsert_bound_connector_account_tx(tx, now, &conn_row, req, &binding_digest, &scopes_json)?;

    let next_conn_rev = conn_row.revision.next();
    tx.execute(
        "UPDATE connector_account_connections
            SET connector_account_id = ?1,
                state = 'connected',
                command_receipt_id = ?2,
                revision = ?3,
                updated_at_ms = ?4
          WHERE connection_id = ?5",
        params![
            account.connector_account_id,
            receipt_id.to_string(),
            rev_to_i64(next_conn_rev)?,
            now.as_i64(),
            req.connection_id,
        ],
    )?;

    let event_payload = json!({
        "connection_id": req.connection_id,
        "connector_account_id": account.connector_account_id,
        "provider_kind": account.provider_kind.as_str(),
        "auth_generation": account.auth_generation,
        "binding_digest": account.binding_digest,
        "state": account.state.as_str(),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_account",
        &account.connector_account_id,
        account.revision,
        "ConnectorAccountConnected",
        None,
        &event_payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "CompleteAccountConnection",
        digest,
        &account.connector_account_id,
        account.revision,
        Some(seq),
        Some(format!(
            "connector-account:{}",
            account.connector_account_id
        )),
    )?;
    Ok(ConnectorAccountResult {
        receipt_id,
        account,
    })
}

fn upsert_bound_connector_account_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    conn_row: &ConnectorConnectionRecord,
    req: &CompleteAccountConnectionRequest,
    binding_digest: &str,
    scopes_json: &str,
) -> Result<ConnectorAccountRecord, StoreError> {
    if let Some(existing) = read_connector_account_conn(tx, &req.connector_account_id)? {
        if existing.provider_kind != conn_row.provider_kind
            || existing.principal_binding != req.principal_binding
            || existing.binding_digest != binding_digest
        {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::AccountIdentityMismatch,
                message: format!(
                    "changement d'identité interdit sur le compte '{}'",
                    req.connector_account_id
                ),
            });
        }
        if let Some(expected_acc_rev) = req.expected_account_revision {
            ensure_revision(existing.revision, expected_acc_rev, req.command.command_id)?;
        }
        let next_rev = existing.revision.next();
        let next_auth_gen = existing.auth_generation.saturating_add(1);
        tx.execute(
            "UPDATE connector_accounts
                SET client_profile = ?1,
                    profile_ref = ?2,
                    auth_generation = ?3,
                    secret_ref_id = ?4,
                    consented_scopes_json = ?5,
                    state = 'active',
                    revision = ?6,
                    updated_at_ms = ?7
              WHERE connector_account_id = ?8",
            params![
                conn_row.client_profile.as_str(),
                conn_row.profile_ref,
                u64_to_i64(next_auth_gen, "auth_generation")?,
                req.secret_ref_id,
                scopes_json,
                rev_to_i64(next_rev)?,
                now.as_i64(),
                req.connector_account_id,
            ],
        )?;
        Ok(ConnectorAccountRecord {
            connector_account_id: existing.connector_account_id,
            provider_kind: existing.provider_kind,
            client_profile: conn_row.client_profile,
            profile_ref: conn_row.profile_ref.clone(),
            principal_binding: existing.principal_binding,
            binding_digest: existing.binding_digest,
            auth_generation: next_auth_gen,
            secret_ref_id: req.secret_ref_id.clone(),
            consented_scopes: req.consented_scopes.clone(),
            state: ConnectorAccountState::Active,
            revision: next_rev,
            created_at_ms: existing.created_at_ms,
            updated_at_ms: now,
        })
    } else {
        if let Some(expected_acc_rev) = req.expected_account_revision {
            ensure_revision(Revision::INITIAL, expected_acc_rev, req.command.command_id)?;
        }
        let next_rev = Revision::new(1);
        tx.execute(
            "INSERT INTO connector_accounts(
                connector_account_id, provider_kind, client_profile, profile_ref,
                principal_issuer, principal_subject_type, principal_subject_id,
                tenant_or_workspace_id, binding_digest, auth_generation, secret_ref_id,
                consented_scopes_json, state, revision, created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, 'active', ?12, ?13, ?13)",
            params![
                req.connector_account_id,
                conn_row.provider_kind.as_str(),
                conn_row.client_profile.as_str(),
                conn_row.profile_ref,
                req.principal_binding.principal_issuer,
                req.principal_binding.principal_subject_type.as_str(),
                req.principal_binding.principal_subject_id,
                req.principal_binding.tenant_or_workspace_id,
                binding_digest,
                req.secret_ref_id,
                scopes_json,
                rev_to_i64(next_rev)?,
                now.as_i64(),
            ],
        )?;
        Ok(ConnectorAccountRecord {
            connector_account_id: req.connector_account_id.clone(),
            provider_kind: conn_row.provider_kind,
            client_profile: conn_row.client_profile,
            profile_ref: conn_row.profile_ref.clone(),
            principal_binding: req.principal_binding.clone(),
            binding_digest: binding_digest.to_owned(),
            auth_generation: 1,
            secret_ref_id: req.secret_ref_id.clone(),
            consented_scopes: req.consented_scopes.clone(),
            state: ConnectorAccountState::Active,
            revision: next_rev,
            created_at_ms: now,
            updated_at_ms: now,
        })
    }
}

fn tx_cancel_account_connection(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &CancelAccountConnectionRequest,
    digest: Sha256Digest,
) -> Result<ConnectorConnectionResult, StoreError> {
    let mut current = read_connection_conn(tx, &req.connection_id)?
        .ok_or_else(|| StoreError::NotFound("connexion connecteur".to_owned()))?;
    ensure_revision(
        current.revision,
        req.expected_revision,
        req.command.command_id,
    )?;
    if !current.state.is_open() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "connexion '{}' déjà terminale ({})",
                req.connection_id,
                current.state.as_str()
            ),
        });
    }
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let next_rev = current.revision.next();
    tx.execute(
        "UPDATE connector_account_connections
            SET state = 'cancelled',
                failure_reason_code = ?1,
                command_receipt_id = ?2,
                revision = ?3,
                updated_at_ms = ?4
          WHERE connection_id = ?5",
        params![
            req.reason_code,
            receipt_id.to_string(),
            rev_to_i64(next_rev)?,
            now.as_i64(),
            req.connection_id,
        ],
    )?;
    current.state = ConnectorConnectionState::Cancelled;
    current.failure_reason_code.clone_from(&req.reason_code);
    current.command_receipt_id = Some(receipt_id);
    current.revision = next_rev;
    current.updated_at_ms = now;

    let payload = json!({
        "connection_id": req.connection_id,
        "state": "cancelled",
        "reason_code": req.reason_code,
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_connection",
        &req.connection_id,
        next_rev,
        "ConnectorAccountConnectionCancelled",
        None,
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "CancelAccountConnection",
        digest,
        &req.connection_id,
        next_rev,
        Some(seq),
        Some(format!("connector-connection:{}", req.connection_id)),
    )?;
    Ok(ConnectorConnectionResult {
        receipt_id,
        connection: current,
    })
}

fn tx_disconnect_account(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &DisconnectAccountRequest,
    digest: Sha256Digest,
) -> Result<ConnectorAccountResult, StoreError> {
    let mut current = read_connector_account_conn(tx, &req.connector_account_id)?
        .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
    ensure_revision(
        current.revision,
        req.expected_revision,
        req.command.command_id,
    )?;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let next_rev = current.revision.next();
    let effective_updated_at = if current.state == ConnectorAccountState::Disconnected {
        current.updated_at_ms
    } else {
        now
    };
    tx.execute(
        "UPDATE connector_accounts
            SET state = 'disconnected',
                secret_ref_id = NULL,
                revision = ?1,
                updated_at_ms = ?2
          WHERE connector_account_id = ?3",
        params![
            rev_to_i64(next_rev)?,
            effective_updated_at.as_i64(),
            req.connector_account_id
        ],
    )?;
    current.state = ConnectorAccountState::Disconnected;
    current.secret_ref_id = None;
    current.revision = next_rev;
    current.updated_at_ms = effective_updated_at;

    let payload = json!({
        "connector_account_id": req.connector_account_id,
        "state": "disconnected",
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_account",
        &req.connector_account_id,
        next_rev,
        "ConnectorAccountDisconnected",
        None,
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "DisconnectAccount",
        digest,
        &req.connector_account_id,
        next_rev,
        Some(seq),
        Some(format!("connector-account:{}", req.connector_account_id)),
    )?;
    Ok(ConnectorAccountResult {
        receipt_id,
        account: current,
    })
}

fn ensure_test_account_preconditions(
    current: &ConnectorAccountRecord,
    expected_revision: Revision,
    command_id: CommandId,
    outcome: ConnectorAccountTestOutcome,
) -> Result<(), StoreError> {
    ensure_revision(current.revision, expected_revision, command_id)?;
    if current.state == ConnectorAccountState::Disconnected {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "impossible de tester le compte déconnecté '{}'",
                current.connector_account_id
            ),
        });
    }
    if current.state == ConnectorAccountState::AccessRevoked
        && outcome != ConnectorAccountTestOutcome::AccessRevoked
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessRevoked,
            message: format!(
                "compte révoqué '{}' ne peut pas être réactivé sans réauthentification",
                current.connector_account_id
            ),
        });
    }
    if current.state == ConnectorAccountState::IdentityMismatch
        && outcome == ConnectorAccountTestOutcome::AccessUnverified
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from(
                "un compte identity_mismatch ne peut pas être masqué en access_unverified",
            ),
        });
    }
    Ok(())
}

fn pause_active_watches_for_account_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &ConnectorCommandContext,
    receipt_id: ReceiptId,
    connector_account_id: &str,
) -> Result<Option<i64>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT watch_id, revision
           FROM connector_watches
          WHERE connector_account_id = ?1 AND state = 'active'
          ORDER BY watch_id ASC",
    )?;
    let rows = stmt
        .query_map([connector_account_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let mut last_seq = None;
    for (watch_id, rev_i64) in rows {
        let next_rev = i64_to_rev(rev_i64)?.next();
        tx.execute(
            "UPDATE connector_watches
                SET state = 'paused',
                    revision = ?1,
                    updated_at_ms = ?2
              WHERE watch_id = ?3",
            params![rev_to_i64(next_rev)?, now.as_i64(), watch_id],
        )?;
        let seq = append_event_tx(
            tx,
            config,
            now,
            cmd,
            receipt_id,
            "connector_watch",
            &watch_id,
            next_rev,
            "ConnectorWatchConfigured",
            None,
            &json!({
                "watch_id": watch_id,
                "connector_account_id": connector_account_id,
                "state": "paused",
            }),
        )?;
        last_seq = Some(seq);
    }
    Ok(last_seq)
}

fn apply_attributed_active_proof_tx(
    tx: &Transaction<'_>,
    current: &mut ConnectorAccountRecord,
    verification: Option<&AttributedAccountVerification>,
) -> Result<(), StoreError> {
    let Some(verif) = verification else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from(
                "TestConnectorAccount Active exige une vérification distante attribuée",
            ),
        });
    };
    if verif.observed_scopes.is_empty()
        || verif.observed_scopes.iter().any(|s| s.trim().is_empty())
        || verif.identity_proof.trim().is_empty()
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from(
                "scopes observés et preuve d'identité non vides requis pour activation",
            ),
        });
    }
    let sec_id = current
        .secret_ref_id
        .as_deref()
        .ok_or_else(|| StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAuthRequired,
            message: String::from("référence de secret absente pour activer le compte"),
        })?;
    ensure_active_secret_reference_tx(tx, sec_id)?;

    let computed_digest = verif
        .observed_binding
        .compute_binding_digest(current.provider_kind)?;
    if computed_digest != verif.binding_digest {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("binding_digest attribué incohérent avec la liaison observée"),
        });
    }
    let computed_str = computed_digest.as_prefixed_str();
    if verif.observed_binding != current.principal_binding || computed_str != current.binding_digest
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccountIdentityMismatch,
            message: String::from("identité distante divergente de la liaison enregistrée"),
        });
    }
    current.consented_scopes.clone_from(&verif.observed_scopes);
    Ok(())
}

fn tx_test_connector_account_attributed(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &TestConnectorAccountAttributedRequest,
    digest: Sha256Digest,
) -> Result<ConnectorAccountResult, StoreError> {
    let mut current = read_connector_account_conn(tx, &req.connector_account_id)?
        .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
    ensure_test_account_preconditions(
        &current,
        req.expected_revision,
        req.command.command_id,
        req.outcome,
    )?;

    let next_state = req.outcome.to_account_state();
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let next_rev = current.revision.next();

    if req.outcome == ConnectorAccountTestOutcome::Active {
        apply_attributed_active_proof_tx(tx, &mut current, req.verification.as_ref())?;
    }

    let scopes_json = serde_json::to_string(&current.consented_scopes)?;
    tx.execute(
        "UPDATE connector_accounts
            SET consented_scopes_json = ?1,
                state = ?2,
                revision = ?3,
                updated_at_ms = ?4
          WHERE connector_account_id = ?5",
        params![
            scopes_json,
            next_state.as_str(),
            rev_to_i64(next_rev)?,
            now.as_i64(),
            req.connector_account_id,
        ],
    )?;
    current.state = next_state;
    current.revision = next_rev;
    current.updated_at_ms = now;

    if next_state == ConnectorAccountState::IdentityMismatch {
        let _ = pause_active_watches_for_account_tx(
            tx,
            config,
            now,
            &req.command,
            receipt_id,
            &req.connector_account_id,
        )?;
    }
    let payload = json!({
        "connector_account_id": req.connector_account_id,
        "state": next_state.as_str(),
        "verification": req.verification,
        "auth_mode": req.auth_mode,
        "detail": req.detail,
    });
    let tested_seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_account",
        &req.connector_account_id,
        next_rev,
        "ConnectorAccountTested",
        None,
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "TestConnectorAccount",
        digest,
        &req.connector_account_id,
        next_rev,
        Some(tested_seq),
        Some(format!("connector-account:{}", req.connector_account_id)),
    )?;
    Ok(ConnectorAccountResult {
        receipt_id,
        account: current,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Finalisation atomique OAuth PKCE : insertion secret_references, rotation génération et connexion"
)]
fn tx_complete_oauth_connection(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &CompleteOAuthConnectionRequest,
    digest: Sha256Digest,
) -> Result<ConnectorAccountResult, StoreError> {
    let conn_row = read_connection_conn(tx, &req.connection_id)?
        .ok_or_else(|| StoreError::NotFound("connexion connecteur".to_owned()))?;
    ensure_revision(
        conn_row.revision,
        req.expected_connection_revision,
        req.command.command_id,
    )?;
    if !conn_row.state.is_open() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "connexion '{}' n'est pas ouverte ({})",
                req.connection_id,
                conn_row.state.as_str()
            ),
        });
    }
    if now.as_i64() > conn_row.expires_at_ms.as_i64() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("connexion '{}' expirée", req.connection_id),
        });
    }
    if let Some(bound_account) = &conn_row.connector_account_id
        && bound_account != &req.connector_account_id
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccountIdentityMismatch,
            message: "la connexion de réauthentification cible un autre compte connecteur"
                .to_owned(),
        });
    }
    if req.consented_scopes.is_empty() || req.consented_scopes.iter().any(|s| s.trim().is_empty()) {
        return Err(invalid_arg("consented_scopes non vides requis pour OAuth"));
    }

    let binding_digest = req
        .principal_binding
        .compute_binding_digest(conn_row.provider_kind)?
        .as_prefixed_str();

    let existing_opt = read_connector_account_conn(tx, &req.connector_account_id)?;
    if let Some(ref existing) = existing_opt
        && let Some(ref prev_sec_id) = existing.secret_ref_id
        && prev_sec_id != &req.secret_ref_id
    {
        tx.execute(
            "UPDATE secret_references
                SET status = CASE WHEN status = 'revoked_remote' THEN 'revoked_remote' ELSE 'revoked_local' END,
                    local_revoked_at_ms = COALESCE(local_revoked_at_ms, ?1),
                    local_purge_pending = 1,
                    local_purge_error = NULL,
                    revision = revision + 1,
                    updated_at_ms = ?1
              WHERE secret_ref_id = ?2",
            params![now.as_i64(), prev_sec_id],
        )?;
    }

    tx.execute(
        "INSERT INTO secret_references(
            secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind,
            target_kind, target_id, scope_kind, scope_id, backend_kind,
            status, revision, created_at_ms, updated_at_ms
         ) VALUES(?1, ?2, 'connectors', 'connector_auth', 'oauth_refresh_token',
                  'connector', ?3, 'user', 'default', ?4, 'active', 1, ?5, ?5)",
        params![
            req.secret_ref_id,
            req.opaque_secret_ref,
            req.connector_account_id,
            req.backend_kind,
            now.as_i64(),
        ],
    )?;

    let scopes_json = serde_json::to_string(&req.consented_scopes)?;
    let compat_req = CompleteAccountConnectionRequest {
        command: req.command.clone(),
        connection_id: req.connection_id.clone(),
        connector_account_id: req.connector_account_id.clone(),
        expected_connection_revision: req.expected_connection_revision,
        expected_account_revision: req.expected_account_revision,
        principal_binding: req.principal_binding.clone(),
        secret_ref_id: Some(req.secret_ref_id.clone()),
        consented_scopes: req.consented_scopes.clone(),
    };
    let account = upsert_bound_connector_account_tx(
        tx,
        now,
        &conn_row,
        &compat_req,
        &binding_digest,
        &scopes_json,
    )?;

    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let next_conn_rev = conn_row.revision.next();
    tx.execute(
        "UPDATE connector_account_connections
            SET connector_account_id = ?1,
                state = 'connected',
                command_receipt_id = ?2,
                revision = ?3,
                updated_at_ms = ?4
          WHERE connection_id = ?5",
        params![
            account.connector_account_id,
            receipt_id.to_string(),
            rev_to_i64(next_conn_rev)?,
            now.as_i64(),
            req.connection_id,
        ],
    )?;

    let event_payload = json!({
        "connection_id": req.connection_id,
        "connector_account_id": account.connector_account_id,
        "provider_kind": account.provider_kind.as_str(),
        "auth_generation": account.auth_generation,
        "binding_digest": account.binding_digest,
        "state": account.state.as_str(),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_account",
        &account.connector_account_id,
        account.revision,
        "ConnectorAccountConnected",
        None,
        &event_payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "CompleteOAuthConnection",
        digest,
        &account.connector_account_id,
        account.revision,
        Some(seq),
        Some(format!(
            "connector-account:{}",
            account.connector_account_id
        )),
    )?;
    Ok(ConnectorAccountResult {
        receipt_id,
        account,
    })
}

fn tx_terminate_account_connection(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &TerminateAccountConnectionRequest,
    digest: Sha256Digest,
) -> Result<ConnectorConnectionResult, StoreError> {
    let mut current = read_connection_conn(tx, &req.connection_id)?
        .ok_or_else(|| StoreError::NotFound("connexion connecteur".to_owned()))?;
    ensure_revision(
        current.revision,
        req.expected_revision,
        req.command.command_id,
    )?;
    if !current.state.is_open() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "connexion '{}' déjà terminale ({})",
                req.connection_id,
                current.state.as_str()
            ),
        });
    }
    let next_state = match req.outcome {
        ConnectionTerminationOutcome::Expired => ConnectorConnectionState::Expired,
        ConnectionTerminationOutcome::Failed => ConnectorConnectionState::Failed,
    };
    let event_type = match req.outcome {
        ConnectionTerminationOutcome::Expired => "ConnectorAccountConnectionExpired",
        ConnectionTerminationOutcome::Failed => "ConnectorAccountConnectionFailed",
    };
    let remediation_json = req
        .remediation
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let next_rev = current.revision.next();
    tx.execute(
        "UPDATE connector_account_connections
            SET state = ?1,
                failure_reason_code = ?2,
                remediation_json = ?3,
                command_receipt_id = ?4,
                revision = ?5,
                updated_at_ms = ?6
          WHERE connection_id = ?7",
        params![
            next_state.as_str(),
            req.failure_reason_code,
            remediation_json,
            receipt_id.to_string(),
            rev_to_i64(next_rev)?,
            now.as_i64(),
            req.connection_id,
        ],
    )?;
    current.state = next_state;
    current
        .failure_reason_code
        .clone_from(&req.failure_reason_code);
    current.remediation.clone_from(&req.remediation);
    current.command_receipt_id = Some(receipt_id);
    current.revision = next_rev;
    current.updated_at_ms = now;

    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_connection",
        &req.connection_id,
        next_rev,
        event_type,
        None,
        &json!({
            "connection_id": req.connection_id,
            "state": next_state.as_str(),
            "failure_reason_code": req.failure_reason_code,
        }),
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "TerminateAccountConnection",
        digest,
        &req.connection_id,
        next_rev,
        Some(seq),
        Some(format!("connector-connection:{}", req.connection_id)),
    )?;
    Ok(ConnectorConnectionResult {
        receipt_id,
        connection: current,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique mismatch identité sur reconnexion OAuth + pause des veilles"
)]
fn tx_record_connection_identity_mismatch(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RecordConnectionIdentityMismatchRequest,
    digest: Sha256Digest,
) -> Result<ConnectorConnectionResult, StoreError> {
    let mut conn_row = read_connection_conn(tx, &req.connection_id)?
        .ok_or_else(|| StoreError::NotFound("connexion connecteur".to_owned()))?;
    ensure_revision(
        conn_row.revision,
        req.expected_connection_revision,
        req.command.command_id,
    )?;
    if !conn_row.state.is_open() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "connexion '{}' déjà terminale ({})",
                req.connection_id,
                conn_row.state.as_str()
            ),
        });
    }
    let existing_acc = read_connector_account_conn(tx, &req.connector_account_id)?
        .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
    let next_acc_rev = existing_acc.revision.next();
    tx.execute(
        "UPDATE connector_accounts
            SET state = 'identity_mismatch',
                revision = ?1,
                updated_at_ms = ?2
          WHERE connector_account_id = ?3",
        params![
            rev_to_i64(next_acc_rev)?,
            now.as_i64(),
            req.connector_account_id,
        ],
    )?;

    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let next_conn_rev = conn_row.revision.next();
    let remediation = json!({
        "reason_code": "ACCOUNT_IDENTITY_MISMATCH",
        "expected": req.expected_principal_summary,
        "observed": req.observed_principal_summary,
    });
    let remediation_json = serde_json::to_string(&remediation)?;
    tx.execute(
        "UPDATE connector_account_connections
            SET state = 'failed',
                failure_reason_code = 'account_identity_mismatch',
                remediation_json = ?1,
                command_receipt_id = ?2,
                revision = ?3,
                updated_at_ms = ?4
          WHERE connection_id = ?5",
        params![
            remediation_json,
            receipt_id.to_string(),
            rev_to_i64(next_conn_rev)?,
            now.as_i64(),
            req.connection_id,
        ],
    )?;
    conn_row.state = ConnectorConnectionState::Failed;
    conn_row.failure_reason_code = Some("account_identity_mismatch".to_owned());
    conn_row.remediation = Some(remediation);
    conn_row.command_receipt_id = Some(receipt_id);
    conn_row.revision = next_conn_rev;
    conn_row.updated_at_ms = now;

    let first_seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_account",
        &req.connector_account_id,
        next_acc_rev,
        "ConnectorAccountIdentityMismatch",
        None,
        &json!({
            "connector_account_id": req.connector_account_id,
            "connection_id": req.connection_id,
            "state": "identity_mismatch",
            "expected": req.expected_principal_summary,
            "observed": req.observed_principal_summary,
        }),
    )?;
    let _watch_seq = pause_active_watches_for_account_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        &req.connector_account_id,
    )?;
    let conn_seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_connection",
        &req.connection_id,
        next_conn_rev,
        "ConnectorAccountConnectionFailed",
        None,
        &json!({
            "connection_id": req.connection_id,
            "state": "failed",
            "failure_reason_code": "account_identity_mismatch",
        }),
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "RecordConnectionIdentityMismatch",
        digest,
        &req.connection_id,
        next_conn_rev,
        Some(conn_seq.max(first_seq)),
        Some(format!("connector-connection:{}", req.connection_id)),
    )?;
    Ok(ConnectorConnectionResult {
        receipt_id,
        connection: conn_row,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique AssignResource (gardes d'accès, déduplication, upsert, événement et reçu)"
)]
fn tx_assign_resource(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &AssignResourceRequest,
    digest: Sha256Digest,
) -> Result<ConnectorAssignmentResult, StoreError> {
    let _ = ensure_active_account_conn(tx, &req.connector_account_id)?;
    let resource = read_resource_any_conn(tx, &req.resource_id)?
        .ok_or_else(|| StoreError::NotFound("ressource connecteur".to_owned()))?;
    if resource.connector_account_id != req.connector_account_id {
        return Err(StoreError::NotFound("ressource connecteur".to_owned()));
    }
    ensure_resource_accessible(&resource)?;
    validate_assignment_policy_and_snapshot_tx(
        tx,
        &req.connector_account_id,
        Some(&req.resource_id),
        req.access_mode,
        req.revision_policy,
        req.pinned_snapshot_id.as_deref(),
    )?;

    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let (assignment, event_rev) =
        if let Some(existing) = read_assignment_conn(tx, &req.assignment_id)? {
            ensure_revision(
                existing.revision,
                req.expected_revision,
                req.command.command_id,
            )?;
            ensure_assignment_mutable(&existing)?;
            if existing.target_kind != ConnectorTargetKind::Resource
                || existing.connector_account_id != req.connector_account_id
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: "changement de compte ou de nature d'affectation interdit".to_owned(),
                });
            }
            let next_rev = existing.revision.next();
            tx.execute(
                "UPDATE connector_assignments
                SET resource_id = ?1,
                    owner_type = ?2,
                    owner_id = ?3,
                    access_mode = ?4,
                    revision_policy = ?5,
                    pinned_snapshot_id = ?6,
                    state = 'active',
                    revision = ?7,
                    updated_at_ms = ?8
              WHERE assignment_id = ?9",
                params![
                    req.resource_id,
                    req.owner_type.as_str(),
                    req.owner_id,
                    req.access_mode.as_str(),
                    req.revision_policy.as_str(),
                    req.pinned_snapshot_id,
                    rev_to_i64(next_rev)?,
                    now.as_i64(),
                    req.assignment_id,
                ],
            )?;
            let updated = read_assignment_conn(tx, &req.assignment_id)?.ok_or_else(|| {
                StoreError::StorageCorrupt("affectation introuvable après update".to_owned())
            })?;
            (updated, next_rev)
        } else {
            ensure_revision(
                Revision::INITIAL,
                req.expected_revision,
                req.command.command_id,
            )?;
            if let Some(duplicate) = find_active_resource_assignment_conn(
                tx,
                &req.connector_account_id,
                &req.resource_id,
                req.owner_type,
                &req.owner_id,
            )? {
                record_receipt_tx(
                    tx,
                    config,
                    now,
                    &req.command,
                    receipt_id,
                    "AssignResource",
                    digest,
                    &duplicate.assignment_id,
                    duplicate.revision,
                    None,
                    Some(format!("connector-assignment:{}", duplicate.assignment_id)),
                )?;
                return Ok(ConnectorAssignmentResult {
                    receipt_id,
                    assignment: duplicate,
                });
            }
            let next_rev = Revision::new(1);
            tx.execute(
                "INSERT INTO connector_assignments(
                assignment_id, connector_account_id, target_kind, resource_id,
                scope_descriptor_json, owner_type, owner_id, access_mode, revision_policy,
                pinned_snapshot_id, state, revision, created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, 'resource', ?3, NULL, ?4, ?5, ?6, ?7, ?8, 'active', ?9, ?10, ?10)",
                params![
                    req.assignment_id,
                    req.connector_account_id,
                    req.resource_id,
                    req.owner_type.as_str(),
                    req.owner_id,
                    req.access_mode.as_str(),
                    req.revision_policy.as_str(),
                    req.pinned_snapshot_id,
                    rev_to_i64(next_rev)?,
                    now.as_i64(),
                ],
            )?;
            let inserted = read_assignment_conn(tx, &req.assignment_id)?.ok_or_else(|| {
                StoreError::StorageCorrupt("affectation introuvable après insert".to_owned())
            })?;
            (inserted, next_rev)
        };

    let payload = json!({
        "assignment_id": assignment.assignment_id,
        "target_kind": "resource",
        "resource_id": assignment.resource_id,
        "owner_type": assignment.owner_type.as_str(),
        "owner_id": assignment.owner_id,
        "state": assignment.state.as_str(),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_assignment",
        &assignment.assignment_id,
        event_rev,
        "DocumentAssignmentChanged",
        None,
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "AssignResource",
        digest,
        &assignment.assignment_id,
        event_rev,
        Some(seq),
        Some(format!("connector-assignment:{}", assignment.assignment_id)),
    )?;
    Ok(ConnectorAssignmentResult {
        receipt_id,
        assignment,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique AssignDocumentScope (validations, upsert, événement et reçu)"
)]
fn tx_assign_document_scope(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &AssignDocumentScopeRequest,
    digest: Sha256Digest,
) -> Result<ConnectorAssignmentResult, StoreError> {
    let _ = ensure_active_account_conn(tx, &req.connector_account_id)?;
    validate_assignment_policy_and_snapshot_tx(
        tx,
        &req.connector_account_id,
        None,
        req.access_mode,
        req.revision_policy,
        req.pinned_snapshot_id.as_deref(),
    )?;
    let scope_json = serde_json::to_string(&req.scope_descriptor)?;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());

    let (assignment, event_rev) = if let Some(existing) =
        read_assignment_conn(tx, &req.assignment_id)?
    {
        ensure_revision(
            existing.revision,
            req.expected_revision,
            req.command.command_id,
        )?;
        ensure_assignment_mutable(&existing)?;
        if existing.target_kind != ConnectorTargetKind::DocumentScope
            || existing.connector_account_id != req.connector_account_id
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "changement de compte ou de nature d'affectation interdit".to_owned(),
            });
        }
        let next_rev = existing.revision.next();
        tx.execute(
            "UPDATE connector_assignments
                SET scope_descriptor_json = ?1,
                    owner_type = ?2,
                    owner_id = ?3,
                    access_mode = ?4,
                    revision_policy = ?5,
                    pinned_snapshot_id = ?6,
                    state = 'active',
                    revision = ?7,
                    updated_at_ms = ?8
              WHERE assignment_id = ?9",
            params![
                scope_json,
                req.owner_type.as_str(),
                req.owner_id,
                req.access_mode.as_str(),
                req.revision_policy.as_str(),
                req.pinned_snapshot_id,
                rev_to_i64(next_rev)?,
                now.as_i64(),
                req.assignment_id,
            ],
        )?;
        let updated = read_assignment_conn(tx, &req.assignment_id)?.ok_or_else(|| {
            StoreError::StorageCorrupt("affectation introuvable après update".to_owned())
        })?;
        (updated, next_rev)
    } else {
        ensure_revision(
            Revision::INITIAL,
            req.expected_revision,
            req.command.command_id,
        )?;
        let next_rev = Revision::new(1);
        tx.execute(
                "INSERT INTO connector_assignments(
                assignment_id, connector_account_id, target_kind, resource_id,
                scope_descriptor_json, owner_type, owner_id, access_mode, revision_policy,
                pinned_snapshot_id, state, revision, created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, 'document_scope', NULL, ?3, ?4, ?5, ?6, ?7, ?8, 'active', ?9, ?10, ?10)",
                params![
                    req.assignment_id,
                    req.connector_account_id,
                    scope_json,
                    req.owner_type.as_str(),
                    req.owner_id,
                    req.access_mode.as_str(),
                    req.revision_policy.as_str(),
                    req.pinned_snapshot_id,
                    rev_to_i64(next_rev)?,
                    now.as_i64(),
                ],
            )?;
        let inserted = read_assignment_conn(tx, &req.assignment_id)?.ok_or_else(|| {
            StoreError::StorageCorrupt("affectation introuvable après insert".to_owned())
        })?;
        (inserted, next_rev)
    };

    let payload = json!({
        "assignment_id": assignment.assignment_id,
        "target_kind": "document_scope",
        "owner_type": assignment.owner_type.as_str(),
        "owner_id": assignment.owner_id,
        "state": assignment.state.as_str(),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_assignment",
        &assignment.assignment_id,
        event_rev,
        "DocumentAssignmentChanged",
        None,
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "AssignDocumentScope",
        digest,
        &assignment.assignment_id,
        event_rev,
        Some(seq),
        Some(format!("connector-assignment:{}", assignment.assignment_id)),
    )?;
    Ok(ConnectorAssignmentResult {
        receipt_id,
        assignment,
    })
}

fn tx_remove_assignment(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RemoveAssignmentRequest,
    digest: Sha256Digest,
) -> Result<ConnectorAssignmentResult, StoreError> {
    let mut current = read_assignment_conn(tx, &req.assignment_id)?
        .ok_or_else(|| StoreError::NotFound("affectation connecteur".to_owned()))?;
    ensure_revision(
        current.revision,
        req.expected_revision,
        req.command.command_id,
    )?;
    if current.state == ConnectorAssignmentState::Removed {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("affectation '{}' déjà retirée", req.assignment_id),
        });
    }
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let next_rev = current.revision.next();
    tx.execute(
        "UPDATE connector_assignments
            SET state = 'removed',
                revision = ?1,
                updated_at_ms = ?2
          WHERE assignment_id = ?3",
        params![rev_to_i64(next_rev)?, now.as_i64(), req.assignment_id],
    )?;
    current.state = ConnectorAssignmentState::Removed;
    current.revision = next_rev;
    current.updated_at_ms = now;

    let payload = json!({
        "assignment_id": req.assignment_id,
        "state": "removed",
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_assignment",
        &req.assignment_id,
        next_rev,
        "DocumentAssignmentChanged",
        None,
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "RemoveAssignment",
        digest,
        &req.assignment_id,
        next_rev,
        Some(seq),
        Some(format!("connector-assignment:{}", req.assignment_id)),
    )?;
    Ok(ConnectorAssignmentResult {
        receipt_id,
        assignment: current,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique ConfigureWatch (garde compte actif, upsert borné, événement et reçu)"
)]
fn tx_configure_watch(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &ConfigureWatchRequest,
    digest: Sha256Digest,
) -> Result<ConnectorWatchResult, StoreError> {
    let _ = ensure_active_account_conn(tx, &req.connector_account_id)?;
    let scope_json = serde_json::to_string(&req.scope)?;
    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());

    let next_rev = if let Some(current) = read_watch_conn(tx, &req.watch_id)? {
        ensure_revision(
            current.revision,
            req.expected_revision,
            req.command.command_id,
        )?;
        if current.connector_account_id != req.connector_account_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "un watch ne peut pas être réaffecté à un autre compte".to_owned(),
            });
        }
        let rev = current.revision.next();
        tx.execute(
            "UPDATE connector_watches
                SET scope_json = ?1,
                    provider_cursor = ?2,
                    poll_interval_s = ?3,
                    state = ?4,
                    last_poll_at_ms = ?5,
                    last_error_code = ?6,
                    revision = ?7,
                    updated_at_ms = ?8
              WHERE watch_id = ?9",
            params![
                scope_json,
                req.provider_cursor,
                i64::from(req.poll_interval_s),
                req.state.as_str(),
                req.last_poll_at_ms.map(|ts| ts.as_i64()),
                req.last_error_code,
                rev_to_i64(rev)?,
                now.as_i64(),
                req.watch_id,
            ],
        )?;
        rev
    } else {
        ensure_revision(
            Revision::INITIAL,
            req.expected_revision,
            req.command.command_id,
        )?;
        let rev = Revision::new(1);
        tx.execute(
            "INSERT INTO connector_watches(
                watch_id, connector_account_id, scope_json, provider_cursor, poll_interval_s,
                state, last_poll_at_ms, last_error_code, revision, updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                req.watch_id,
                req.connector_account_id,
                scope_json,
                req.provider_cursor,
                i64::from(req.poll_interval_s),
                req.state.as_str(),
                req.last_poll_at_ms.map(|ts| ts.as_i64()),
                req.last_error_code,
                rev_to_i64(rev)?,
                now.as_i64(),
            ],
        )?;
        rev
    };

    let watch = ConnectorWatchRecord {
        watch_id: req.watch_id.clone(),
        connector_account_id: req.connector_account_id.clone(),
        scope: req.scope.clone(),
        provider_cursor: req.provider_cursor.clone(),
        poll_interval_s: req.poll_interval_s,
        state: req.state,
        last_poll_at_ms: req.last_poll_at_ms,
        last_error_code: req.last_error_code.clone(),
        revision: next_rev,
        updated_at_ms: now,
    };
    let payload = json!({
        "watch_id": req.watch_id,
        "connector_account_id": req.connector_account_id,
        "poll_interval_s": req.poll_interval_s,
        "state": req.state.as_str(),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_watch",
        &req.watch_id,
        next_rev,
        "ConnectorWatchConfigured",
        None,
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "ConfigureWatch",
        digest,
        &req.watch_id,
        next_rev,
        Some(seq),
        Some(format!("connector-watch:{}", req.watch_id)),
    )?;
    Ok(ConnectorWatchResult { receipt_id, watch })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RefreshResource (garde compte actif, immutabilité identité ressource, snapshot, bascule access_revoked, événement et reçu)"
)]
fn tx_refresh_resource(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    req: &RefreshResourceRequest,
    digest: Sha256Digest,
    snapshot_observed_at_ms: Option<TimestampMs>,
    remote_source_observed: bool,
) -> Result<RefreshResourceResult, StoreError> {
    let account = ensure_active_account_conn(tx, &req.connector_account_id)?;
    if account.provider_kind != req.provider_kind {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "provider_kind de la ressource incompatible avec le compte connecteur"
                .to_owned(),
        });
    }
    ensure_live_object_with_size_tx(tx, req.content_hash, req.byte_count)?;
    if let Some(evidence_id) = req.evidence_ref {
        let ev_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM evidence WHERE evidence_id = ?1)",
            [evidence_id.to_string()],
            |row| row.get(0),
        )?;
        if !ev_exists {
            return Err(StoreError::EvidenceUnavailable(format!(
                "preuve '{evidence_id}' introuvable"
            )));
        }
    }

    let parent_refs_json = serde_json::to_string(&req.parent_refs)?;
    let capabilities_json = serde_json::to_string(&req.capabilities)?;

    if let Some(existing) = read_resource_any_conn(tx, &req.resource_id)? {
        if existing.connector_account_id != req.connector_account_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "une ressource ne peut pas changer de compte connecteur".to_owned(),
            });
        }
        if existing.provider_object_id != req.provider_object_id
            || existing.container_id != req.container_id
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message:
                    "provider_object_id et container_id sont immuables pour un resource_id existant"
                        .to_owned(),
            });
        }
        tx.execute(
            "UPDATE connector_resources
                SET resource_kind = ?1,
                    title = ?2,
                    mime_type = ?3,
                    parent_refs_json = ?4,
                    display_url = ?5,
                    revision_hint = ?6,
                    capabilities_json = ?7,
                    access_state = ?8,
                    permissions_observed_at_ms = ?9,
                    updated_at_ms = ?10
              WHERE resource_id = ?11",
            params![
                req.resource_kind,
                req.title,
                req.mime_type,
                parent_refs_json,
                req.display_url,
                req.revision_hint,
                capabilities_json,
                req.access_state.as_str(),
                req.permissions_observed_at_ms.as_i64(),
                now.as_i64(),
                req.resource_id,
            ],
        )?;
    } else {
        tx.execute(
            "INSERT INTO connector_resources(
                resource_id, connector_account_id, provider_kind, resource_kind,
                provider_object_id, container_id, title, mime_type, parent_refs_json,
                display_url, revision_hint, capabilities_json, access_state,
                permissions_observed_at_ms, updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                req.resource_id,
                req.connector_account_id,
                req.provider_kind.as_str(),
                req.resource_kind,
                req.provider_object_id,
                req.container_id,
                req.title,
                req.mime_type,
                parent_refs_json,
                req.display_url,
                req.revision_hint,
                capabilities_json,
                req.access_state.as_str(),
                req.permissions_observed_at_ms.as_i64(),
                now.as_i64(),
            ],
        )?;
    }

    if req.access_state == ConnectorResourceAccessState::Revoked {
        tx.execute(
            "UPDATE connector_assignments
                SET state = 'access_revoked',
                    revision = revision + 1,
                    updated_at_ms = ?1
              WHERE resource_id = ?2 AND state = 'active'",
            params![now.as_i64(), req.resource_id],
        )?;
    }

    let snapshot_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM connector_resource_snapshots WHERE snapshot_id = ?1)",
        [&req.snapshot_id],
        |row| row.get(0),
    )?;
    if snapshot_exists {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("snapshot '{}' existe déjà (immuable)", req.snapshot_id),
        });
    }

    let effective_snap_observed_at = snapshot_observed_at_ms.unwrap_or(now);
    tx.execute(
        "INSERT INTO connector_resource_snapshots(
            snapshot_id, resource_id, connector_account_id, auth_generation, revision_ref,
            content_hash, extraction_version, capture_consistency, byte_count, evidence_ref,
            observed_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            req.snapshot_id,
            req.resource_id,
            req.connector_account_id,
            u64_to_i64(account.auth_generation, "auth_generation")?,
            req.revision_ref,
            req.content_hash.as_prefixed_str(),
            req.extraction_version,
            req.capture_consistency.as_str(),
            u64_to_i64(req.byte_count, "byte_count")?,
            req.evidence_ref.map(|id| id.to_string()),
            effective_snap_observed_at.as_i64(),
        ],
    )?;

    let receipt_id = ReceiptId::from_uuid(config.id_generator.new_uuid());
    let resource = ConnectorResourceRecord {
        resource_id: req.resource_id.clone(),
        connector_account_id: req.connector_account_id.clone(),
        provider_kind: req.provider_kind,
        resource_kind: req.resource_kind.clone(),
        provider_object_id: req.provider_object_id.clone(),
        container_id: req.container_id.clone(),
        title: req.title.clone(),
        mime_type: req.mime_type.clone(),
        parent_refs: req.parent_refs.clone(),
        display_url: req.display_url.clone(),
        revision_hint: req.revision_hint.clone(),
        capabilities: req.capabilities.clone(),
        access_state: req.access_state,
        permissions_observed_at_ms: req.permissions_observed_at_ms,
        updated_at_ms: now,
    };
    let snapshot = ConnectorResourceSnapshotRecord {
        snapshot_id: req.snapshot_id.clone(),
        resource_id: req.resource_id.clone(),
        connector_account_id: req.connector_account_id.clone(),
        auth_generation: account.auth_generation,
        revision_ref: req.revision_ref.clone(),
        content_hash: req.content_hash,
        extraction_version: req.extraction_version.clone(),
        capture_consistency: req.capture_consistency,
        byte_count: req.byte_count,
        evidence_ref: req.evidence_ref,
        observed_at_ms: effective_snap_observed_at,
    };

    let event_rev = next_event_aggregate_revision_tx(tx, "connector_resource", &req.resource_id)?;
    let event_type = if req.access_state == ConnectorResourceAccessState::Revoked {
        "DocumentAccessRevoked"
    } else {
        "DocumentSnapshotCreated"
    };
    let payload = json!({
        "resource_id": req.resource_id,
        "snapshot_id": req.snapshot_id,
        "connector_account_id": req.connector_account_id,
        "capture_consistency": req.capture_consistency.as_str(),
        "access_state": req.access_state.as_str(),
        "observation_source": if remote_source_observed { "remote_source" } else { "local_revalidation" },
        "snapshot_observed_at_ms": effective_snap_observed_at.as_i64(),
        "processed_at_ms": now.as_i64(),
    });
    let seq = append_event_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "connector_resource",
        &req.resource_id,
        event_rev,
        event_type,
        None,
        &payload,
    )?;
    record_receipt_tx(
        tx,
        config,
        now,
        &req.command,
        receipt_id,
        "RefreshResource",
        digest,
        &req.resource_id,
        event_rev,
        Some(seq),
        Some(format!("connector-snapshot:{}", req.snapshot_id)),
    )?;
    Ok(RefreshResourceResult {
        receipt_id,
        resource,
        snapshot,
    })
}

// ============================================================================
// Lectures SQLite
// ============================================================================

fn read_browse_resources_conn(
    conn: &Connection,
    query: &BrowseResourcesQuery,
    limit: usize,
    offset: usize,
) -> Result<(Vec<ConnectorResourceRecord>, Option<String>, TimestampMs), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT r.resource_id, r.connector_account_id, r.provider_kind, r.resource_kind,
                r.provider_object_id, r.container_id, r.title, r.mime_type, r.parent_refs_json,
                r.display_url, r.revision_hint, r.capabilities_json, r.access_state,
                r.permissions_observed_at_ms, r.updated_at_ms
           FROM connector_resources r
           JOIN connector_accounts a ON a.connector_account_id = r.connector_account_id
          WHERE r.connector_account_id = ?1
            AND a.state = 'active'
            AND r.access_state = 'accessible'
            AND (?2 IS NULL OR r.container_id = ?2)
          ORDER BY r.title ASC, r.resource_id ASC",
    )?;
    let rows = stmt
        .query_map(
            params![query.connector_account_id, query.container_id],
            map_resource_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let mut filtered = Vec::new();
    let mut latest_obs = 0_i64;
    for row in rows {
        let rec = row?;
        if let Some(parent) = &query.parent_ref
            && !rec.parent_refs.iter().any(|p| p == parent)
        {
            continue;
        }
        latest_obs = latest_obs.max(rec.updated_at_ms.as_i64());
        filtered.push(rec);
    }
    let (page, next_cursor) = paginate_vec(filtered, limit, offset);
    Ok((page, next_cursor, TimestampMs::new(latest_obs)))
}

fn read_search_resources_conn(
    conn: &Connection,
    query: &SearchResourcesQuery,
    limit: usize,
    offset: usize,
) -> Result<(Vec<ConnectorResourceRecord>, Option<String>, TimestampMs), StoreError> {
    let needle = query.query.trim().to_lowercase();
    let provider_str = query.provider_kind.map(|p| p.as_str().to_owned());
    let mut stmt = conn.prepare(
        "SELECT r.resource_id, r.connector_account_id, r.provider_kind, r.resource_kind,
                r.provider_object_id, r.container_id, r.title, r.mime_type, r.parent_refs_json,
                r.display_url, r.revision_hint, r.capabilities_json, r.access_state,
                r.permissions_observed_at_ms, r.updated_at_ms
           FROM connector_resources r
           JOIN connector_accounts a ON a.connector_account_id = r.connector_account_id
          WHERE a.state = 'active'
            AND r.access_state = 'accessible'
            AND (?1 IS NULL OR r.connector_account_id = ?1)
            AND (?2 IS NULL OR r.provider_kind = ?2)
            AND (?3 IS NULL OR r.resource_kind = ?3)
          ORDER BY r.title ASC, r.resource_id ASC",
    )?;
    let rows = stmt
        .query_map(
            params![
                query.connector_account_id,
                provider_str,
                query.resource_kind
            ],
            map_resource_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let mut filtered = Vec::new();
    let mut latest_obs = 0_i64;
    for row in rows {
        let rec = row?;
        if !needle.is_empty() {
            let title_match = rec.title.to_lowercase().contains(&needle);
            let obj_match = rec.provider_object_id.to_lowercase().contains(&needle);
            let mime_match = rec
                .mime_type
                .as_deref()
                .is_some_and(|m| m.to_lowercase().contains(&needle));
            if !title_match && !obj_match && !mime_match {
                continue;
            }
        }
        latest_obs = latest_obs.max(rec.updated_at_ms.as_i64());
        filtered.push(rec);
    }
    let (page, next_cursor) = paginate_vec(filtered, limit, offset);
    Ok((page, next_cursor, TimestampMs::new(latest_obs)))
}

fn read_preview_resource_conn(
    conn: &Connection,
    query: &PreviewResourceQuery,
) -> Result<
    (
        ConnectorResourceRecord,
        ConnectorResourceSnapshotRecord,
        String,
        u64,
        String,
        Vec<String>,
    ),
    StoreError,
> {
    let resource = read_accessible_resource_conn(conn, &query.resource_id)?;
    let snapshot = if let Some(snap_id) = &query.snapshot_id {
        let found = read_snapshot_conn(conn, snap_id)?
            .ok_or_else(|| StoreError::NotFound("snapshot de ressource".to_owned()))?;
        if found.resource_id != resource.resource_id {
            return Err(StoreError::NotFound("snapshot de ressource".to_owned()));
        }
        found
    } else {
        read_latest_snapshot_conn(conn, &resource.resource_id)?.ok_or_else(|| {
            StoreError::EvidenceUnavailable(format!(
                "aucun snapshot matérialisé pour la ressource '{}'",
                resource.resource_id
            ))
        })?
    };

    let (media_type, byte_len_i64, obj_state): (String, i64, String) = conn
        .query_row(
            "SELECT media_type, byte_length, state FROM object_records WHERE object_hash = ?1",
            [snapshot.content_hash.as_prefixed_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::EvidenceUnavailable("objet de contenu du snapshot introuvable".to_owned())
        })?;
    let byte_length = i64_to_u64(byte_len_i64, "object_records.byte_length")?;

    let mut warnings = Vec::new();
    if snapshot.capture_consistency != CaptureConsistency::ImmutableVersionCoherent {
        warnings.push(format!(
            "capture_consistency={}",
            snapshot.capture_consistency.as_str()
        ));
    }
    if obj_state != "live" {
        warnings.push(format!("object_state={obj_state}"));
    }

    Ok((
        resource,
        snapshot,
        media_type,
        byte_length,
        obj_state,
        warnings,
    ))
}

fn read_assignments_conn(
    conn: &Connection,
    query: &ListAssignmentsQuery,
    limit: usize,
    offset: usize,
) -> Result<(Vec<ConnectorAssignmentRecord>, Option<String>), StoreError> {
    let owner_type_str = query.owner_type.map(|v| v.as_str().to_owned());
    let state_str = query.state.map(|v| v.as_str().to_owned());
    let target_kind_str = query.target_kind.map(|v| v.as_str().to_owned());
    let mut stmt = conn.prepare(
        "SELECT assignment_id, connector_account_id, target_kind, resource_id,
                scope_descriptor_json, owner_type, owner_id, access_mode, revision_policy,
                pinned_snapshot_id, state, revision, created_at_ms, updated_at_ms
           FROM connector_assignments
          WHERE (?1 IS NULL OR connector_account_id = ?1)
            AND (?2 IS NULL OR owner_type = ?2)
            AND (?3 IS NULL OR owner_id = ?3)
            AND (?4 IS NULL OR state = ?4)
            AND (?5 IS NULL OR target_kind = ?5)
          ORDER BY created_at_ms ASC, assignment_id ASC",
    )?;
    let rows = stmt
        .query_map(
            params![
                query.connector_account_id,
                owner_type_str,
                query.owner_id,
                state_str,
                target_kind_str,
            ],
            map_assignment_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let items: Vec<ConnectorAssignmentRecord> = rows.into_iter().collect::<Result<_, _>>()?;
    Ok(paginate_vec(items, limit, offset))
}

fn read_connector_accounts_conn(
    conn: &Connection,
    query: &ListConnectorAccountsQuery,
    limit: usize,
    offset: usize,
) -> Result<(Vec<ConnectorAccountRecord>, Option<String>), StoreError> {
    let provider_str = query.provider_kind.map(|v| v.as_str().to_owned());
    let state_str = query.state.map(|v| v.as_str().to_owned());
    let mut stmt = conn.prepare(
        "SELECT connector_account_id, provider_kind, client_profile, profile_ref,
                principal_issuer, principal_subject_type, principal_subject_id,
                tenant_or_workspace_id, binding_digest, auth_generation, secret_ref_id,
                consented_scopes_json, state, revision, created_at_ms, updated_at_ms
           FROM connector_accounts
          WHERE (?1 IS NULL OR provider_kind = ?1)
            AND (?2 IS NULL OR state = ?2)
          ORDER BY created_at_ms ASC, connector_account_id ASC",
    )?;
    let rows = stmt
        .query_map(params![provider_str, state_str], map_account_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let items: Vec<ConnectorAccountRecord> = rows.into_iter().collect::<Result<_, _>>()?;
    Ok(paginate_vec(items, limit, offset))
}

fn read_connector_account_conn(
    conn: &Connection,
    account_id: &str,
) -> Result<Option<ConnectorAccountRecord>, StoreError> {
    conn.query_row(
        "SELECT connector_account_id, provider_kind, client_profile, profile_ref,
                principal_issuer, principal_subject_type, principal_subject_id,
                tenant_or_workspace_id, binding_digest, auth_generation, secret_ref_id,
                consented_scopes_json, state, revision, created_at_ms, updated_at_ms
           FROM connector_accounts
          WHERE connector_account_id = ?1",
        [account_id],
        map_account_row,
    )
    .optional()?
    .transpose()
}

fn read_connection_conn(
    conn: &Connection,
    connection_id: &str,
) -> Result<Option<ConnectorConnectionRecord>, StoreError> {
    conn.query_row(
        "SELECT connection_id, connector_account_id, provider_kind, client_profile, profile_ref,
                requested_scopes_json, state, consent_url, remediation_json, failure_reason_code,
                command_receipt_id, expires_at_ms, created_by_actor, revision, created_at_ms,
                updated_at_ms
           FROM connector_account_connections
          WHERE connection_id = ?1",
        [connection_id],
        map_connection_row,
    )
    .optional()?
    .transpose()
}

fn read_resource_any_conn(
    conn: &Connection,
    resource_id: &str,
) -> Result<Option<ConnectorResourceRecord>, StoreError> {
    conn.query_row(
        "SELECT resource_id, connector_account_id, provider_kind, resource_kind,
                provider_object_id, container_id, title, mime_type, parent_refs_json,
                display_url, revision_hint, capabilities_json, access_state,
                permissions_observed_at_ms, updated_at_ms
           FROM connector_resources
          WHERE resource_id = ?1",
        [resource_id],
        map_resource_row,
    )
    .optional()?
    .transpose()
}

fn read_accessible_resource_conn(
    conn: &Connection,
    resource_id: &str,
) -> Result<ConnectorResourceRecord, StoreError> {
    let Some(res) = read_resource_any_conn(conn, resource_id)? else {
        return Err(StoreError::NotFound("ressource connecteur".to_owned()));
    };
    if res.access_state == ConnectorResourceAccessState::MissingOrHidden {
        return Err(StoreError::NotFound("ressource connecteur".to_owned()));
    }
    let _ = ensure_active_account_conn(conn, &res.connector_account_id)?;
    ensure_resource_accessible(&res)?;
    Ok(res)
}

fn read_snapshot_conn(
    conn: &Connection,
    snapshot_id: &str,
) -> Result<Option<ConnectorResourceSnapshotRecord>, StoreError> {
    conn.query_row(
        "SELECT snapshot_id, resource_id, connector_account_id, auth_generation, revision_ref,
                content_hash, extraction_version, capture_consistency, byte_count, evidence_ref,
                observed_at_ms
           FROM connector_resource_snapshots
          WHERE snapshot_id = ?1",
        [snapshot_id],
        map_snapshot_row,
    )
    .optional()?
    .transpose()
}

fn read_latest_snapshot_conn(
    conn: &Connection,
    resource_id: &str,
) -> Result<Option<ConnectorResourceSnapshotRecord>, StoreError> {
    conn.query_row(
        "SELECT snapshot_id, resource_id, connector_account_id, auth_generation, revision_ref,
                content_hash, extraction_version, capture_consistency, byte_count, evidence_ref,
                observed_at_ms
           FROM connector_resource_snapshots
          WHERE resource_id = ?1
          ORDER BY observed_at_ms DESC, snapshot_id DESC
          LIMIT 1",
        [resource_id],
        map_snapshot_row,
    )
    .optional()?
    .transpose()
}

fn read_assignment_conn(
    conn: &Connection,
    assignment_id: &str,
) -> Result<Option<ConnectorAssignmentRecord>, StoreError> {
    conn.query_row(
        "SELECT assignment_id, connector_account_id, target_kind, resource_id,
                scope_descriptor_json, owner_type, owner_id, access_mode, revision_policy,
                pinned_snapshot_id, state, revision, created_at_ms, updated_at_ms
           FROM connector_assignments
          WHERE assignment_id = ?1",
        [assignment_id],
        map_assignment_row,
    )
    .optional()?
    .transpose()
}

fn find_active_resource_assignment_conn(
    conn: &Connection,
    connector_account_id: &str,
    resource_id: &str,
    owner_type: ConnectorOwnerType,
    owner_id: &str,
) -> Result<Option<ConnectorAssignmentRecord>, StoreError> {
    conn.query_row(
        "SELECT assignment_id, connector_account_id, target_kind, resource_id,
                scope_descriptor_json, owner_type, owner_id, access_mode, revision_policy,
                pinned_snapshot_id, state, revision, created_at_ms, updated_at_ms
           FROM connector_assignments
          WHERE connector_account_id = ?1
            AND target_kind = 'resource'
            AND resource_id = ?2
            AND owner_type = ?3
            AND owner_id = ?4
            AND state = 'active'
          LIMIT 1",
        params![
            connector_account_id,
            resource_id,
            owner_type.as_str(),
            owner_id,
        ],
        map_assignment_row,
    )
    .optional()?
    .transpose()
}

fn read_watch_conn(
    conn: &Connection,
    watch_id: &str,
) -> Result<Option<ConnectorWatchRecord>, StoreError> {
    conn.query_row(
        "SELECT watch_id, connector_account_id, scope_json, provider_cursor, poll_interval_s,
                state, last_poll_at_ms, last_error_code, revision, updated_at_ms
           FROM connector_watches
          WHERE watch_id = ?1",
        [watch_id],
        map_watch_row,
    )
    .optional()?
    .transpose()
}

// ============================================================================
// Mapping SQL -> DTO
// ============================================================================

fn map_account_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ConnectorAccountRecord, StoreError>> {
    let connector_account_id: String = row.get(0)?;
    let provider_str: String = row.get(1)?;
    let client_str: String = row.get(2)?;
    let profile_ref: Option<String> = row.get(3)?;
    let principal_issuer: String = row.get(4)?;
    let subject_type_str: String = row.get(5)?;
    let principal_subject_id: String = row.get(6)?;
    let tenant_or_workspace_id: Option<String> = row.get(7)?;
    let binding_digest: String = row.get(8)?;
    let auth_gen_i64: i64 = row.get(9)?;
    let secret_ref_id: Option<String> = row.get(10)?;
    let scopes_json: String = row.get(11)?;
    let state_str: String = row.get(12)?;
    let rev_i64: i64 = row.get(13)?;
    let created_ms: i64 = row.get(14)?;
    let updated_ms: i64 = row.get(15)?;

    Ok((|| {
        Ok(ConnectorAccountRecord {
            connector_account_id,
            provider_kind: ConnectorProviderKind::parse(&provider_str)?,
            client_profile: ConnectorClientProfile::parse(&client_str)?,
            profile_ref,
            principal_binding: ProviderPrincipalBinding {
                principal_issuer,
                principal_subject_type: PrincipalSubjectType::parse(&subject_type_str)?,
                principal_subject_id,
                tenant_or_workspace_id,
            },
            binding_digest,
            auth_generation: i64_to_u64(auth_gen_i64, "auth_generation")?,
            secret_ref_id,
            consented_scopes: serde_json::from_str(&scopes_json)?,
            state: ConnectorAccountState::parse(&state_str)?,
            revision: i64_to_rev(rev_i64)?,
            created_at_ms: TimestampMs::new(created_ms),
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

fn map_connection_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ConnectorConnectionRecord, StoreError>> {
    let connection_id: String = row.get(0)?;
    let connector_account_id: Option<String> = row.get(1)?;
    let provider_str: String = row.get(2)?;
    let client_str: String = row.get(3)?;
    let profile_ref: Option<String> = row.get(4)?;
    let scopes_json: String = row.get(5)?;
    let state_str: String = row.get(6)?;
    let consent_url: Option<String> = row.get(7)?;
    let remediation_raw: Option<String> = row.get(8)?;
    let failure_reason_code: Option<String> = row.get(9)?;
    let receipt_raw: Option<String> = row.get(10)?;
    let expires_ms: i64 = row.get(11)?;
    let created_by_actor: String = row.get(12)?;
    let rev_i64: i64 = row.get(13)?;
    let created_ms: i64 = row.get(14)?;
    let updated_ms: i64 = row.get(15)?;

    Ok((|| {
        let remediation = remediation_raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        let command_receipt_id = receipt_raw
            .as_deref()
            .map(str::parse::<ReceiptId>)
            .transpose()?;
        Ok(ConnectorConnectionRecord {
            connection_id,
            connector_account_id,
            provider_kind: ConnectorProviderKind::parse(&provider_str)?,
            client_profile: ConnectorClientProfile::parse(&client_str)?,
            profile_ref,
            requested_scopes: serde_json::from_str(&scopes_json)?,
            state: ConnectorConnectionState::parse(&state_str)?,
            consent_url,
            remediation,
            failure_reason_code,
            command_receipt_id,
            expires_at_ms: TimestampMs::new(expires_ms),
            created_by_actor,
            revision: i64_to_rev(rev_i64)?,
            created_at_ms: TimestampMs::new(created_ms),
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

fn map_resource_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ConnectorResourceRecord, StoreError>> {
    let resource_id: String = row.get(0)?;
    let connector_account_id: String = row.get(1)?;
    let provider_str: String = row.get(2)?;
    let resource_kind: String = row.get(3)?;
    let provider_object_id: String = row.get(4)?;
    let container_id: Option<String> = row.get(5)?;
    let title: String = row.get(6)?;
    let mime_type: Option<String> = row.get(7)?;
    let parent_refs_json: String = row.get(8)?;
    let display_url: Option<String> = row.get(9)?;
    let revision_hint: Option<String> = row.get(10)?;
    let capabilities_json: String = row.get(11)?;
    let access_str: String = row.get(12)?;
    let perm_obs_ms: i64 = row.get(13)?;
    let updated_ms: i64 = row.get(14)?;

    Ok((|| {
        Ok(ConnectorResourceRecord {
            resource_id,
            connector_account_id,
            provider_kind: ConnectorProviderKind::parse(&provider_str)?,
            resource_kind,
            provider_object_id,
            container_id,
            title,
            mime_type,
            parent_refs: serde_json::from_str(&parent_refs_json)?,
            display_url,
            revision_hint,
            capabilities: serde_json::from_str(&capabilities_json)?,
            access_state: ConnectorResourceAccessState::parse(&access_str)?,
            permissions_observed_at_ms: TimestampMs::new(perm_obs_ms),
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

fn map_snapshot_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ConnectorResourceSnapshotRecord, StoreError>> {
    let snapshot_id: String = row.get(0)?;
    let resource_id: String = row.get(1)?;
    let connector_account_id: String = row.get(2)?;
    let auth_gen_i64: i64 = row.get(3)?;
    let revision_ref: String = row.get(4)?;
    let content_hash_raw: String = row.get(5)?;
    let extraction_version: String = row.get(6)?;
    let consistency_str: String = row.get(7)?;
    let byte_count_i64: i64 = row.get(8)?;
    let evidence_raw: Option<String> = row.get(9)?;
    let observed_ms: i64 = row.get(10)?;

    Ok((|| {
        let evidence_ref = evidence_raw
            .as_deref()
            .map(str::parse::<EvidenceId>)
            .transpose()?;
        Ok(ConnectorResourceSnapshotRecord {
            snapshot_id,
            resource_id,
            connector_account_id,
            auth_generation: i64_to_u64(auth_gen_i64, "auth_generation")?,
            revision_ref,
            content_hash: content_hash_raw.parse()?,
            extraction_version,
            capture_consistency: CaptureConsistency::parse(&consistency_str)?,
            byte_count: i64_to_u64(byte_count_i64, "byte_count")?,
            evidence_ref,
            observed_at_ms: TimestampMs::new(observed_ms),
        })
    })())
}

fn map_assignment_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ConnectorAssignmentRecord, StoreError>> {
    let assignment_id: String = row.get(0)?;
    let connector_account_id: String = row.get(1)?;
    let target_kind_str: String = row.get(2)?;
    let resource_id: Option<String> = row.get(3)?;
    let scope_raw: Option<String> = row.get(4)?;
    let owner_type_str: String = row.get(5)?;
    let owner_id: String = row.get(6)?;
    let access_mode_str: String = row.get(7)?;
    let rev_policy_str: String = row.get(8)?;
    let pinned_snapshot_id: Option<String> = row.get(9)?;
    let state_str: String = row.get(10)?;
    let rev_i64: i64 = row.get(11)?;
    let created_ms: i64 = row.get(12)?;
    let updated_ms: i64 = row.get(13)?;

    Ok((|| {
        let scope_descriptor = scope_raw.as_deref().map(serde_json::from_str).transpose()?;
        Ok(ConnectorAssignmentRecord {
            assignment_id,
            connector_account_id,
            target_kind: ConnectorTargetKind::parse(&target_kind_str)?,
            resource_id,
            scope_descriptor,
            owner_type: ConnectorOwnerType::parse(&owner_type_str)?,
            owner_id,
            access_mode: ConnectorAccessMode::parse(&access_mode_str)?,
            revision_policy: ConnectorRevisionPolicy::parse(&rev_policy_str)?,
            pinned_snapshot_id,
            state: ConnectorAssignmentState::parse(&state_str)?,
            revision: i64_to_rev(rev_i64)?,
            created_at_ms: TimestampMs::new(created_ms),
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

fn map_watch_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ConnectorWatchRecord, StoreError>> {
    let watch_id: String = row.get(0)?;
    let connector_account_id: String = row.get(1)?;
    let scope_json: String = row.get(2)?;
    let provider_cursor: Option<String> = row.get(3)?;
    let poll_i64: i64 = row.get(4)?;
    let state_str: String = row.get(5)?;
    let last_poll_ms: Option<i64> = row.get(6)?;
    let last_error_code: Option<String> = row.get(7)?;
    let rev_i64: i64 = row.get(8)?;
    let updated_ms: i64 = row.get(9)?;

    Ok((|| {
        let poll_interval_s = u32::try_from(poll_i64)
            .map_err(|_| StoreError::StorageCorrupt("poll_interval_s hors plage".to_owned()))?;
        Ok(ConnectorWatchRecord {
            watch_id,
            connector_account_id,
            scope: serde_json::from_str(&scope_json)?,
            provider_cursor,
            poll_interval_s,
            state: ConnectorWatchState::parse(&state_str)?,
            last_poll_at_ms: last_poll_ms.map(TimestampMs::new),
            last_error_code,
            revision: i64_to_rev(rev_i64)?,
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

// ============================================================================
// Gardes, idempotence, événements et pagination
// ============================================================================

fn validate_connect_account_request(req: &ConnectAccountRequest) -> Result<(), StoreError> {
    validate_non_empty(&req.connection_id, "connection_id")?;
    if let Some(account_id) = &req.connector_account_id {
        validate_non_empty(account_id, "connector_account_id")?;
    }
    if req.client_profile == ConnectorClientProfile::BringYourOwn {
        let profile = req.profile_ref.as_deref().unwrap_or("");
        if profile.trim().is_empty() {
            return Err(invalid_arg(
                "client_profile=bring_your_own exige un profile_ref non vide",
            ));
        }
    }
    if let Some(remediation) = &req.remediation {
        ensure_json_object(remediation, "remediation")?;
    }
    Ok(())
}

fn validate_refresh_resource_request(req: &RefreshResourceRequest) -> Result<(), StoreError> {
    validate_non_empty(&req.resource_id, "resource_id")?;
    validate_non_empty(&req.connector_account_id, "connector_account_id")?;
    validate_non_empty(&req.resource_kind, "resource_kind")?;
    validate_non_empty(&req.provider_object_id, "provider_object_id")?;
    validate_non_empty(&req.title, "title")?;
    validate_non_empty(&req.snapshot_id, "snapshot_id")?;
    validate_non_empty(&req.revision_ref, "revision_ref")?;
    validate_non_empty(&req.extraction_version, "extraction_version")?;
    Ok(())
}

fn ensure_active_account_conn(
    conn: &Connection,
    account_id: &str,
) -> Result<ConnectorAccountRecord, StoreError> {
    let account = read_connector_account_conn(conn, account_id)?
        .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
    match account.state {
        ConnectorAccountState::Active => Ok(account),
        ConnectorAccountState::AccessRevoked => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessRevoked,
            message: format!("accès révoqué sur le compte '{account_id}'"),
        }),
        ConnectorAccountState::AccessUnverified => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessUnverified,
            message: format!("accès non vérifié sur le compte '{account_id}'"),
        }),
        ConnectorAccountState::IdentityMismatch => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccountIdentityMismatch,
            message: format!("identité divergente sur le compte '{account_id}'"),
        }),
        ConnectorAccountState::AuthRequired | ConnectorAccountState::Disconnected => {
            Err(StoreError::CapabilityDenied {
                reason: ReasonCode::ConnectorAuthRequired,
                message: format!(
                    "compte '{account_id}' non actif ({})",
                    account.state.as_str()
                ),
            })
        }
    }
}

fn ensure_resource_accessible(resource: &ConnectorResourceRecord) -> Result<(), StoreError> {
    match resource.access_state {
        ConnectorResourceAccessState::Accessible => Ok(()),
        ConnectorResourceAccessState::Revoked => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessRevoked,
            message: format!("accès révoqué pour la ressource '{}'", resource.resource_id),
        }),
        ConnectorResourceAccessState::Unverified => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessUnverified,
            message: format!(
                "accès non vérifié pour la ressource '{}'",
                resource.resource_id
            ),
        }),
        ConnectorResourceAccessState::MissingOrHidden => {
            Err(StoreError::NotFound("ressource connecteur".to_owned()))
        }
    }
}

fn ensure_assignment_mutable(existing: &ConnectorAssignmentRecord) -> Result<(), StoreError> {
    match existing.state {
        ConnectorAssignmentState::Active => Ok(()),
        ConnectorAssignmentState::Removed => Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "impossible de réactiver l'affectation retirée '{}'",
                existing.assignment_id
            ),
        }),
        ConnectorAssignmentState::AccessRevoked => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessRevoked,
            message: format!(
                "impossible de réactiver l'affectation révoquée '{}'",
                existing.assignment_id
            ),
        }),
    }
}

fn validate_assignment_policy_and_snapshot_tx(
    tx: &Transaction<'_>,
    account_id: &str,
    expected_resource_id: Option<&str>,
    access_mode: ConnectorAccessMode,
    revision_policy: ConnectorRevisionPolicy,
    pinned_snapshot_id: Option<&str>,
) -> Result<(), StoreError> {
    match revision_policy {
        ConnectorRevisionPolicy::LatestAtActivation => {
            if pinned_snapshot_id.is_some() {
                return Err(invalid_arg(
                    "revision_policy=latest_at_activation interdit pinned_snapshot_id",
                ));
            }
            if access_mode == ConnectorAccessMode::ReadSnapshotPinned {
                return Err(invalid_arg(
                    "access_mode=read_snapshot_pinned exige revision_policy=pinned_revision",
                ));
            }
        }
        ConnectorRevisionPolicy::PinnedRevision => {
            if pinned_snapshot_id.is_none() {
                return Err(invalid_arg(
                    "revision_policy=pinned_revision exige un pinned_snapshot_id",
                ));
            }
        }
    }
    if let Some(snap_id) = pinned_snapshot_id {
        let snap = read_snapshot_conn(tx, snap_id)?
            .ok_or_else(|| StoreError::NotFound("snapshot épinglé".to_owned()))?;
        if snap.connector_account_id != account_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "le snapshot épinglé appartient à un autre compte connecteur".to_owned(),
            });
        }
        if let Some(res_id) = expected_resource_id
            && snap.resource_id != res_id
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "le snapshot épinglé appartient à une autre ressource".to_owned(),
            });
        }
    }
    Ok(())
}

fn ensure_active_secret_reference_tx(
    tx: &Transaction<'_>,
    secret_ref_id: &str,
) -> Result<(), StoreError> {
    let status: Option<String> = tx
        .query_row(
            "SELECT status FROM secret_references WHERE secret_ref_id = ?1",
            [secret_ref_id],
            |row| row.get(0),
        )
        .optional()?;
    match status.as_deref() {
        Some("active") => Ok(()),
        Some(other) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::SecretAccessDenied,
            message: format!("référence de secret '{secret_ref_id}' non active (statut '{other}')"),
        }),
        None => Err(StoreError::NotFound("référence de secret".to_owned())),
    }
}

fn ensure_live_object_with_size_tx(
    tx: &Transaction<'_>,
    hash: Sha256Digest,
    expected_byte_count: u64,
) -> Result<(), StoreError> {
    let row: Option<(String, i64)> = tx
        .query_row(
            "SELECT state, byte_length FROM object_records WHERE object_hash = ?1",
            [hash.as_prefixed_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((state, byte_len_i64)) = row else {
        return Err(StoreError::EvidenceUnavailable(format!(
            "objet '{hash}' absent de object_records"
        )));
    };
    if state != "live" {
        return Err(StoreError::EvidenceUnavailable(format!(
            "objet '{hash}' non live dans object_records (état '{state}')"
        )));
    }
    let stored_len = i64_to_u64(byte_len_i64, "object_records.byte_length")?;
    if stored_len != expected_byte_count {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "byte_count ({expected_byte_count}) diverge de object_records.byte_length ({stored_len})"
            ),
        });
    }
    Ok(())
}

fn check_replay_tx(
    tx: &Transaction<'_>,
    cmd: &ConnectorCommandContext,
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
    reason = "Écriture interne d'événement système F013 (surveillance documentaire ASTRA-142)"
)]
fn append_watch_system_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &crate::DaemonStateRow,
    now: TimestampMs,
    aggregate_type: &str,
    aggregate_id: &str,
    aggregate_revision: Revision,
    event_type: &str,
    payload: &Value,
) -> Result<i64, StoreError> {
    let event_id = config.id_generator.new_uuid();
    let payload_json = serde_json::to_string(payload)?;
    let payload_hash = canonical_sha256(payload)?.as_prefixed_str();
    let agg_rev = rev_to_i64(aggregate_revision)?;
    let ev_str = event_id.to_string();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            causation_kind, causation_id, correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5, 0,
            ?6, 1, NULL, 'system:connector_watch', 'system:connector_watch', ?7,
            ?7, ?8, 'full', ?9, 'project',
            'external', ?1, ?1
         )",
        params![
            ev_str,
            daemon.stream_id.to_string(),
            aggregate_type,
            aggregate_uuid(aggregate_id).to_string(),
            agg_rev,
            event_type,
            now.as_i64(),
            payload_json,
            payload_hash,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn invalidate_derived_indexes_for_connector_account_tx(
    tx: &Transaction<'_>,
    connector_account_id: &str,
    touched_resource_ids: &[String],
    now: TimestampMs,
) -> Result<usize, StoreError> {
    let mut projects = std::collections::BTreeSet::<String>::new();
    let mut stmt = tx.prepare(
        "SELECT owner_id, target_kind, resource_id
           FROM connector_assignments
          WHERE connector_account_id = ?1
            AND owner_type = 'project'
            AND state IN ('active', 'access_revoked')",
    )?;
    let rows = stmt
        .query_map([connector_account_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    for (owner_id, target_kind, res_id) in rows {
        let relevant = target_kind == "document_scope"
            || res_id
                .as_deref()
                .is_some_and(|rid| touched_resource_ids.iter().any(|t| t == rid));
        if relevant {
            projects.insert(owner_id);
        }
    }
    let mut invalidated = 0usize;
    for pid in projects {
        let changed = tx.execute(
            "UPDATE index_generations
                SET state = 'obsolete', revision = revision + 1, updated_at_ms = ?1
              WHERE project_id = ?2 AND state = 'active'",
            params![now.as_i64(), pid],
        )?;
        invalidated += changed;
        let _ = tx.execute(
            "UPDATE workspaces
                SET state = 'stale', revision = revision + 1, updated_at_ms = ?1
              WHERE project_id = ?2 AND kind = 'document_scope' AND state = 'active'",
            params![now.as_i64(), pid],
        )?;
    }
    Ok(invalidated)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture canonique d'un événement lié à sa commande et son reçu dans events"
)]
fn append_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &ConnectorCommandContext,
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
    let agg_rev = rev_to_i64(aggregate_revision)?;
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
            agg_rev,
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
    reason = "Écriture atomique du reçu CommandReceipt canonique compatible inspect_command_receipt"
)]
fn record_receipt_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    cmd: &ConnectorCommandContext,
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
    let effective = limit.unwrap_or(DEFAULT_CONNECTOR_PAGE_SIZE);
    if !(1..=MAX_CONNECTOR_PAGE_SIZE).contains(&effective) {
        return Err(invalid_arg(format!(
            "limit '{effective}' hors borne [1..={MAX_CONNECTOR_PAGE_SIZE}]"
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

#[cfg(test)]
mod tests {
    #![expect(
        clippy::too_many_lines,
        reason = "Tests unitaires transactionnels store F013 (FUN-006, SEC-004)"
    )]

    use super::*;
    use unleash_testkit::local_test_dir;

    fn open_unit_store(label: &str) -> (tempfile::TempDir, UnleashStore, AuthorityGeneration) {
        let dir = local_test_dir(label).unwrap();
        let store = UnleashStore::open(StoreConfig::new(dir.path().join("store"))).unwrap();
        let auth = store.daemon_state().unwrap().authority_generation;
        (dir, store, auth)
    }

    fn cmd(auth: AuthorityGeneration, seq: u128) -> ConnectorCommandContext {
        ConnectorCommandContext {
            actor_id: ActorId::new("uid:1000").unwrap(),
            command_id: CommandId::from_u128(90_000 + seq),
            request_id: RequestId::from_u128(91_000 + seq),
            authority_generation: auth,
        }
    }

    #[test]
    fn oauth_complete_terminate_mismatch_and_attributed_test_invariants() {
        let (_dir, store, auth) = open_unit_store("conn-store-sec004");
        let future = TimestampMs::new(i64::MAX / 2);

        // 1. CompleteOAuthConnection atomic binding + secret_references creation
        store
            .connect_account(ConnectAccountRequest {
                command: cmd(auth, 1),
                connection_id: "conn-oauth-1".to_owned(),
                connector_account_id: None,
                provider_kind: ConnectorProviderKind::GoogleDrive,
                client_profile: ConnectorClientProfile::OvptOfficial,
                profile_ref: None,
                requested_scopes: vec!["drive.readonly".to_owned()],
                initial_state: ConnectorConnectionInitialState::UserActionRequired,
                consent_url: Some("https://accounts.google.com/o/oauth2/v2/auth?x=1".to_owned()),
                remediation: None,
                expires_at_ms: future,
                expected_revision: Revision::INITIAL,
            })
            .unwrap();

        let google_binding = ProviderPrincipalBinding {
            principal_issuer: "https://accounts.google.com".to_owned(),
            principal_subject_type: PrincipalSubjectType::User,
            principal_subject_id: "sub-alice-1".to_owned(),
            tenant_or_workspace_id: None,
        };
        let completed = store
            .complete_oauth_connection(CompleteOAuthConnectionRequest {
                command: cmd(auth, 2),
                connection_id: "conn-oauth-1".to_owned(),
                connector_account_id: "acc-g-1".to_owned(),
                expected_connection_revision: Revision::new(1),
                expected_account_revision: None,
                principal_binding: google_binding.clone(),
                consented_scopes: vec!["drive.readonly".to_owned()],
                secret_ref_id: "sec-g-1".to_owned(),
                opaque_secret_ref: "keychain://ovpt/connectors/acc-g-1/g1".to_owned(),
                backend_kind: "local_keyring".to_owned(),
            })
            .unwrap();
        assert_eq!(completed.account.state, ConnectorAccountState::Active);
        assert_eq!(completed.account.auth_generation, 1);

        // Configure an active watch on acc-g-1
        let watch = store
            .configure_watch(ConfigureWatchRequest {
                command: cmd(auth, 3),
                watch_id: "watch-g-1".to_owned(),
                connector_account_id: "acc-g-1".to_owned(),
                scope: json!({"root": "/"}),
                provider_cursor: None,
                poll_interval_s: 60,
                state: ConnectorWatchState::Active,
                last_poll_at_ms: None,
                last_error_code: None,
                expected_revision: Revision::INITIAL,
            })
            .unwrap();
        assert_eq!(watch.watch.state, ConnectorWatchState::Active);

        // 2. TestConnectorAccount without verification on Active must fail closed
        let err_missing_proof = store
            .test_connector_account_attributed(TestConnectorAccountAttributedRequest {
                command: cmd(auth, 4),
                connector_account_id: "acc-g-1".to_owned(),
                expected_revision: Revision::new(1),
                outcome: ConnectorAccountTestOutcome::Active,
                verification: None,
                auth_mode: None,
                detail: None,
            })
            .unwrap_err();
        assert_eq!(
            err_missing_proof.reason_code(),
            Some(ReasonCode::ContractRejected)
        );

        // 3. Degrade to AccessUnverified (rev -> 2), then block legacy Active without scopes
        let degraded = store
            .test_connector_account_attributed(TestConnectorAccountAttributedRequest {
                command: cmd(auth, 5),
                connector_account_id: "acc-g-1".to_owned(),
                expected_revision: Revision::new(1),
                outcome: ConnectorAccountTestOutcome::AccessUnverified,
                verification: None,
                auth_mode: None,
                detail: Some("provider 503".to_owned()),
            })
            .unwrap();
        assert_eq!(
            degraded.account.state,
            ConnectorAccountState::AccessUnverified
        );
        assert!(matches!(
            store.test_connector_account_attributed(TestConnectorAccountAttributedRequest {
                command: cmd(auth, 6),
                connector_account_id: "acc-g-1".to_owned(),
                expected_revision: Revision::new(2),
                outcome: ConnectorAccountTestOutcome::Active,
                verification: None,
                auth_mode: None,
                detail: None,
            }),
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                ..
            })
        ));

        // 4. IdentityMismatch pauses active watch, keeps ConnectorAccountTested as last_event_seq,
        // and cannot be masked to AccessUnverified.
        let mismatched = store
            .test_connector_account_attributed(TestConnectorAccountAttributedRequest {
                command: cmd(auth, 7),
                connector_account_id: "acc-g-1".to_owned(),
                expected_revision: Revision::new(2),
                outcome: ConnectorAccountTestOutcome::IdentityMismatch,
                verification: None,
                auth_mode: Some("oauth_pkce".to_owned()),
                detail: Some("sub mismatch".to_owned()),
            })
            .unwrap();
        assert_eq!(
            mismatched.account.state,
            ConnectorAccountState::IdentityMismatch
        );

        let (watch_state, last_ev_type): (String, String) = store
            .read_snapshot(|conn, _| {
                let ws: String = conn.query_row(
                    "SELECT state FROM connector_watches WHERE watch_id = 'watch-g-1'",
                    [],
                    |r| r.get(0),
                )?;
                let ev_ty: String = conn.query_row(
                    "SELECT e.event_type FROM command_receipts r
                       JOIN events e ON e.sequence = r.last_event_seq
                      WHERE r.receipt_id = ?1",
                    [mismatched.receipt_id.to_string()],
                    |r| r.get(0),
                )?;
                Ok((ws, ev_ty))
            })
            .unwrap();
        assert_eq!(watch_state, "paused");
        assert_eq!(last_ev_type, "ConnectorAccountTested");

        let mask_err = store
            .test_connector_account_attributed(TestConnectorAccountAttributedRequest {
                command: cmd(auth, 8),
                connector_account_id: "acc-g-1".to_owned(),
                expected_revision: Revision::new(3),
                outcome: ConnectorAccountTestOutcome::AccessUnverified,
                verification: None,
                auth_mode: None,
                detail: None,
            })
            .unwrap_err();
        assert_eq!(mask_err.reason_code(), Some(ReasonCode::ContractRejected));

        // 5. Reconnect connection -> record_connection_identity_mismatch & terminate_account_connection
        store
            .connect_account(ConnectAccountRequest {
                command: cmd(auth, 9),
                connection_id: "conn-oauth-2".to_owned(),
                connector_account_id: Some("acc-g-1".to_owned()),
                provider_kind: ConnectorProviderKind::GoogleDrive,
                client_profile: ConnectorClientProfile::OvptOfficial,
                profile_ref: None,
                requested_scopes: vec!["drive.readonly".to_owned()],
                initial_state: ConnectorConnectionInitialState::UserActionRequired,
                consent_url: Some("https://accounts.google.com/o/oauth2/v2/auth?x=2".to_owned()),
                remediation: None,
                expires_at_ms: future,
                expected_revision: Revision::INITIAL,
            })
            .unwrap();
        let mismatch_res = store
            .record_connection_identity_mismatch(RecordConnectionIdentityMismatchRequest {
                command: cmd(auth, 10),
                connection_id: "conn-oauth-2".to_owned(),
                connector_account_id: "acc-g-1".to_owned(),
                expected_connection_revision: Revision::new(1),
                expected_principal_summary: "expected:alice".to_owned(),
                observed_principal_summary: "observed:bob".to_owned(),
            })
            .unwrap();
        assert_eq!(
            mismatch_res.connection.state,
            ConnectorConnectionState::Failed
        );
        assert_eq!(
            store
                .get_connector_account("acc-g-1")
                .unwrap()
                .principal_binding,
            google_binding
        );

        store
            .connect_account(ConnectAccountRequest {
                command: cmd(auth, 11),
                connection_id: "conn-oauth-3".to_owned(),
                connector_account_id: None,
                provider_kind: ConnectorProviderKind::GoogleDrive,
                client_profile: ConnectorClientProfile::OvptOfficial,
                profile_ref: None,
                requested_scopes: vec!["drive.readonly".to_owned()],
                initial_state: ConnectorConnectionInitialState::UserActionRequired,
                consent_url: Some("https://accounts.google.com/o/oauth2/v2/auth?x=3".to_owned()),
                remediation: None,
                expires_at_ms: future,
                expected_revision: Revision::INITIAL,
            })
            .unwrap();
        let expired = store
            .terminate_account_connection(TerminateAccountConnectionRequest {
                command: cmd(auth, 12),
                connection_id: "conn-oauth-3".to_owned(),
                expected_revision: Revision::new(1),
                outcome: ConnectionTerminationOutcome::Expired,
                failure_reason_code: Some("oauth_session_expired".to_owned()),
                remediation: None,
            })
            .unwrap();
        assert_eq!(expired.connection.state, ConnectorConnectionState::Expired);
    }
}

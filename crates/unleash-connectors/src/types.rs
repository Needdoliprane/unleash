// SPDX-License-Identifier: Apache-2.0
//! Contrats fermés, capacités, jetons protégés, provenance canonique et erreurs typées F013.

use core::fmt;
use std::collections::BTreeSet;

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use thiserror::Error;
use unleash_domain::{Sha256Digest, TimestampMs};
use unleash_protocol::{ErrorCode, ReasonCode, RetryClass, canonical_sha256};
use zeroize::Zeroize;

/// Fournisseur documentaire pris en charge en V1 (`REQ-DOC-001`, `INV-038`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorProvider {
    /// Google Drive API v3.
    GoogleDrive,
    /// Microsoft `OneDrive` via Microsoft Graph v1.0.
    OneDrive,
    /// Notion REST API v1.
    Notion,
}

impl ConnectorProvider {
    /// Identifiant canonique en `snake_case`.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::GoogleDrive => "google_drive",
            Self::OneDrive => "onedrive",
            Self::Notion => "notion",
        }
    }
}

impl fmt::Display for ConnectorProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Capacité atomique demandée à un connecteur documentaire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorCapability {
    /// Lecture de métadonnées, parcours et téléchargement de contenu.
    Read,
    /// Création ou mise à jour distante de document ou de blocs.
    Write,
}

impl ConnectorCapability {
    /// Représentation textuelle canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

impl fmt::Display for ConnectorCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Chaîne secrète encapsulée (`secrecy` + `zeroize`) dont `Debug` et `Display` masquent
/// systématiquement la valeur (`[REDACTED]`).
///
/// Ne implémente volontairement ni `Serialize` ni `Deserialize`.
#[derive(Clone)]
pub struct ConnectorSecret(SecretString);

impl ConnectorSecret {
    /// Encapsule une chaîne secrète en mémoire protégée.
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(SecretString::from(secret.into()))
    }

    /// Expose la valeur brute au seul composant de transport autorisé.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }

    /// Indique si le secret est vide, uniquement composé d'espaces blancs ou déjà zéroïsé.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let raw = self.0.expose_secret();
        raw.trim().is_empty() || raw.bytes().all(|b| b == 0)
    }

    /// Compare deux secrets en temps constant lorsque leurs longueurs coïncident.
    #[must_use]
    pub fn ct_eq(&self, other: &Self) -> bool {
        let left = self.expose_secret().as_bytes();
        let right = other.expose_secret().as_bytes();
        left.len() == right.len() && bool::from(left.ct_eq(right))
    }
}

impl Zeroize for ConnectorSecret {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for ConnectorSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConnectorSecret([REDACTED])")
    }
}

impl fmt::Display for ConnectorSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Profil d'enregistrement client `OAuth` natif (`Q-08`, `F013/interfaces.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientProfile {
    /// Client distribué officiellement par OVPT (hors builds communautaires).
    OvptOfficial,
    /// Client fourni par l'utilisateur ou son organisation.
    BringYourOwn {
        /// Référence opaque vers la configuration locale de l'application cliente.
        profile_ref: String,
    },
}

/// Type de principal associé à une liaison de compte fournisseur (`R6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalSubjectType {
    /// Compte utilisateur humain (`Google` `sub`, `Microsoft` `oid`).
    User,
    /// Intégration interne (`Notion` bot).
    Integration,
    /// Compte de service explicite.
    Service,
}

/// Liaison immuable entre un `connector_account_id` local et le principal fournisseur observé (`R6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPrincipalBinding {
    /// Fournisseur concerné.
    pub provider: ConnectorProvider,
    /// Émetteur OIDC ou autorité fournisseur (`iss` ou URL API canonique).
    pub issuer: String,
    /// Nature du principal lié.
    pub subject_type: PrincipalSubjectType,
    /// Identifiant stable fournisseur (`sub`, `oid`, `bot_id`).
    pub subject_id: String,
    /// Identifiant éventuel de tenant (`tid`) ou de workspace.
    pub tenant_or_workspace_id: Option<String>,
    /// Empreinte canonique `RFC 8785` + `SHA-256` de la liaison.
    pub binding_digest: Sha256Digest,
}

/// Observation distante attribuée et scopée d'un compte de connecteur (`SEC-004`, `R6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAccountObservation {
    /// Liaison d'identité effectivement observée auprès du fournisseur.
    pub binding: ProviderPrincipalBinding,
    /// Scopes effectifs retournés ou confirmés par le fournisseur.
    pub observed_scopes: Vec<String>,
    /// Résumé diagnostique non sensible de la vérification effectuée.
    pub proof_summary: String,
}

/// Observation distante attribuée retournée par la sonde d'un connecteur MCP (`SEC-004`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpAccountObservation {
    /// Émetteur ou origine canonique observée.
    pub issuer: String,
    /// Nature du principal observé (`user`, `integration` ou `service`).
    pub subject_type: PrincipalSubjectType,
    /// Identifiant stable du principal retourné par le serveur MCP.
    pub subject_id: String,
    /// Identifiant de tenant ou de workspace éventuel.
    pub tenant_or_workspace_id: Option<String>,
    /// Scopes effectivement retournés par la sonde MCP.
    pub observed_scopes: Vec<String>,
    /// Résumé diagnostique non sensible de la preuve distante.
    pub proof_summary: String,
}

#[derive(Serialize)]
struct CanonicalPrincipalPayload<'a> {
    provider: ConnectorProvider,
    issuer: &'a str,
    subject_type: PrincipalSubjectType,
    subject_id: &'a str,
    tenant_or_workspace_id: Option<&'a str>,
}

impl ProviderPrincipalBinding {
    /// Construit une liaison validée et calcule son digest canonique `RFC 8785` + `SHA-256`.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si `issuer` ou `subject_id` est vide
    /// ou si le calcul de digest canonique échoue.
    pub fn new(
        provider: ConnectorProvider,
        issuer: impl Into<String>,
        subject_type: PrincipalSubjectType,
        subject_id: impl Into<String>,
        tenant_or_workspace_id: Option<String>,
    ) -> Result<Self, ConnectorError> {
        let issuer = issuer.into();
        let subject_id = subject_id.into();
        if issuer.trim().is_empty() || subject_id.trim().is_empty() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "issuer et subject_id sont obligatoires pour ProviderPrincipalBinding"
                    .to_owned(),
            });
        }
        let tenant = tenant_or_workspace_id.filter(|value| !value.trim().is_empty());
        let digest = canonical_sha256(&CanonicalPrincipalPayload {
            provider,
            issuer: &issuer,
            subject_type,
            subject_id: &subject_id,
            tenant_or_workspace_id: tenant.as_deref(),
        })
        .map_err(|err| ConnectorError::ContractViolation {
            reason: format!("échec de canonisation ProviderPrincipalBinding : {err}"),
        })?;

        Ok(Self {
            provider,
            issuer,
            subject_type,
            subject_id,
            tenant_or_workspace_id: tenant,
            binding_digest: digest,
        })
    }

    /// Vérifie qu'une identité observée lors d'une réauthentification correspond exactement
    /// à la liaison attendue (`R6`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError::AccountIdentityMismatch`] en cas de divergence.
    pub fn verify_matches(&self, observed: &Self) -> Result<(), ConnectorError> {
        if self.provider != observed.provider
            || self.issuer != observed.issuer
            || self.subject_type != observed.subject_type
            || self.subject_id != observed.subject_id
            || self.tenant_or_workspace_id != observed.tenant_or_workspace_id
            || self.binding_digest != observed.binding_digest
        {
            return Err(ConnectorError::AccountIdentityMismatch {
                expected: format!("{}:{}:{}", self.provider, self.issuer, self.subject_id),
                observed: format!(
                    "{}:{}:{}",
                    observed.provider, observed.issuer, observed.subject_id
                ),
            });
        }
        Ok(())
    }
}

/// Cohérence de capture d'un snapshot documentaire (`discovery-receipt.schema.json`, `F013`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureConsistency {
    /// Révision immuable confirmée entre métadonnées et téléchargement (`ETag`/révision concordant).
    ImmutableVersionCoherent,
    /// Lecture multi-requêtes sans confirmation d'`ETag` concordant sur le téléchargement.
    BestEffortMultiRequest,
    /// Cohérence non garantie par l'API fournisseur (ex. lecture multi-blocs sans snapshot atomique).
    Unverified,
    /// Mutation détectée en cours de lecture paginée.
    Inconsistent,
}

/// Mandat local bornant les opérations autorisées sur un compte de connecteur.
#[derive(Clone)]
pub struct ConnectorGrant {
    account_id: String,
    provider: ConnectorProvider,
    allowed_scopes: BTreeSet<String>,
    allowed_roots: BTreeSet<String>,
    read_only: bool,
    expires_at_ms: Option<TimestampMs>,
    auth_generation: u64,
    binding_digest: Option<Sha256Digest>,
    revoked: bool,
    access_token: ConnectorSecret,
}

impl ConnectorGrant {
    /// Construit un mandat validé pour un compte de connecteur.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si `account_id` est vide, ou
    /// [`ConnectorError::Unauthorized`] si le jeton d'accès est vide.
    pub fn new(
        account_id: impl Into<String>,
        provider: ConnectorProvider,
        allowed_scopes: BTreeSet<String>,
        allowed_roots: BTreeSet<String>,
        read_only: bool,
        access_token: ConnectorSecret,
    ) -> Result<Self, ConnectorError> {
        let account_id = account_id.into();
        if account_id.trim().is_empty() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "account_id ne peut pas être vide".to_owned(),
            });
        }
        if access_token.is_empty() {
            return Err(ConnectorError::Unauthorized {
                reason: "jeton d'accès absent ou vide".to_owned(),
            });
        }
        Ok(Self {
            account_id,
            provider,
            allowed_scopes,
            allowed_roots,
            read_only,
            expires_at_ms: None,
            auth_generation: 1,
            binding_digest: None,
            revoked: false,
            access_token,
        })
    }

    /// Définit l'horodatage d'expiration UTC en millisecondes.
    #[must_use]
    pub const fn with_expires_at(mut self, expires_at_ms: TimestampMs) -> Self {
        self.expires_at_ms = Some(expires_at_ms);
        self
    }

    /// Définit le numéro de génération d'authentification (`R6`).
    #[must_use]
    pub const fn with_auth_generation(mut self, auth_generation: u64) -> Self {
        self.auth_generation = auth_generation;
        self
    }

    /// Attache l'empreinte de liaison du principal fournisseur (`specs/connectors.md:71`).
    #[must_use]
    pub const fn with_binding_digest(mut self, digest: Sha256Digest) -> Self {
        self.binding_digest = Some(digest);
        self
    }

    /// Marque explicitement ce mandat comme révoqué.
    #[must_use]
    pub const fn with_revoked(mut self, revoked: bool) -> Self {
        self.revoked = revoked;
        self
    }

    /// Identifiant du compte local de connecteur.
    #[must_use]
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    /// Fournisseur cible du mandat.
    #[must_use]
    pub const fn provider(&self) -> ConnectorProvider {
        self.provider
    }

    /// Scopes autorisés sur ce compte.
    #[must_use]
    pub const fn allowed_scopes(&self) -> &BTreeSet<String> {
        &self.allowed_scopes
    }

    /// Racines et collections explicitement autorisées (`REQ-DOC-004`).
    #[must_use]
    pub const fn allowed_roots(&self) -> &BTreeSet<String> {
        &self.allowed_roots
    }

    /// Indique si le mandat est restreint à la lecture seule.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Horodatage d'expiration éventuel en millisecondes UTC.
    #[must_use]
    pub const fn expires_at_ms(&self) -> Option<TimestampMs> {
        self.expires_at_ms
    }

    /// Génération d'authentification du mandat (`R6`).
    #[must_use]
    pub const fn auth_generation(&self) -> u64 {
        self.auth_generation
    }

    /// Empreinte de la liaison [`ProviderPrincipalBinding`] associée au mandat (`R6`).
    #[must_use]
    pub const fn binding_digest(&self) -> Option<Sha256Digest> {
        self.binding_digest
    }

    /// Indique si la révocation du mandat a déjà été observée (`REQ-DOC-009`).
    #[must_use]
    pub const fn is_revoked(&self) -> bool {
        self.revoked
    }

    /// Référence protégée vers le jeton d'accès en mémoire.
    #[must_use]
    pub const fn access_token(&self) -> &ConnectorSecret {
        &self.access_token
    }
}

impl fmt::Debug for ConnectorGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectorGrant")
            .field("account_id", &self.account_id)
            .field("provider", &self.provider)
            .field("allowed_scopes", &self.allowed_scopes)
            .field("allowed_roots", &self.allowed_roots)
            .field("read_only", &self.read_only)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("auth_generation", &self.auth_generation)
            .field("binding_digest", &self.binding_digest)
            .field("revoked", &self.revoked)
            .field("access_token", &self.access_token)
            .finish()
    }
}

/// Métadonnées normalisées d'une ressource documentaire distante.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentMetadata {
    /// Fournisseur source.
    pub provider: ConnectorProvider,
    /// Compte local associé.
    pub account_id: String,
    /// Identifiant opaque de la ressource chez le fournisseur.
    pub remote_id: String,
    /// Conteneur éventuel (`drive_id` `OneDrive`, `driveId` Shared Drive, `database_id` Notion).
    pub container_id: Option<String>,
    /// Identifiants parents observés.
    pub parent_ids: Vec<String>,
    /// Titre ou nom de la ressource.
    pub title: String,
    /// Type MIME observé ou inféré.
    pub mime_type: Option<String>,
    /// Révision, `eTag` ou `last_edited_time` observé chez le fournisseur.
    pub remote_revision_or_etag: Option<String>,
    /// Taille déclarée en octets lorsqu'elle est connue.
    pub byte_len: Option<u64>,
    /// Horodatage de dernière modification déclaré par le fournisseur.
    pub modified_at: Option<String>,
    /// URI d'affichage ou canonique rédigée sans secret.
    pub source_uri: Option<String>,
    /// Capacités observées côté fournisseur.
    pub capabilities: Vec<ConnectorCapability>,
    /// Indique si le format du contenu est pris en charge pour lecture/extraction (`REQ-DOC-010`).
    pub supported_content: bool,
    /// Raison explicite lorsque `supported_content` vaut `false`.
    pub unsupported_reason: Option<String>,
}

/// Provenance cryptographique et temporelle d'un document matérialisé (`INV-039`, `REQ-DOC-003`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentProvenance {
    /// Fournisseur source.
    pub provider: ConnectorProvider,
    /// Compte local associé.
    pub account_id: String,
    /// Identifiant opaque de la ressource distante.
    pub remote_id: String,
    /// Conteneur éventuel (`drive_id`, `database_id`, etc.).
    pub container_id: Option<String>,
    /// Révision, `eTag` ou `last_edited_time` observé.
    pub remote_revision_or_etag: Option<String>,
    /// Empreinte `SHA-256` calculée à la volée sur les octets réellement reçus.
    pub content_sha256: Sha256Digest,
    /// Longueur exacte en octets du contenu matérialisé.
    pub byte_len: u64,
    /// Horodatage d'observation local en millisecondes UTC.
    pub retrieved_at_ms: TimestampMs,
    /// URI canonique rédigée sans secret (`username`, `password`, jetons ou fragments retirés).
    pub source_uri: String,
    /// Génération d'authentification sous laquelle la lecture a été réalisée.
    pub auth_generation: u64,
    /// Empreinte canonique de la liaison de principal observée (`specs/connectors.md:71`).
    pub binding_digest: Option<Sha256Digest>,
    /// Niveau de cohérence de capture observé.
    pub capture_consistency: CaptureConsistency,
    /// Version du normaliseur/extracteur.
    pub extraction_version: String,
}

/// Charge utile matérialisée d'un document lu ou exporté.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentPayload {
    /// Métadonnées de la ressource.
    pub metadata: DocumentMetadata,
    /// Provenance canonique associée.
    pub provenance: DocumentProvenance,
    /// Octets du document ou de la représentation normalisée.
    pub content: Vec<u8>,
    /// Avertissements explicites de capture partielle (ex. blocs Notion non supportés, `REQ-DOC-010`).
    pub partial_capture_warnings: Vec<String>,
}

/// Page de résultats d'un parcours ou d'une recherche distante (`REQ-DOC-002`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentListPage {
    /// Éléments dans le périmètre autorisé uniquement.
    pub items: Vec<DocumentMetadata>,
    /// Curseur opaque retransmis tel quel pour la page suivante.
    pub next_cursor: Option<String>,
    /// Indique s'il reste potentiellement des pages suivantes.
    pub has_more: bool,
    /// Horodatage d'observation en millisecondes UTC.
    pub observed_at_ms: TimestampMs,
    /// Nombre d'éléments écartés car hors périmètre (sans exposer ni titre ni identifiant).
    pub filtered_out_of_scope_count: usize,
}

/// Page de résultats d'un relevé incrémental de changements (`REQ-DOC-005`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentChangesPage {
    /// Ressources modifiées ou créées dans le périmètre autorisé.
    pub changes: Vec<DocumentMetadata>,
    /// Identifiants distants supprimés ou déplacés hors corbeille (`tombstones`).
    pub tombstones: Vec<String>,
    /// Curseur opaque de reprise ou delta pour la prochaine synchronisation.
    pub next_cursor: Option<String>,
    /// Indique si d'autres pages delta restent immédiatement disponibles.
    pub has_more: bool,
    /// Horodatage local d'observation en millisecondes UTC.
    pub observed_at_ms: TimestampMs,
    /// Nombre d'événements hors périmètre écartés sans exposition.
    pub filtered_out_of_scope_count: usize,
}

/// Requête de parcours paginé d'une racine autorisée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDocumentsRequest {
    /// Identifiant de la racine autorisée à parcourir.
    pub root_id: String,
    /// Conteneur éventuel (`drive_id` `OneDrive`, etc.).
    pub container_id: Option<String>,
    /// Curseur opaque retourné par l'appel précédent.
    pub cursor: Option<String>,
    /// Nombre maximal d'éléments demandés par page.
    pub page_size: usize,
    /// Filtre de recherche textuel optionnel.
    pub query: Option<String>,
}

/// Requête de relevé incrémental des changements locaux sous une racine autorisée (`REQ-DOC-005`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListChangesRequest {
    /// Racine autorisée observée.
    pub root_id: String,
    /// Conteneur éventuel (`drive_id` `OneDrive`, etc.).
    pub container_id: Option<String>,
    /// Curseur opaque précédemment persisté, ou `None` pour amorcer la synchronisation.
    pub cursor: Option<String>,
    /// Taille de page maximale demandée.
    pub page_size: usize,
}

/// Requête ciblant les métadonnées d'un document précis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentTargetRequest {
    /// Racine autorisée couvrant la ressource (ou identifiant de la ressource elle-même si épinglée).
    pub root_id: String,
    /// Identifiant distant exact du document.
    pub document_id: String,
    /// Conteneur éventuel (`drive_id` `OneDrive`, etc.).
    pub container_id: Option<String>,
}

/// Requête bornée de lecture ou d'export d'un document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadDocumentRequest {
    /// Racine autorisée couvrant la ressource (ou identifiant de la ressource elle-même si épinglée).
    pub root_id: String,
    /// Identifiant distant exact du document.
    pub document_id: String,
    /// Conteneur éventuel (`drive_id` `OneDrive`, etc.).
    pub container_id: Option<String>,
    /// Révision attendue éventuelle (`REQ-DOC-003`).
    pub expected_revision: Option<String>,
    /// Plafond strict d'octets téléchargés avant rejet (`PayloadTooLarge`).
    pub max_bytes: usize,
}

/// Requête bornée d'écriture distante (`Create` ou `Update` sous précondition et clé d'idempotence).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteDocumentRequest {
    /// Racine autorisée couvrant la ressource ou le dossier parent.
    pub root_id: String,
    /// Conteneur éventuel (`drive_id` `OneDrive`, etc.).
    pub container_id: Option<String>,
    /// Identifiant cible pour une mise à jour, ou `None` pour une création sous `root_id`.
    pub target_id: Option<String>,
    /// Titre ou nom du fichier (utile à la création).
    pub title: Option<String>,
    /// Type MIME du corps envoyé.
    pub content_type: String,
    /// Charge utile à écrire.
    pub body: Vec<u8>,
    /// Précondition de concurrence optimiste (`If-Match` / `eTag` / `last_edited_time`).
    pub expected_revision: Option<String>,
    /// Clé d'idempotence obligatoire pour l'effet externe.
    pub idempotency_key: String,
    /// Plafond maximal autorisé en octets pour la requête.
    pub max_bytes: usize,
}

/// Résultat observé d'une écriture distante confirmée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteDocumentResult {
    /// Fournisseur cible.
    pub provider: ConnectorProvider,
    /// Compte local utilisé.
    pub account_id: String,
    /// Identifiant de la ressource créée ou modifiée.
    pub remote_id: String,
    /// Nouvelle révision ou `eTag` retourné par le fournisseur.
    pub remote_revision_or_etag: Option<String>,
    /// Empreinte `SHA-256` du contenu effectivement écrit.
    pub content_sha256: Sha256Digest,
    /// Taille exacte écrite en octets.
    pub byte_len: u64,
    /// Horodatage local d'observation en millisecondes UTC.
    pub written_at_ms: TimestampMs,
    /// URI canonique rédigée sans secret.
    pub source_uri: String,
    /// Clé d'idempotence transmise lors du dispatch.
    pub idempotency_key: String,
}

/// Erreur typée de la frontière `unleash-connectors`, sans exposition de secret (`F013/interfaces.md`).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ConnectorError {
    /// Authentification absente, expirée, refusée (`401`) ou retour `OAuth` invalide.
    #[error("authentification connecteur requise ou refusée : {reason}")]
    Unauthorized {
        /// Motif diagnostique rédigé sans secret.
        reason: String,
    },

    /// Opération refusée par le périmètre local (`allowed_roots`, scopes manquants, politique MCP).
    #[error("opération refusée par le scope du connecteur : {reason}")]
    ScopeDenied {
        /// Motif du refus de périmètre.
        reason: String,
    },

    /// Tentative d'écriture sur un mandat restreint en lecture seule.
    #[error("écriture interdite sur un mandat en lecture seule")]
    ReadOnlyGrant,

    /// Révocation explicite observée (`grant.revoked` ou `403` de droit qualifié).
    #[error("accès connecteur révoqué : {reason}")]
    AccessRevoked {
        /// Raison classifiée sans secret.
        reason: String,
    },

    /// `403` de raison inconnue : injections suspendues jusqu'à revalidation bornée.
    #[error("accès connecteur non vérifiable : {reason}")]
    AccessUnverified {
        /// Raison observée sans secret.
        reason: String,
    },

    /// Application cliente non autorisée sur la ressource cible (`appNotAuthorizedToFile`).
    #[error("application cliente non autorisée sur cette ressource : {reason}")]
    AppNotAuthorized {
        /// Motif retourné par le fournisseur.
        reason: String,
    },

    /// Ressource absente ou masquée (`404`).
    #[error("ressource introuvable ou masquée : {resource}")]
    NotFound {
        /// Identifiant de ressource concerné.
        resource: String,
    },

    /// Conflit de révision ou d'`eTag` (`409` / `412`).
    #[error("conflit de révision (attendue={expected:?}, observée={observed:?})")]
    RevisionConflict {
        /// Révision attendue par le demandeur.
        expected: Option<String>,
        /// Révision observée si disponible.
        observed: Option<String>,
    },

    /// Limite de débit ou quota atteint (`429`/`529` ou `403` de quota), sans boucle cachée.
    #[error("limite de débit atteinte auprès du fournisseur (retry_after_ms={retry_after_ms:?})")]
    RateLimited {
        /// Délai suggéré par `Retry-After` en millisecondes lorsque disponible.
        retry_after_ms: Option<u64>,
    },

    /// Taille maximale dépassée avant ou pendant le streaming borné.
    #[error("taille de charge utile dépassée (max={max_bytes}, observée={actual_bytes:?})")]
    PayloadTooLarge {
        /// Plafond configuré en octets.
        max_bytes: usize,
        /// Taille déclarée ou atteinte au moment de l'interruption.
        actual_bytes: Option<usize>,
    },

    /// Configuration locale invalide (URI non loopback, paramètres manquants, etc.).
    #[error("configuration connecteur invalide : {reason}")]
    InvalidConfiguration {
        /// Détail de l'erreur de configuration sans secret.
        reason: String,
    },

    /// Curseur paginé ou delta expiré côté fournisseur (`410` / `invalidPageToken`).
    #[error("curseur de pagination expiré : {reason}")]
    CursorExpired {
        /// Détail fourni par le connecteur.
        reason: String,
    },

    /// Format de document non pris en charge pour la représentation demandée.
    #[error("format documentaire non pris en charge : {reason}")]
    UnsupportedFormat {
        /// Description du format rejeté.
        reason: String,
    },

    /// Identité du principal différente de la liaison attendue lors d'une réauthentification (`R6`).
    #[error("identité de compte divergente (attendue={expected}, observée={observed})")]
    AccountIdentityMismatch {
        /// Principal attendu rédigé sans secret.
        expected: String,
        /// Principal observé rédigé sans secret.
        observed: String,
    },

    /// Coupure, expiration ou réponse non exploitable APRÈS envoi d'une requête d'écriture
    /// (`INV-035`, `INV-037`, `AMB-07`, `REQ-REC-004`).
    ///
    /// Ne doit JAMAIS être convertie en succès ni suivie d'un retry automatique sans réconciliation.
    #[error("issue d'écriture inconnue après envoi ({operation}) : {reason}")]
    OutcomeUnknown {
        /// Opération d'écriture engagée.
        operation: String,
        /// Cause technique sans secret.
        reason: String,
    },

    /// Transport indisponible sur une opération idempotente de lecture ou de découverte.
    #[error("transport fournisseur indisponible : {reason}")]
    TransportUnavailable {
        /// Cause technique sans secret.
        reason: String,
    },

    /// Réponse fournisseur non conforme au contrat (redirection `3xx` refusée, JSON invalide, etc.).
    #[error("violation de contrat HTTP/fournisseur : {reason}")]
    ContractViolation {
        /// Détail de l'écart observé sans secret.
        reason: String,
    },
}

impl ConnectorError {
    /// Projette l'erreur domaine vers le catalogue wire IPC (`F013/interfaces.md`).
    #[must_use]
    pub const fn reason_code(&self) -> ReasonCode {
        match self {
            Self::Unauthorized { .. } => ReasonCode::ConnectorAuthRequired,
            Self::ScopeDenied { .. } | Self::ReadOnlyGrant => ReasonCode::AccessDenied,
            Self::AccessRevoked { .. } => ReasonCode::ConnectorAccessRevoked,
            Self::AccessUnverified { .. } => ReasonCode::ConnectorAccessUnverified,
            Self::AppNotAuthorized { .. } => ReasonCode::ConnectorAppNotAuthorized,
            Self::NotFound { .. } => ReasonCode::ResourceMissingOrHidden,
            Self::RevisionConflict { .. } => ReasonCode::SourceChanged,
            Self::RateLimited { .. } => ReasonCode::ProviderRateLimited,
            Self::PayloadTooLarge { .. } => ReasonCode::SchemaLimitExceeded,
            Self::InvalidConfiguration { .. } => ReasonCode::InvalidRuleParameters,
            Self::CursorExpired { .. } => ReasonCode::CursorExpired,
            Self::UnsupportedFormat { .. } => ReasonCode::UnsupportedFormat,
            Self::AccountIdentityMismatch { .. } => ReasonCode::AccountIdentityMismatch,
            Self::OutcomeUnknown { .. } => ReasonCode::UnresolvedEffect,
            Self::TransportUnavailable { .. } => ReasonCode::ProviderUnavailable,
            Self::ContractViolation { .. } => ReasonCode::ContractRejected,
        }
    }

    /// Projette l'erreur domaine vers `(ErrorCode, ReasonCode, RetryClass)` (`F013/interfaces.md`).
    #[must_use]
    pub const fn to_wire_mapping(&self) -> (ErrorCode, ReasonCode, RetryClass) {
        let reason = self.reason_code();
        (reason.error_code(), reason, reason.default_retry_class())
    }
}

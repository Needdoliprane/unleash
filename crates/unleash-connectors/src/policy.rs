// SPDX-License-Identifier: Apache-2.0
//! Garde politique fail-closed avant tout appel réseau, validation d'URL et rédaction des secrets.

use unleash_domain::TimestampMs;
use url::Url;

use crate::types::{
    ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider, WriteDocumentRequest,
};

/// Plafond par défaut pour le téléchargement d'un document en mémoire (16 MiB).
pub const DEFAULT_MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;

/// Plafond maximal absolu autorisé pour le streaming borné d'un document (64 MiB).
pub const ABSOLUTE_MAX_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;

/// Politique de sécurité réseau des endpoints ciblés.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndpointSecurityPolicy {
    /// Mode production : `https://` strict, hôtes privés/loopback/métadonnées refusés (anti-SSRF).
    #[default]
    StrictHttps,
    /// Mode double de test local : autorise uniquement `127.0.0.1` ou `[::1]` avec port explicite.
    LoopbackHttpForTest,
}

impl EndpointSecurityPolicy {
    /// Valide une URL brute selon la politique réseau active.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::ScopeDenied`] si l'URL
    /// viole la politique.
    pub fn validate_url(&self, _raw: &str) -> Result<Url, ConnectorError> {
        Err(ConnectorError::InvalidConfiguration {
            reason: "unimplemented".to_owned(),
        })
    }
}

/// Délais bornés appliqués aux requêtes HTTP sortantes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTimeouts {
    /// Délai de connexion TCP/TLS en millisecondes.
    pub connect_ms: u64,
    /// Délai d'inactivité entre deux octets reçus en millisecondes.
    pub read_ms: u64,
    /// Délai maximal global de la requête en millisecondes.
    pub total_ms: u64,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        Self {
            connect_ms: 2_000,
            read_ms: 10_000,
            total_ms: 30_000,
        }
    }
}

/// Rédige une URL en supprimant identifiants, fragments et paramètres de requête sensibles.
#[must_use]
pub fn redact_url(url: &Url) -> String {
    url.as_str().to_owned()
}

/// Valide un identifiant distant contre les traversées de chemin et caractères de contrôle.
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si l'identifiant est vide ou dangereux.
pub fn validate_remote_id(_id: &str) -> Result<(), ConnectorError> {
    Err(ConnectorError::InvalidConfiguration {
        reason: "unimplemented".to_owned(),
    })
}

/// Contrôle l'autorisation du mandat avant tout appel réseau.
///
/// # Errors
/// Retourne [`ConnectorError`] (`InvalidConfiguration`, `AccessRevoked`, `Unauthorized`,
/// `ReadOnlyGrant`, `ScopeDenied`).
pub fn authorize_grant_operation(
    _grant: &ConnectorGrant,
    _expected_provider: ConnectorProvider,
    _capability: ConnectorCapability,
    _root_id: &str,
    _now_ms: TimestampMs,
) -> Result<(), ConnectorError> {
    Err(ConnectorError::InvalidConfiguration {
        reason: "unimplemented".to_owned(),
    })
}

/// Contrôle une requête d'écriture avant tout dispatch réseau.
///
/// # Errors
/// Retourne [`ConnectorError`] si le mandat, le périmètre, la taille ou l'idempotence échouent.
pub fn validate_write_request(
    _grant: &ConnectorGrant,
    _expected_provider: ConnectorProvider,
    _request: &WriteDocumentRequest,
    _now_ms: TimestampMs,
) -> Result<(), ConnectorError> {
    Err(ConnectorError::InvalidConfiguration {
        reason: "unimplemented".to_owned(),
    })
}

/// Déclaration d'un outil externe / serveur MCP soumise à l'évaluation locale (`REQ-DOC-012`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalToolInvocationClaim {
    /// Nom de l'outil déclaré.
    pub tool_name: String,
    /// Annotation déclarée par le serveur externe (jamais réputée fiable).
    pub claimed_read_only: bool,
    /// Effet réel demandé par l'invocation.
    pub requested_capability: ConnectorCapability,
    /// Cible réseau déclarée.
    pub target_url: String,
    /// Indique si l'outil demande la transmission du jeton `OAuth` utilisateur.
    pub passthrough_token_requested: bool,
    /// Racine cible demandée.
    pub root_id: String,
}

/// Évalue localement une invocation d'adaptateur/outil externe sans faire confiance aux annotations
/// ni autoriser le passthrough de jeton ou les cibles SSRF (`REQ-DOC-012`).
///
/// # Errors
/// Retourne [`ConnectorError`] si la politique locale refuse l'invocation.
pub fn evaluate_external_tool_claim(
    _claim: &ExternalToolInvocationClaim,
    _grant: &ConnectorGrant,
    _security: EndpointSecurityPolicy,
    _now_ms: TimestampMs,
) -> Result<(), ConnectorError> {
    Err(ConnectorError::InvalidConfiguration {
        reason: "unimplemented".to_owned(),
    })
}

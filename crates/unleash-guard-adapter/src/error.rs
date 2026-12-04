// SPDX-License-Identifier: Apache-2.0
//! Erreurs typées de l'adaptateur AI-Guard sans fuite de secret (`REQ-SEC-003`, `REQ-SEC-008`).

use thiserror::Error;
use unleash_action_broker::GuardPortError;

/// Erreur typée produite lors de la configuration, validation ou exécution HTTP de l'adaptateur AI-Guard.
///
/// Aucune variante ne doit jamais contenir de valeur secrète en clair (jeton Bearer, clé HMAC, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum GuardAdapterError {
    /// Endpoint HTTP/HTTPS invalide, non TLS ou porteur d'userinfo/fragment/query.
    #[error("endpoint AI-Guard invalide : {reason}")]
    InvalidEndpoint {
        /// Motif de validation (sans secret).
        reason: String,
    },

    /// Paramètre de configuration invalide.
    #[error("configuration AI-Guard invalide : {reason}")]
    InvalidConfig {
        /// Motif de validation (sans secret).
        reason: String,
    },

    /// Attribut sensible ou secret brut détecté avant sérialisation/envoi réseau.
    #[error("attribut sensible refusé avant émission réseau ({field}) : {reason}")]
    SensitiveAttributeRejected {
        /// Étiquette générique du champ rejeté (jamais la clé brute ni la valeur).
        field: String,
        /// Motif générique sans valeur secrète.
        reason: String,
    },

    /// Requête sortante invalide avant sérialisation.
    #[error("requête AI-Guard invalide : {reason}")]
    InvalidRequest {
        /// Motif de validation.
        reason: String,
    },

    /// Erreur réseau, TLS ou redirection HTTP refusée.
    #[error("erreur de transport AI-Guard : {detail}")]
    Transport {
        /// Détail transport expurgé.
        detail: String,
    },

    /// Délai configuré expiré sans réponse complète valide.
    #[error("délai AI-Guard expiré après {timeout_ms} ms")]
    Timeout {
        /// Délai configuré en ms.
        timeout_ms: u64,
    },

    /// Authentification HTTP refusée ou signature HMAC-SHA256 absente/invalide.
    #[error("authentification ou intégrité AI-Guard refusée : {reason}")]
    Unauthorized {
        /// Motif sans secret.
        reason: String,
    },

    /// Service AI-Guard indisponible (statut HTTP non 200 ou panne distante).
    #[error("service AI-Guard indisponible : {reason}")]
    Unavailable {
        /// Motif diagnostique sans secret.
        reason: String,
    },

    /// Corps de réponse HTTP dépassant le plafond configuré.
    #[error("réponse AI-Guard dépassant la limite de {limit_bytes} octets")]
    ResponseTooLarge {
        /// Plafond en octets.
        limit_bytes: usize,
    },

    /// Réponse JSON malformée, dupliquée, à champ inconnu ou incohérente.
    #[error("réponse AI-Guard malformée : {detail}")]
    MalformedResponse {
        /// Détail d'anomalie.
        detail: String,
    },

    /// Version de schéma ou de contrat incompatible.
    #[error("contrat AI-Guard incompatible : attendu '{expected}', observé '{observed}'")]
    IncompatibleProtocol {
        /// Version attendue.
        expected: String,
        /// Version observée (sanitisée).
        observed: String,
    },

    /// Conflit métier ou d'idempotence renvoyé par AI-Guard (`409 Conflict`).
    #[error("conflit AI-Guard ({code}) : {reason}")]
    Conflict {
        /// Code de conflit fermé renvoyé par le garde.
        code: String,
        /// Motif sans secret.
        reason: String,
    },

    /// Échec de canonisation RFC 8785 ou de calcul HMAC/SHA-256.
    #[error("échec de canonisation cryptographique : {detail}")]
    CanonicalizationFailed {
        /// Détail technique sans secret.
        detail: String,
    },
}

impl GuardAdapterError {
    /// Convertit cette erreur d'adaptateur en [`GuardPortError`] strictement fail-closed.
    #[must_use]
    pub fn into_guard_port_error(self) -> GuardPortError {
        match self {
            Self::Timeout { timeout_ms } => GuardPortError::Timeout { timeout_ms },
            Self::IncompatibleProtocol { expected, observed } => {
                GuardPortError::IncompatibleProtocol { expected, observed }
            }
            Self::Unauthorized { reason } => GuardPortError::Unauthorized { reason },
            Self::SensitiveAttributeRejected { field, reason } => GuardPortError::Unauthorized {
                reason: format!("attribut sensible refusé avant émission ({field}) : {reason}"),
            },
            Self::Unavailable { reason }
            | Self::InvalidEndpoint { reason }
            | Self::InvalidConfig { reason }
            | Self::InvalidRequest { reason }
            | Self::CanonicalizationFailed { detail: reason } => {
                GuardPortError::Unavailable { reason }
            }
            Self::Transport { detail } => GuardPortError::Transport { detail },
            Self::Conflict { code, reason } => GuardPortError::Conflict {
                code,
                detail: reason,
            },
            Self::ResponseTooLarge { limit_bytes } => GuardPortError::MalformedResponse {
                detail: format!("réponse AI-Guard dépassant {limit_bytes} octets"),
            },
            Self::MalformedResponse { detail } => GuardPortError::MalformedResponse { detail },
        }
    }
}

impl From<GuardAdapterError> for GuardPortError {
    fn from(err: GuardAdapterError) -> Self {
        err.into_guard_port_error()
    }
}

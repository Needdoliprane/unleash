// SPDX-License-Identifier: Apache-2.0
//! Erreurs typées de l'hôte Web distant `unleash-web` (`ADR-27`).
//!
//! Aucune variante ni projection HTTP ne contient jamais de secret, mot de passe, code unique,
//! cookie de session, clé privée TLS ou jeton OIDC (`INV-052`).

use std::net::SocketAddr;

use http::StatusCode;
use thiserror::Error;
use unleash_client::ClientError;
use unleash_gui_core::{GuiErrorPayload, PresentationError};
use unleash_platform::PlatformError;
use unleash_protocol::{ErrorCode, ReasonCode, RetryClass};

/// Erreur typée de cycle de vie, configuration, sécurité ou transport de `unleash-web`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WebError {
    /// Configuration invalide ou refus fail-closed au démarrage.
    #[error("Configuration unleash-web invalide : {0}")]
    Config(String),

    /// Erreur plateforme (par ex. chemin interdit sous `.claude/`, `INV-046`).
    #[error("Erreur plateforme unleash-web : {0}")]
    Platform(#[from] PlatformError),

    /// Fichier secret refusé (permissions trop larges, lien hors confinement, taille ou encodage).
    #[error("Fichier secret `{field}` refusé : {reason}")]
    SecretFile {
        /// Nom du champ de configuration concerné.
        field: &'static str,
        /// Motif borné sans contenu secret.
        reason: String,
    },

    /// Erreur de chargement ou de configuration TLS (`rustls`).
    #[error("Erreur TLS unleash-web : {0}")]
    Tls(String),

    /// Échec d'écoute sur l'adresse réseau configurée.
    #[error("Impossible d'écouter sur {addr} : {source}")]
    Bind {
        /// Adresse TCP demandée.
        addr: SocketAddr,
        /// Erreur OS sous-jacente.
        source: std::io::Error,
    },

    /// Erreur de configuration ou d'initialisation du module d'authentification.
    #[error("Erreur d'authentification unleash-web : {0}")]
    Auth(String),

    /// Capacité concurrente de vérification dépassée (`429 Too Many Requests`).
    #[error("Capacité de traitement temporairement saturée : {0}")]
    RateLimited(String),

    /// Erreur provenant du cœur de présentation partagé `unleash-gui-core`.
    #[error("Erreur de présentation unleash-web : {0}")]
    Presentation(#[from] PresentationError),

    /// Erreur d'I/O locale.
    #[error("Erreur I/O unleash-web : {0}")]
    Io(#[from] std::io::Error),

    /// Erreur interne du serveur HTTP/SSE.
    #[error("Erreur serveur unleash-web : {0}")]
    Server(String),
}

/// Erreur HTTP structurée prête à être rendue en JSON [`GuiErrorPayload`].
#[derive(Debug, Clone)]
pub(crate) struct HttpApiError {
    pub(crate) status: StatusCode,
    pub(crate) payload: GuiErrorPayload,
    pub(crate) retry_after_secs: Option<u64>,
}

impl HttpApiError {
    pub(crate) fn new(
        status: StatusCode,
        code: ErrorCode,
        reason_code: Option<ReasonCode>,
        retry_class: RetryClass,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            payload: GuiErrorPayload {
                code,
                reason_code,
                retry_class,
                message: message.into(),
            },
            retry_after_secs: None,
        }
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidArgument,
            None,
            RetryClass::Never,
            message,
        )
    }

    pub(crate) fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            ErrorCode::AuthenticationFailed,
            None,
            RetryClass::Never,
            message,
        )
    }

    pub(crate) fn forbidden(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            ErrorCode::CapabilityDenied,
            Some(ReasonCode::UnauthorizedAction),
            RetryClass::Never,
            message,
        )
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFoundOrHidden,
            None,
            RetryClass::Never,
            message,
        )
    }

    pub(crate) fn method_not_allowed() -> Self {
        Self::new(
            StatusCode::METHOD_NOT_ALLOWED,
            ErrorCode::InvalidArgument,
            None,
            RetryClass::Never,
            "Méthode HTTP non autorisée pour cette route.",
        )
    }

    pub(crate) fn payload_too_large(max_bytes: usize) -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::InvalidArgument,
            None,
            RetryClass::Never,
            format!("Corps de requête trop volumineux (plafond {max_bytes} octets)."),
        )
    }

    pub(crate) fn request_timeout(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::REQUEST_TIMEOUT,
            ErrorCode::InvalidArgument,
            None,
            RetryClass::AfterBackoff,
            message,
        )
    }

    pub(crate) fn misdirected_request(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::MISDIRECTED_REQUEST,
            ErrorCode::CapabilityDenied,
            Some(ReasonCode::UnauthorizedAction),
            RetryClass::Never,
            message,
        )
    }

    pub(crate) fn upgrade_required(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UPGRADE_REQUIRED,
            ErrorCode::CapabilityDenied,
            Some(ReasonCode::UnauthorizedAction),
            RetryClass::Never,
            message,
        )
    }

    pub(crate) fn too_many_requests(message: impl Into<String>, retry_after_secs: u64) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            payload: GuiErrorPayload {
                code: ErrorCode::RateLimited,
                reason_code: None,
                retry_class: RetryClass::AfterBackoff,
                message: message.into(),
            },
            retry_after_secs: Some(retry_after_secs.max(1)),
        }
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::InternalFailure,
            None,
            RetryClass::AfterBackoff,
            message,
        )
    }

    pub(crate) fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::InternalFailure,
            None,
            RetryClass::AfterBackoff,
            message,
        )
    }

    pub(crate) fn from_presentation(err: &PresentationError) -> Self {
        let payload = GuiErrorPayload::from(err);
        let status = match err {
            PresentationError::ForbiddenOperation { .. } => StatusCode::FORBIDDEN,
            PresentationError::InvalidInput { .. } => StatusCode::BAD_REQUEST,
            PresentationError::StreamCapacityExceeded { .. } => StatusCode::TOO_MANY_REQUESTS,
            PresentationError::CommandOutcomeUnknown { .. } => StatusCode::GATEWAY_TIMEOUT,
            PresentationError::Client(ClientError::Remote(ipc)) => match ipc.code {
                ErrorCode::InvalidArgument | ErrorCode::ProtocolIncompatible => {
                    StatusCode::BAD_REQUEST
                }
                ErrorCode::NotFoundOrHidden => StatusCode::NOT_FOUND,
                ErrorCode::AuthenticationFailed => StatusCode::UNAUTHORIZED,
                ErrorCode::CapabilityDenied | ErrorCode::ScopeDenied => StatusCode::FORBIDDEN,
                ErrorCode::RevisionConflict
                | ErrorCode::IdempotencyConflict
                | ErrorCode::StaleFence
                | ErrorCode::ResyncRequired => StatusCode::CONFLICT,
                ErrorCode::ResourceBusy | ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
                ErrorCode::BudgetExceeded
                | ErrorCode::IsolationUnavailable
                | ErrorCode::ContractViolation => StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::OutcomeUnknown => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::BAD_GATEWAY,
            },
            PresentationError::Client(
                ClientError::AlreadyTerminal { .. } | ClientError::StaleLineageLocked { .. },
            ) => StatusCode::CONFLICT,
            PresentationError::StreamCancelled
            | PresentationError::ClientNotConnected
            | PresentationError::Client(_) => StatusCode::SERVICE_UNAVAILABLE,
            PresentationError::Host(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self {
            status,
            payload,
            retry_after_secs: (status == StatusCode::TOO_MANY_REQUESTS).then_some(5),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unleash_domain::{AuthorityGeneration, CommandId};

    #[test]
    fn unleash_web_replay_maps_already_terminal_and_stale_lineage_to_409_conflict() {
        let already_terminal = PresentationError::Client(ClientError::AlreadyTerminal {
            command_id: CommandId::from_u128(0x0132_0001),
        });
        assert_eq!(
            HttpApiError::from_presentation(&already_terminal).status,
            StatusCode::CONFLICT
        );

        let stale = PresentationError::Client(ClientError::StaleLineageLocked {
            command_id: CommandId::from_u128(0x0132_0002),
            pinned_generation: AuthorityGeneration::from_u128(0x0132_0003),
        });
        assert_eq!(
            HttpApiError::from_presentation(&stale).status,
            StatusCode::CONFLICT
        );

        assert_eq!(
            HttpApiError::from_presentation(&PresentationError::ClientNotConnected).status,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}

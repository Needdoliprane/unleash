// SPDX-License-Identifier: Apache-2.0
//! Erreurs typées de la frontière `WebView` <-> hôte Tauri `unleash-gui`.

use thiserror::Error;
use unleash_client::ClientError;
pub use unleash_gui_core::GuiErrorPayload;
use unleash_gui_core::PresentationError;
use unleash_protocol::{ErrorCode, ReasonCode, RetryClass};
use unleash_update::UpdateError;

/// Erreur de la façade Tauri exposée au renderer sous forme structurée, sans jamais
/// divulguer de secret, de chemin socket interne ni de trace système sensible.
#[derive(Debug, Error)]
pub enum GuiError {
    /// L'opération demandée n'appartient pas au catalogue exposé au renderer GUI.
    #[error("Opération non autorisée pour le renderer GUI : {operation}")]
    ForbiddenOperation {
        /// Nom de l'opération refusée.
        operation: String,
    },

    /// La requête fournie par la `WebView` dépasse les bornes de taille ou viole la forme stricte.
    #[error("Entrée WebView invalide : {detail}")]
    InvalidInput {
        /// Description bornée du motif de rejet.
        detail: String,
    },

    /// Erreur provenant du client IPC commun ou du daemon.
    #[error("Erreur IPC backend : {0}")]
    Client(#[from] ClientError),

    /// Aucun client daemon configuré dans l'état de l'hôte.
    #[error("Client daemon non initialisé")]
    ClientNotConnected,

    /// Erreur du moteur Tauri.
    #[error("Erreur hôte Tauri : {0}")]
    Tauri(String),

    /// Aucune politique de distribution de mise à jour n'est épinglée sur l'hôte (`EXT-DIST`).
    #[error("Aucune politique de mise à jour de release configurée sur l'hôte (EXT-DIST)")]
    UpdaterNotConfigured,

    /// Erreur du pipeline de mise à jour signée (`unleash-update`, `ADR-14`, `Q-16`).
    #[error("Erreur de mise à jour : {0}")]
    Update(#[from] UpdateError),

    /// Erreur de capture ou de persistance coffre de secret (`REQ-SEC-003`), garantie sans octet secret.
    #[error("Erreur d'import natif de secret : {detail}")]
    SecretImport {
        /// Description bornée et non secrète du motif d'échec.
        detail: String,
    },

    /// Issue IPC/externe incertaine après envoi d'une commande mutante (`REQ-CORE-005`, `INV-026`).
    #[error(
        "Issue inconnue pour la commande {command_id} ({detail}) — réconciliation requise avant toute réémission"
    )]
    CommandOutcomeUnknown {
        /// Identifiant d'idempotence durable de la commande soumise.
        command_id: unleash_domain::CommandId,
        /// Motif borné de l'interruption ou du dépassement de délai.
        detail: String,
    },
}

impl From<PresentationError> for GuiError {
    fn from(err: PresentationError) -> Self {
        match err {
            PresentationError::ForbiddenOperation { operation } => {
                Self::ForbiddenOperation { operation }
            }
            PresentationError::InvalidInput { detail } => Self::InvalidInput { detail },
            PresentationError::Client(client_err) => Self::Client(client_err),
            PresentationError::ClientNotConnected => Self::ClientNotConnected,
            PresentationError::Host(msg) => Self::Tauri(msg),
            PresentationError::StreamCancelled => {
                Self::Tauri(String::from("Abonnement d'événements annulé"))
            }
            PresentationError::StreamCapacityExceeded { scope, limit } => Self::InvalidInput {
                detail: format!(
                    "Nombre maximal d'abonnements SubscribeEvents simultanés atteint ({scope}, plafond {limit})"
                ),
            },
            PresentationError::CommandOutcomeUnknown { command_id, detail } => {
                Self::CommandOutcomeUnknown { command_id, detail }
            }
        }
    }
}

fn map_update_error(update_err: &UpdateError) -> (ErrorCode, RetryClass) {
    match update_err {
        UpdateError::InvalidPublicKey(_)
        | UpdateError::InvalidDownloadConfig(_)
        | UpdateError::InvalidTargetPath(_)
        | UpdateError::InsecureUrlRejected(_)
        | UpdateError::HttpStatus { status: 400 } => {
            (ErrorCode::InvalidArgument, RetryClass::Never)
        }
        UpdateError::HttpStatus { status: 401 | 403 } => {
            (ErrorCode::CapabilityDenied, RetryClass::Never)
        }
        UpdateError::HttpStatus { status: 404 } | UpdateError::TargetNotFound(_) => {
            (ErrorCode::NotFoundOrHidden, RetryClass::Never)
        }
        UpdateError::HttpStatus { status: 429 } => {
            (ErrorCode::RateLimited, RetryClass::AfterBackoff)
        }
        UpdateError::HttpStatus { status: 500..=599 }
        | UpdateError::Transport(_)
        | UpdateError::Io { .. } => (ErrorCode::InternalFailure, RetryClass::AfterBackoff),
        UpdateError::SameVersionRejected { .. } | UpdateError::OrphanRollbackPresent { .. } => {
            (ErrorCode::RevisionConflict, RetryClass::AfterHumanDecision)
        }
        UpdateError::PostSwapRollbackFailed { .. } => {
            (ErrorCode::OutcomeUnknown, RetryClass::AfterReconciliation)
        }
        UpdateError::InvalidManifest(_)
        | UpdateError::CanonicalizationFailed(_)
        | UpdateError::UnknownKeyId { .. }
        | UpdateError::InvalidSignatureEncoding(_)
        | UpdateError::InvalidSignature
        | UpdateError::DowngradeRejected { .. }
        | UpdateError::PrereleaseRejectedOnStable { .. }
        | UpdateError::ChannelMismatch { .. }
        | UpdateError::BelowMinCompatibleVersion { .. }
        | UpdateError::PlatformMismatch { .. }
        | UpdateError::HttpStatus { .. }
        | UpdateError::DownloadTooLarge { .. }
        | UpdateError::SizeMismatch { .. }
        | UpdateError::ChecksumMismatch { .. }
        | UpdateError::PostSwapVerificationFailedRolledBack { .. } => {
            (ErrorCode::ContractViolation, RetryClass::Never)
        }
    }
}

impl From<&GuiError> for GuiErrorPayload {
    fn from(err: &GuiError) -> Self {
        match err {
            GuiError::ForbiddenOperation { .. } => Self {
                code: ErrorCode::CapabilityDenied,
                reason_code: Some(ReasonCode::UnauthorizedAction),
                retry_class: RetryClass::Never,
                message: err.to_string(),
            },
            GuiError::InvalidInput { .. } => Self {
                code: ErrorCode::InvalidArgument,
                reason_code: None,
                retry_class: RetryClass::Never,
                message: err.to_string(),
            },
            GuiError::Client(ClientError::Remote(ipc)) => Self {
                code: ipc.code,
                reason_code: ipc.reason_code,
                retry_class: ipc.retry_class,
                message: ipc.message.clone(),
            },
            GuiError::Client(other) => Self {
                code: ErrorCode::InternalFailure,
                reason_code: None,
                retry_class: RetryClass::AfterHumanDecision,
                message: other.to_string(),
            },
            GuiError::ClientNotConnected => Self {
                code: ErrorCode::InternalFailure,
                reason_code: None,
                retry_class: RetryClass::AfterBackoff,
                message: err.to_string(),
            },
            GuiError::Tauri(msg) => Self {
                code: ErrorCode::InternalFailure,
                reason_code: None,
                retry_class: RetryClass::AfterHumanDecision,
                message: msg.clone(),
            },
            GuiError::UpdaterNotConfigured => Self {
                code: ErrorCode::CapabilityDenied,
                reason_code: None,
                retry_class: RetryClass::AfterHumanDecision,
                message: err.to_string(),
            },
            GuiError::Update(update_err) => {
                let (code, retry_class) = map_update_error(update_err);
                Self {
                    code,
                    reason_code: None,
                    retry_class,
                    message: err.to_string(),
                }
            }
            GuiError::SecretImport { detail } => Self {
                code: ErrorCode::InternalFailure,
                reason_code: None,
                retry_class: RetryClass::AfterHumanDecision,
                message: detail.clone(),
            },
            GuiError::CommandOutcomeUnknown { .. } => Self {
                code: ErrorCode::OutcomeUnknown,
                reason_code: None,
                retry_class: RetryClass::AfterReconciliation,
                message: err.to_string(),
            },
        }
    }
}

impl serde::Serialize for GuiError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        GuiErrorPayload::from(self).serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn gui_error_payload_maps_all_update_and_secret_variants() {
        let cases: Vec<(GuiError, ErrorCode, RetryClass)> = vec![
            (
                GuiError::UpdaterNotConfigured,
                ErrorCode::CapabilityDenied,
                RetryClass::AfterHumanDecision,
            ),
            (
                GuiError::Update(UpdateError::HttpStatus { status: 400 }),
                ErrorCode::InvalidArgument,
                RetryClass::Never,
            ),
            (
                GuiError::Update(UpdateError::HttpStatus { status: 401 }),
                ErrorCode::CapabilityDenied,
                RetryClass::Never,
            ),
            (
                GuiError::Update(UpdateError::HttpStatus { status: 403 }),
                ErrorCode::CapabilityDenied,
                RetryClass::Never,
            ),
            (
                GuiError::Update(UpdateError::HttpStatus { status: 404 }),
                ErrorCode::NotFoundOrHidden,
                RetryClass::Never,
            ),
            (
                GuiError::Update(UpdateError::HttpStatus { status: 429 }),
                ErrorCode::RateLimited,
                RetryClass::AfterBackoff,
            ),
            (
                GuiError::Update(UpdateError::HttpStatus { status: 503 }),
                ErrorCode::InternalFailure,
                RetryClass::AfterBackoff,
            ),
            (
                GuiError::Update(UpdateError::TargetNotFound(PathBuf::from("/missing"))),
                ErrorCode::NotFoundOrHidden,
                RetryClass::Never,
            ),
            (
                GuiError::Update(UpdateError::InvalidManifest(String::from("bad json"))),
                ErrorCode::ContractViolation,
                RetryClass::Never,
            ),
            (
                GuiError::Update(UpdateError::InvalidSignature),
                ErrorCode::ContractViolation,
                RetryClass::Never,
            ),
            (
                GuiError::Update(UpdateError::SameVersionRejected {
                    version: semver::Version::new(0, 2, 0),
                }),
                ErrorCode::RevisionConflict,
                RetryClass::AfterHumanDecision,
            ),
            (
                GuiError::Update(UpdateError::PostSwapRollbackFailed {
                    verification_reason: String::from("fail"),
                    rollback_error: String::from("io"),
                    backup_path: PathBuf::from("/bak"),
                }),
                ErrorCode::OutcomeUnknown,
                RetryClass::AfterReconciliation,
            ),
            (
                GuiError::SecretImport {
                    detail: String::from("coffre verrouillé"),
                },
                ErrorCode::InternalFailure,
                RetryClass::AfterHumanDecision,
            ),
            (
                GuiError::CommandOutcomeUnknown {
                    command_id: unleash_domain::CommandId::from_u128(0xABCD_0001),
                    detail: String::from("timeout IPC après envoi"),
                },
                ErrorCode::OutcomeUnknown,
                RetryClass::AfterReconciliation,
            ),
            (
                GuiError::from(PresentationError::StreamCapacityExceeded {
                    scope: "session",
                    limit: 16,
                }),
                ErrorCode::InvalidArgument,
                RetryClass::Never,
            ),
        ];

        for (err, expected_code, expected_retry) in cases {
            let payload = GuiErrorPayload::from(&err);
            assert_eq!(payload.code, expected_code, "pour {err:?}");
            assert_eq!(payload.retry_class, expected_retry, "pour {err:?}");
            assert!(!payload.message.is_empty());
        }
    }
}

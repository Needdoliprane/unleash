// SPDX-License-Identifier: Apache-2.0
//! Erreurs typées de la frontière `WebView` <-> hôte Tauri `unleash-gui`.

use serde::Serialize;
use thiserror::Error;
use ts_rs::TS;
use unleash_client::ClientError;
use unleash_protocol::{ErrorCode, ReasonCode, RetryClass};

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

    /// Erreur du pipeline de mise à jour signée (`unleash-update`, `REQ-DIST-003`).
    #[error("Erreur de mise à jour : {0}")]
    Update(#[from] unleash_update::UpdateError),

    /// Erreur de capture native de secret (`REQ-SEC-003`), garantie sans aucun octet secret.
    #[error("Erreur d'import natif de secret : {detail}")]
    SecretImport {
        /// Description bornée et non secrète du motif d'échec.
        detail: String,
    },
}

/// Projection JSON sûre d'une [`GuiError`] retournée à la `WebView` par les commandes Tauri.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(deny_unknown_fields)]
pub struct GuiErrorPayload {
    /// Classe d'erreur canonique alignée sur le protocole Unleash.
    pub code: ErrorCode,
    /// Raison typée si disponible.
    pub reason_code: Option<ReasonCode>,
    /// Stratégie de reprise client.
    pub retry_class: RetryClass,
    /// Message borné sans secret ni chemin système sensible.
    pub message: String,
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
            GuiError::Update(update_err) => {
                let (code, retry_class) = match update_err {
                    unleash_update::UpdateError::InvalidPublicKey(_)
                    | unleash_update::UpdateError::InvalidDownloadConfig(_)
                    | unleash_update::UpdateError::InvalidTargetPath(_)
                    | unleash_update::UpdateError::TargetNotFound(_)
                    | unleash_update::UpdateError::InsecureUrlRejected(_) => {
                        (ErrorCode::InvalidArgument, RetryClass::Never)
                    }
                    unleash_update::UpdateError::SameVersionRejected { .. }
                    | unleash_update::UpdateError::OrphanRollbackPresent { .. } => {
                        (ErrorCode::RevisionConflict, RetryClass::AfterHumanDecision)
                    }
                    unleash_update::UpdateError::PostSwapRollbackFailed { .. } => {
                        (ErrorCode::OutcomeUnknown, RetryClass::AfterReconciliation)
                    }
                    unleash_update::UpdateError::Transport(_)
                    | unleash_update::UpdateError::Io { .. } => {
                        (ErrorCode::InternalFailure, RetryClass::AfterBackoff)
                    }
                    _ => (ErrorCode::ContractViolation, RetryClass::Never),
                };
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

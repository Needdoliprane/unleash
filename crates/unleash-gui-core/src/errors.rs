// SPDX-License-Identifier: Apache-2.0
//! Erreurs typées de la frontière de présentation agnostique (`unleash-gui-core`, `ADR-27`).
//!
//! Ces erreurs sont projetées vers [`GuiErrorPayload`] sans jamais exposer de secret,
//! de chemin de socket interne ni de trace système sensible.

use serde::Serialize;
use thiserror::Error;
use ts_rs::TS;
use unleash_client::ClientError;
use unleash_domain::CommandId;
use unleash_protocol::{ErrorCode, ReasonCode, RetryClass};

/// Erreur typée du cœur de présentation agnostique partagé entre `unleash-gui` et `unleash-web`.
#[derive(Debug, Error)]
pub enum PresentationError {
    /// L'opération demandée n'appartient pas au catalogue exposé aux clients GUI/Web.
    #[error("Opération non autorisée pour le renderer GUI : {operation}")]
    ForbiddenOperation {
        /// Nom de l'opération refusée.
        operation: String,
    },

    /// La requête reçue du renderer dépasse les bornes de taille ou viole la forme stricte.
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

    /// Erreur technique de la couche hôte (canal Tauri, transport SSE ou synchronisation interne).
    #[error("Erreur hôte de présentation : {0}")]
    Host(String),

    /// L'abonnement d'événements a été annulé avant ou pendant son initialisation (fermeture ou déconnexion).
    #[error("Abonnement d'événements annulé")]
    StreamCancelled,

    /// Plafond d'abonnements simultanés `SubscribeEvents` atteint (par session ou global).
    #[error(
        "Nombre maximal d'abonnements SubscribeEvents simultanés atteint ({scope}, plafond {limit})"
    )]
    StreamCapacityExceeded {
        /// Portée du plafond atteint (`"session"` ou `"global"`).
        scope: &'static str,
        /// Plafond maximal configuré.
        limit: usize,
    },

    /// Issue IPC/externe incertaine après envoi d'une commande mutante (`REQ-CORE-005`, `INV-026`).
    #[error(
        "Issue inconnue pour la commande {command_id} ({detail}) — réconciliation requise avant toute réémission"
    )]
    CommandOutcomeUnknown {
        /// Identifiant d'idempotence durable de la commande soumise.
        command_id: CommandId,
        /// Motif borné de l'interruption ou du dépassement de délai.
        detail: String,
    },
}

/// Projection JSON sûre d'une erreur de présentation retournée à la `WebView` ou au navigateur.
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

impl From<&PresentationError> for GuiErrorPayload {
    fn from(err: &PresentationError) -> Self {
        match err {
            PresentationError::ForbiddenOperation { .. } => Self {
                code: ErrorCode::CapabilityDenied,
                reason_code: Some(ReasonCode::UnauthorizedAction),
                retry_class: RetryClass::Never,
                message: err.to_string(),
            },
            PresentationError::InvalidInput { .. } => Self {
                code: ErrorCode::InvalidArgument,
                reason_code: None,
                retry_class: RetryClass::Never,
                message: err.to_string(),
            },
            PresentationError::Client(ClientError::Remote(ipc)) => Self {
                code: ipc.code,
                reason_code: ipc.reason_code,
                retry_class: ipc.retry_class,
                message: ipc.message.clone(),
            },
            PresentationError::Client(other) => Self {
                code: ErrorCode::InternalFailure,
                reason_code: None,
                retry_class: RetryClass::AfterHumanDecision,
                message: other.to_string(),
            },
            PresentationError::ClientNotConnected | PresentationError::StreamCancelled => Self {
                code: ErrorCode::InternalFailure,
                reason_code: None,
                retry_class: RetryClass::AfterBackoff,
                message: err.to_string(),
            },
            PresentationError::Host(msg) => Self {
                code: ErrorCode::InternalFailure,
                reason_code: None,
                retry_class: RetryClass::AfterHumanDecision,
                message: msg.clone(),
            },
            PresentationError::StreamCapacityExceeded { .. } => Self {
                code: ErrorCode::ResourceBusy,
                reason_code: None,
                retry_class: RetryClass::AfterBackoff,
                message: err.to_string(),
            },
            PresentationError::CommandOutcomeUnknown { .. } => Self {
                code: ErrorCode::OutcomeUnknown,
                reason_code: None,
                retry_class: RetryClass::AfterReconciliation,
                message: err.to_string(),
            },
        }
    }
}

impl serde::Serialize for PresentationError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        GuiErrorPayload::from(self).serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unleash_protocol::IpcError;

    #[test]
    fn presentation_error_maps_all_variants_to_canonical_payload() {
        let remote = IpcError::new(
            ErrorCode::RevisionConflict,
            Some(ReasonCode::UnauthorizedAction),
            "conflit",
            RetryClass::AfterRefresh,
        );
        let cases: Vec<(PresentationError, ErrorCode, RetryClass)> = vec![
            (
                PresentationError::ForbiddenOperation {
                    operation: String::from("Hello"),
                },
                ErrorCode::CapabilityDenied,
                RetryClass::Never,
            ),
            (
                PresentationError::InvalidInput {
                    detail: String::from("invalide"),
                },
                ErrorCode::InvalidArgument,
                RetryClass::Never,
            ),
            (
                PresentationError::Client(ClientError::Remote(remote)),
                ErrorCode::RevisionConflict,
                RetryClass::AfterRefresh,
            ),
            (
                PresentationError::Client(ClientError::Disconnected { operation: "Query" }),
                ErrorCode::InternalFailure,
                RetryClass::AfterHumanDecision,
            ),
            (
                PresentationError::ClientNotConnected,
                ErrorCode::InternalFailure,
                RetryClass::AfterBackoff,
            ),
            (
                PresentationError::Host(String::from("canal fermé")),
                ErrorCode::InternalFailure,
                RetryClass::AfterHumanDecision,
            ),
            (
                PresentationError::StreamCancelled,
                ErrorCode::InternalFailure,
                RetryClass::AfterBackoff,
            ),
            (
                PresentationError::StreamCapacityExceeded {
                    scope: "session",
                    limit: 8,
                },
                ErrorCode::ResourceBusy,
                RetryClass::AfterBackoff,
            ),
            (
                PresentationError::CommandOutcomeUnknown {
                    command_id: CommandId::from_u128(0xABCD_0001),
                    detail: String::from("timeout"),
                },
                ErrorCode::OutcomeUnknown,
                RetryClass::AfterReconciliation,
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

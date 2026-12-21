// SPDX-License-Identifier: Apache-2.0
//! Erreurs typées de persistance et projection vers le catalogue d'erreurs IPC.

use thiserror::Error;
use unleash_domain::{
    ActionId, AuthorityGeneration, CommandId, DaemonInstanceId, ReceiptId, Revision, Sha256Digest,
    StreamId,
};
use unleash_protocol::{ErrorCode, EventCursor, IpcError, ReasonCode, RetryClass};
use uuid::Uuid;

/// Erreur produite par les opérations de stockage `unleash-store`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum StoreError {
    /// Le build `SQLite` natif ne satisfait pas la matrice de qualification ou diverge de la valeur compilée.
    #[error("Build SQLite non qualifié : {detail}")]
    BuildUnqualified {
        /// Détail technique du refus.
        detail: String,
    },

    /// La file du writer (8 demandes max) est pleine (`ResourceBusy/BACKPRESSURE`).
    #[error("File du writer saturée ({queue_depth}/{max_depth})")]
    Backpressure {
        /// Profondeur observée lors du refus.
        queue_depth: usize,
        /// Capacité maximale configurée.
        max_depth: usize,
    },

    /// Contention `SQLITE_BUSY` après expiration de `busy_timeout`.
    #[error("Base de données occupée (SQLITE_BUSY) : {0}")]
    StorageBusy(String),

    /// Espace disque libre inférieur au seuil critique (1 GiB par défaut).
    #[error(
        "Espace disque critique insuffisant : {available_bytes} octets libres (< {required_bytes})"
    )]
    StorageLowSpace {
        /// Octets disponibles observés.
        available_bytes: u64,
        /// Seuil minimum exigé.
        required_bytes: u64,
    },

    /// Disque plein ou quota pages atteint (`SQLITE_FULL`).
    #[error("Stockage plein (SQLITE_FULL) : {0}")]
    StorageFull(String),

    /// Erreur d'I/O stockage (`SQLITE_IOERR`) ou canal writer fermé.
    #[error("Stockage indisponible (SQLITE_IOERR) : {0}")]
    StorageUnavailable(String),

    /// Le stockage n'a pas confirmé l'issue d'un commit de commande.
    #[error("Issue du commit de la commande {command_id} inconnue")]
    CommandCommitOutcomeUnknown {
        /// Commande dont le reçu doit être recherché avant toute nouvelle décision.
        command_id: CommandId,
    },

    /// Le stockage n'a pas confirmé le commit d'initialisation des principaux du daemon.
    #[error("Issue du commit d'initialisation des principaux du daemon inconnue")]
    PrincipalInitializationCommitOutcomeUnknown,

    /// Le stockage n'a pas confirmé le commit d'une entrée en récupération.
    #[error("Issue du commit de reprise inconnue pour l'instance {daemon_instance_id}")]
    RecoveryEntryCommitOutcomeUnknown {
        /// Instance dont l'entrée doit être réconciliée avec l'état et le journal durables.
        daemon_instance_id: DaemonInstanceId,
    },

    /// Le stockage n'a pas confirmé le commit d'une fin de récupération.
    #[error(
        "Issue du commit de fin de reprise inconnue pour {ready_event_id} (début {started_event_id})"
    )]
    RecoveryCompletionCommitOutcomeUnknown {
        /// Événement durable d'entrée en récupération.
        started_event_id: Uuid,
        /// Identité exacte de l'événement de fin à rechercher dans le journal.
        ready_event_id: Uuid,
    },

    /// Corruption détectée (`SQLITE_CORRUPT`, `SQLITE_NOTADB`, échec `integrity_check`).
    #[error("Corruption de stockage détectée : {0}")]
    StorageCorrupt(String),

    /// Violation d'un invariant interne ou d'une contrainte domaine en base.
    #[error("Violation d'invariant de stockage : {0}")]
    InvariantViolation(String),

    /// Lignée d'autorité (`authority_generation`) différente de la lignée active du daemon.
    #[error("Lignée d'autorité obsolète : attendue '{expected}', reçue '{actual}'")]
    StaleAuthorityGeneration {
        /// Lignée active en base.
        expected: AuthorityGeneration,
        /// Lignée portée par la commande ou le jeton.
        actual: AuthorityGeneration,
        /// Identifiant de commande associé si connu.
        command_id: Option<CommandId>,
    },

    /// Époque ou fence monotone obsolète dans la même lignée.
    #[error("Fence ou époque obsolète : {message}")]
    StaleFence {
        /// Détail du refus de fence.
        message: String,
    },

    /// Instantané autonome identique (même lignée, époque et séquence) à celui déjà publié.
    #[error("Instantané identique à celui déjà publié")]
    SnapshotUnchanged,

    /// Même `(actor_id, command_id)` avec un digest canonique différent.
    #[error("Conflit d'idempotence pour la commande {command_id}")]
    IdempotencyConflict {
        /// Identifiant de commande en conflit.
        command_id: CommandId,
    },

    /// Réponse purgée dans le tombstone : la fenêtre garantie d'idempotence a expiré.
    #[error("Fenêtre d'idempotence expirée pour la commande {command_id} (reçu {receipt_id})")]
    IdempotencyWindowExpired {
        /// Commande expirée.
        command_id: CommandId,
        /// Reçu historique conservé pour inspection causale.
        receipt_id: ReceiptId,
    },

    /// Révision attendue différente de la révision courante de l'agrégat.
    #[error("Conflit de révision : attendue {expected_revision}, courante {current_revision}")]
    RevisionConflict {
        /// Révision courante persistée.
        current_revision: Revision,
        /// Révision fournie par la commande.
        expected_revision: Revision,
        /// Identifiant de commande associé.
        command_id: Option<CommandId>,
    },

    /// Version de protocole IPC refusée (ex: `unleash.ipc.v1`).
    #[error("Protocole incompatible : '{version}'")]
    ProtocolIncompatible {
        /// Chaîne de version fournie.
        version: String,
    },

    /// Argument ou contrat d'entrée invalide.
    #[error("Argument invalide : {message}")]
    InvalidArgument {
        /// Code de raison associé éventuel.
        reason: Option<ReasonCode>,
        /// Description de l'erreur.
        message: String,
    },

    /// Publication ou prise de pin visant un objet en cours de suppression (`deleting`).
    #[error("Objet {object_hash} en cours de suppression (OBJECT_DELETING)")]
    ObjectDeleting {
        /// Empreinte de l'objet visé.
        object_hash: Sha256Digest,
    },

    /// Tentative de suppression d'un objet encore protégé par un pin.
    #[error("Objet {object_hash} protégé par un pin actif")]
    ObjectPinned {
        /// Empreinte de l'objet protégé.
        object_hash: Sha256Digest,
    },

    /// Tentative de suppression d'un objet encore référencé en état `live`.
    #[error("Objet {object_hash} encore référencé")]
    ObjectReferenced {
        /// Empreinte de l'objet référencé.
        object_hash: Sha256Digest,
    },

    /// Une barrière globale de sauvegarde bloque la suppression d'objets.
    #[error("Barrière globale de sauvegarde active")]
    BackupBarrierActive,

    /// Dépassement d'un compte budgétaire atomique.
    #[error("Budget épuisé sur le compte '{account_id}'")]
    BudgetExhausted {
        /// Compte bloquant.
        account_id: String,
    },

    /// Le délai a expiré dans la transaction qui a refusé la commande du pilote.
    #[error("échéance du replay dépassée")]
    ReplayExpired {
        /// Dernier événement engagé à diffuser aux abonnés.
        cursor: EventCursor,
    },

    /// Une activation dépasserait le plafond cumulatif du run.
    #[error("Budget d’activations du workflow épuisé")]
    WorkflowActivationBudgetExhausted,

    /// Tarif absent pour l'action demandée.
    #[error("Tarif inconnu pour le modèle '{model_id}'")]
    PricingUnknown {
        /// Modèle concerné.
        model_id: String,
    },

    /// Tarif périmé sous politique `pricing_stale_policy=block`.
    #[error("Catalogue tarifaire périmé '{pricing_version}'")]
    PricingStale {
        /// Version tarifaire concernée.
        pricing_version: String,
    },

    /// Capacité d'exécution saturée ou gelée.
    #[error("Capacité d'exécution indisponible : {0}")]
    CapacityBlocked(String),

    /// Configuration incohérente de la réserve de contrôle.
    #[error("Réserve de contrôle incohérente : {0}")]
    ControlReserveIncoherent(String),

    /// Le prédécesseur d'un run n'est pas terminal.
    #[error("Prédécesseur non terminal (état '{state}')")]
    PredecessorNotTerminal {
        /// État actuel du prédécesseur.
        state: String,
    },

    /// Un run possède déjà un successeur direct.
    #[error("Un successeur direct existe déjà")]
    SuccessorExists,

    /// Restauration bloquée par un inventaire incomplet ou un exécuteur non neutralisé.
    #[error("Restauration bloquée : {0}")]
    RestorationBlocked(String),

    /// Sauvegarde, capsule ou prérequis de restauration incomplets.
    #[error("Sauvegarde ou restauration incomplète : {0}")]
    RestoreIncomplete(String),

    /// Preuve ou objet manquant ou indisponible.
    #[error("Preuve ou objet indisponible : {0}")]
    EvidenceUnavailable(String),

    /// Flux d'événements ou curseur obsolète nécessitant une resynchronisation par snapshot.
    #[error("Resynchronisation requise sur le flux {stream_id} : {reason}")]
    ResyncRequired {
        /// Identifiant du flux actif.
        stream_id: StreamId,
        /// Watermark courant.
        watermark: EventCursor,
        /// Motif du resync.
        reason: String,
    },

    /// Seuil d'arrêt WAL (32 MiB par défaut) atteint : écritures non critiques refusées.
    #[error("Seuil d'arrêt WAL atteint ({wal_bytes} >= {limit_bytes} octets)")]
    WalPressureStop {
        /// Taille WAL observée.
        wal_bytes: u64,
        /// Plafond d'arrêt configuré.
        limit_bytes: u64,
    },

    /// Une transaction dépasse la borne de croissance WAL (1 MiB par défaut).
    #[error("Croissance WAL par transaction dépassée ({growth_bytes} > {max_bytes} octets)")]
    TxWalGrowthExceeded {
        /// Croissance mesurée.
        growth_bytes: u64,
        /// Plafond autorisé par transaction.
        max_bytes: u64,
    },

    /// Un export dépasse son quota d'octets autorisé (8 MiB par défaut).
    #[error("Quota d'export dépassé ({bytes_written} > {max_bytes} octets)")]
    ExportQuotaExceeded {
        /// Octets émis avant arrêt.
        bytes_written: u64,
        /// Quota configuré.
        max_bytes: u64,
    },

    /// Budget de stockage des sauvegardes manuelles dépassé (`CLD-077`, `BudgetExceeded/BUDGET_EXHAUSTED`).
    #[error(
        "Plafond stockage sauvegardes manuelles dépassé : {detail} (nouvelle={estimated_bytes} o, retenues={retained_bytes}/{max_bytes} o, copies={retained_count}/{max_count})"
    )]
    BackupStorageBudgetExceeded {
        /// Volume estimé ou réel de la nouvelle sauvegarde en octets.
        estimated_bytes: u64,
        /// Volume déjà retenu/verrouillé en octets.
        retained_bytes: u64,
        /// Plafond cumulé configuré en octets.
        max_bytes: u64,
        /// Nombre de sauvegardes manuelles retenues/verrouillées.
        retained_count: usize,
        /// Nombre maximal configuré de sauvegardes manuelles.
        max_count: usize,
        /// Motif détaillé du refus.
        detail: String,
    },

    /// Transaction de lecture dépassant la borne de durée (5 s par défaut).
    #[error("Transaction de lecture expirée ({elapsed_ms}ms > {max_ms}ms)")]
    ReadTimeout {
        /// Durée écoulée en ms.
        elapsed_ms: u64,
        /// Durée maximale en ms.
        max_ms: u64,
    },

    /// Version de schéma supérieure au maximum supporté par ce binaire.
    #[error("Version de schéma {found} non supportée (maximum supporté : {supported_max})")]
    UnsupportedSchemaVersion {
        /// Version trouvée en base.
        found: i64,
        /// Version maximale supportée.
        supported_max: i64,
    },

    /// Format ou catalogue `SQLite` différent du schéma livré.
    #[error("Schéma SQLite incompatible : {0}")]
    SqliteSchemaMismatch(&'static str),

    /// Entité introuvable.
    #[error("Entité introuvable : {0}")]
    NotFound(String),

    /// Panne ou arrêt déclenché par un point de coupure de test.
    #[error("Panne injectée au point de coupure {cutpoint} : {message}")]
    CutpointInjected {
        /// Nom du point de coupure.
        cutpoint: String,
        /// Motif configuré.
        message: String,
    },

    /// Erreur d'I/O système.
    #[error("Erreur I/O : {0}")]
    Io(#[from] std::io::Error),

    /// Erreur de sérialisation JSON.
    #[error("Erreur JSON : {0}")]
    Json(#[from] serde_json::Error),

    /// Erreur protocolaire.
    #[error("Erreur protocolaire : {0}")]
    Protocol(#[from] unleash_protocol::ProtocolError),

    /// Erreur de transition de domaine.
    #[error("Erreur de domaine : {0}")]
    Domain(#[from] unleash_domain::DomainTransitionError),

    /// Opération non autorisée pour l'appelant (`CapabilityDenied/OPERATION_NOT_AUTHORIZED`).
    #[error("Opération non autorisée : {0}")]
    Unauthorized(String),

    /// Identité du pair ou du décideur non vérifiée (`CapabilityDenied/IDENTITY_UNVERIFIED`).
    #[error("Identité non vérifiée : {0}")]
    IdentityUnverified(String),

    /// Capacité refusée avec code de raison explicite (`SubjectSuspended`, `SubjectRevoked`, etc.).
    #[error("Capacité refusée : {message}")]
    CapabilityDenied {
        /// Code de raison associé.
        reason: ReasonCode,
        /// Détail du refus.
        message: String,
    },

    /// Accès refusé au scope demandé (`ScopeDenied`).
    #[error("Scope refusé : {message}")]
    ScopeDenied {
        /// Raison éventuelle (`ACCESS_DENIED`, `ACCESS_REVOKED`, etc.).
        reason: Option<ReasonCode>,
        /// Description du refus.
        message: String,
    },

    /// Violation contractuelle explicite (`ContractViolation`).
    #[error("Violation de contrat : {message}")]
    ContractViolation {
        /// Raison éventuelle.
        reason: Option<ReasonCode>,
        /// Description de l'erreur contractuelle.
        message: String,
    },

    /// Procédure de récupération en cours ou scope gelé (`ResourceBusy/RECOVERY_IN_PROGRESS`).
    #[error("Récupération en cours ou scope gelé : {0}")]
    RecoveryInProgress(String),

    /// Issue d'effet externe inconnue (`OutcomeUnknown/UNRESOLVED_EFFECT`).
    #[error("Issue d'action {action_id} inconnue : {detail}")]
    ActionOutcomeUnknown {
        /// Identifiant de l'action incertaine.
        action_id: ActionId,
        /// Détail de l'incertitude.
        detail: String,
    },

    /// Incohérence d'inventaire ou de comptabilité budgétaire (`ResourceBusy/ACCOUNTING_MISMATCH`).
    #[error("Incohérence comptable ou d'inventaire : {0}")]
    AccountingMismatch(String),

    /// Erreur de validation d'identifiant ou de digest.
    #[error("Identifiant ou digest invalide : {0}")]
    IdValidation(#[from] unleash_domain::IdValidationError),
}

impl StoreError {
    /// Convertit l'erreur de stockage en classe wire [`ErrorCode`].
    #[must_use]
    pub const fn error_code(&self) -> ErrorCode {
        match self {
            Self::BuildUnqualified { .. }
            | Self::StorageFull(_)
            | Self::StorageUnavailable(_)
            | Self::StorageCorrupt(_)
            | Self::InvariantViolation(_)
            | Self::UnsupportedSchemaVersion { .. }
            | Self::SqliteSchemaMismatch(_)
            | Self::Io(_)
            | Self::Json(_)
            | Self::CutpointInjected { .. } => ErrorCode::InternalFailure,

            Self::Backpressure { .. }
            | Self::StorageBusy(_)
            | Self::StorageLowSpace { .. }
            | Self::ObjectDeleting { .. }
            | Self::ObjectPinned { .. }
            | Self::BackupBarrierActive
            | Self::CapacityBlocked(_)
            | Self::PredecessorNotTerminal { .. }
            | Self::RestorationBlocked(_)
            | Self::RecoveryInProgress(_)
            | Self::AccountingMismatch(_)
            | Self::WalPressureStop { .. }
            | Self::ReadTimeout { .. } => ErrorCode::ResourceBusy,

            Self::StaleAuthorityGeneration { .. }
            | Self::StaleFence { .. }
            | Self::SnapshotUnchanged => ErrorCode::StaleFence,

            Self::IdempotencyConflict { .. } => ErrorCode::IdempotencyConflict,

            Self::IdempotencyWindowExpired { .. }
            | Self::ObjectReferenced { .. }
            | Self::RestoreIncomplete(_)
            | Self::EvidenceUnavailable(_)
            | Self::ContractViolation { reason: None, .. }
            | Self::Domain(_) => ErrorCode::ContractViolation,

            Self::ContractViolation {
                reason: Some(r), ..
            }
            | Self::ScopeDenied {
                reason: Some(r), ..
            }
            | Self::InvalidArgument {
                reason: Some(r), ..
            } => r.error_code(),

            Self::CommandCommitOutcomeUnknown { .. }
            | Self::PrincipalInitializationCommitOutcomeUnknown
            | Self::RecoveryEntryCommitOutcomeUnknown { .. }
            | Self::RecoveryCompletionCommitOutcomeUnknown { .. }
            | Self::ActionOutcomeUnknown { .. } => ErrorCode::OutcomeUnknown,

            Self::Unauthorized(_) | Self::IdentityUnverified(_) => ErrorCode::CapabilityDenied,
            Self::CapabilityDenied { reason, .. } => reason.error_code(),
            Self::ScopeDenied { reason: None, .. } => ErrorCode::ScopeDenied,

            Self::RevisionConflict { .. } => ErrorCode::RevisionConflict,
            Self::ProtocolIncompatible { .. } => ErrorCode::ProtocolIncompatible,

            Self::InvalidArgument { reason: None, .. }
            | Self::ReplayExpired { .. }
            | Self::ControlReserveIncoherent(_)
            | Self::SuccessorExists
            | Self::TxWalGrowthExceeded { .. }
            | Self::ExportQuotaExceeded { .. }
            | Self::Protocol(_)
            | Self::IdValidation(_) => ErrorCode::InvalidArgument,

            Self::BudgetExhausted { .. }
            | Self::WorkflowActivationBudgetExhausted
            | Self::BackupStorageBudgetExceeded { .. }
            | Self::PricingUnknown { .. }
            | Self::PricingStale { .. } => ErrorCode::BudgetExceeded,

            Self::ResyncRequired { .. } => ErrorCode::ResyncRequired,
            Self::NotFound(_) => ErrorCode::NotFoundOrHidden,
        }
    }

    /// Renvoie le [`ReasonCode`] canonique associé lorsqu'il existe.
    #[must_use]
    pub const fn reason_code(&self) -> Option<ReasonCode> {
        match self {
            Self::BuildUnqualified { .. } => Some(ReasonCode::StorageBuildUnqualified),
            Self::Backpressure { .. } | Self::WalPressureStop { .. } => {
                Some(ReasonCode::Backpressure)
            }
            Self::StorageBusy(_) | Self::ReadTimeout { .. } => Some(ReasonCode::StorageBusy),
            Self::StorageLowSpace { .. } => Some(ReasonCode::StorageLowSpace),
            Self::StorageFull(_) => Some(ReasonCode::StorageFull),
            Self::StorageUnavailable(_) => Some(ReasonCode::StorageUnavailable),
            Self::StorageCorrupt(_) => Some(ReasonCode::StorageCorrupt),
            Self::InvariantViolation(_)
            | Self::UnsupportedSchemaVersion { .. }
            | Self::SqliteSchemaMismatch(_) => Some(ReasonCode::InvariantViolation),
            Self::StaleAuthorityGeneration { .. } => Some(ReasonCode::StaleAuthorityGeneration),
            Self::StaleFence { .. } => Some(ReasonCode::StaleEpoch),
            Self::IdempotencyWindowExpired { .. } => Some(ReasonCode::IdempotencyWindowExpired),
            Self::ObjectDeleting { .. } => Some(ReasonCode::ObjectDeleting),
            Self::BudgetExhausted { .. }
            | Self::WorkflowActivationBudgetExhausted
            | Self::BackupStorageBudgetExceeded { .. } => Some(ReasonCode::BudgetExhausted),
            Self::PricingUnknown { .. } => Some(ReasonCode::PricingUnknown),
            Self::PricingStale { .. } => Some(ReasonCode::PricingStale),
            Self::ControlReserveIncoherent(_) => Some(ReasonCode::ControlReserveIncoherent),
            Self::PredecessorNotTerminal { .. } => Some(ReasonCode::PredecessorNotTerminal),
            Self::SuccessorExists => Some(ReasonCode::SuccessorExists),
            Self::RestorationBlocked(_) => Some(ReasonCode::RestorationBlocked),
            Self::RestoreIncomplete(_) => Some(ReasonCode::RestoreIncomplete),
            Self::EvidenceUnavailable(_) => Some(ReasonCode::EvidenceUnavailable),
            Self::Unauthorized(_) => Some(ReasonCode::OperationNotAuthorized),
            Self::IdentityUnverified(_) => Some(ReasonCode::IdentityUnverified),
            Self::CapabilityDenied { reason, .. } => Some(*reason),
            Self::RecoveryInProgress(_) => Some(ReasonCode::RecoveryInProgress),
            Self::ActionOutcomeUnknown { .. } => Some(ReasonCode::UnresolvedEffect),
            Self::AccountingMismatch(_) => Some(ReasonCode::AccountingMismatch),
            Self::ContractViolation { reason, .. }
            | Self::ScopeDenied { reason, .. }
            | Self::InvalidArgument { reason, .. } => *reason,
            Self::ResyncRequired { .. } => Some(ReasonCode::CursorExpired),
            Self::TxWalGrowthExceeded { .. } | Self::ExportQuotaExceeded { .. } => {
                Some(ReasonCode::SchemaLimitExceeded)
            }
            _ => None,
        }
    }

    /// Renvoie la politique de reprise [`RetryClass`] conforme au contrat canonique.
    #[must_use]
    pub const fn retry_class(&self) -> RetryClass {
        if let Some(reason) = self.reason_code() {
            return reason.default_retry_class();
        }
        match self {
            Self::RevisionConflict { .. } | Self::ObjectPinned { .. } => RetryClass::AfterRefresh,
            Self::BackupBarrierActive | Self::CapacityBlocked(_) => RetryClass::AfterBackoff,
            Self::Io(_) | Self::Json(_) | Self::CutpointInjected { .. } => {
                RetryClass::AfterReconciliation
            }
            _ => RetryClass::Never,
        }
    }

    /// Projette cette erreur vers le DTO wire normatif [`IpcError`].
    #[must_use]
    pub fn to_ipc_error(&self) -> IpcError {
        let mut err = IpcError::new(
            self.error_code(),
            self.reason_code(),
            self.to_string(),
            self.retry_class(),
        );
        match self {
            Self::StaleAuthorityGeneration {
                command_id: Some(cmd),
                ..
            } => {
                err = err.with_command_id(*cmd);
            }
            Self::IdempotencyConflict { command_id }
            | Self::CommandCommitOutcomeUnknown { command_id }
            | Self::IdempotencyWindowExpired { command_id, .. } => {
                err = err.with_command_id(*command_id);
            }
            Self::RevisionConflict {
                current_revision,
                command_id,
                ..
            } => {
                err = err.with_current_revision(*current_revision);
                if let Some(cmd) = command_id {
                    err = err.with_command_id(*cmd);
                }
            }
            _ => {}
        }
        err
    }

    /// Convertit une erreur `rusqlite` vers la classe de stockage exacte (`SQLITE_BUSY`, `FULL`, `IOERR`, `CORRUPT`).
    #[must_use]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "Permet l'usage direct `.map_err(StoreError::from_rusqlite)` sur rusqlite::Result"
    )]
    pub fn from_rusqlite(err: rusqlite::Error) -> Self {
        match &err {
            rusqlite::Error::SqliteFailure(ffi_err, msg) => {
                let detail = msg
                    .as_deref()
                    .map_or_else(|| err.to_string(), ToOwned::to_owned);
                match ffi_err.code {
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => {
                        Self::StorageBusy(detail)
                    }
                    rusqlite::ErrorCode::DiskFull | rusqlite::ErrorCode::TooBig => {
                        Self::StorageFull(detail)
                    }
                    rusqlite::ErrorCode::SystemIoFailure | rusqlite::ErrorCode::CannotOpen => {
                        Self::StorageUnavailable(detail)
                    }
                    rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase => {
                        Self::StorageCorrupt(detail)
                    }
                    rusqlite::ErrorCode::ConstraintViolation => Self::InvariantViolation(detail),
                    _ => Self::StorageUnavailable(detail),
                }
            }
            rusqlite::Error::QueryReturnedNoRows => {
                Self::NotFound("aucune ligne retournée".to_owned())
            }
            other => Self::InvariantViolation(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::from_rusqlite(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unleash_domain::CommandId;

    #[expect(
        clippy::too_many_lines,
        reason = "Catalogue complet des variantes StoreError vérifiées en projection IPC"
    )]
    fn build_error_samples() -> Vec<StoreError> {
        let auth = AuthorityGeneration::from_u128(1);
        let cmd = CommandId::from_u128(2);
        let rcpt = ReceiptId::from_u128(3);
        let digest = Sha256Digest::from_bytes(b"digest");
        let stream = StreamId::from_u128(4);
        let cursor = EventCursor::new(stream, unleash_domain::Sequence::new(1));

        vec![
            StoreError::BuildUnqualified {
                detail: "test".to_owned(),
            },
            StoreError::Backpressure {
                queue_depth: 8,
                max_depth: 8,
            },
            StoreError::WalPressureStop {
                wal_bytes: 33,
                limit_bytes: 32,
            },
            StoreError::StorageBusy("busy".to_owned()),
            StoreError::ReadTimeout {
                elapsed_ms: 5001,
                max_ms: 5000,
            },
            StoreError::StorageLowSpace {
                available_bytes: 1,
                required_bytes: 2,
            },
            StoreError::StorageFull("full".to_owned()),
            StoreError::StorageUnavailable("io".to_owned()),
            StoreError::StorageCorrupt("corrupt".to_owned()),
            StoreError::InvariantViolation("inv".to_owned()),
            StoreError::UnsupportedSchemaVersion {
                found: 99,
                supported_max: 2,
            },
            StoreError::StaleAuthorityGeneration {
                expected: auth,
                actual: AuthorityGeneration::from_u128(9),
                command_id: Some(cmd),
            },
            StoreError::StaleFence {
                message: "stale".to_owned(),
            },
            StoreError::IdempotencyWindowExpired {
                command_id: cmd,
                receipt_id: rcpt,
            },
            StoreError::ObjectDeleting {
                object_hash: digest,
            },
            StoreError::BudgetExhausted {
                account_id: "acc".to_owned(),
            },
            StoreError::BackupStorageBudgetExceeded {
                estimated_bytes: 2048,
                retained_bytes: 1024,
                max_bytes: 2048,
                retained_count: 5,
                max_count: 5,
                detail: "plafond manuel atteint".to_owned(),
            },
            StoreError::PricingUnknown {
                model_id: "m".to_owned(),
            },
            StoreError::PricingStale {
                pricing_version: "pv".to_owned(),
            },
            StoreError::ControlReserveIncoherent("bad".to_owned()),
            StoreError::PredecessorNotTerminal {
                state: "running".to_owned(),
            },
            StoreError::SuccessorExists,
            StoreError::RestorationBlocked("blocked".to_owned()),
            StoreError::RestoreIncomplete("incomplete".to_owned()),
            StoreError::EvidenceUnavailable("ev".to_owned()),
            StoreError::ResyncRequired {
                stream_id: stream,
                watermark: cursor,
                reason: "expired".to_owned(),
            },
            StoreError::TxWalGrowthExceeded {
                growth_bytes: 2,
                max_bytes: 1,
            },
            StoreError::ExportQuotaExceeded {
                bytes_written: 9,
                max_bytes: 8,
            },
            StoreError::InvalidArgument {
                reason: Some(ReasonCode::OperationNotAuthorized),
                message: "denied".to_owned(),
            },
            StoreError::Unauthorized("denied".to_owned()),
            StoreError::IdentityUnverified("unverified".to_owned()),
            StoreError::CapabilityDenied {
                reason: ReasonCode::SubjectSuspended,
                message: "suspended".to_owned(),
            },
            StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessRevoked),
                message: "revoked".to_owned(),
            },
            StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: "immutable".to_owned(),
            },
            StoreError::RecoveryInProgress("recovery".to_owned()),
            StoreError::ActionOutcomeUnknown {
                action_id: ActionId::from_u128(5),
                detail: "unknown".to_owned(),
            },
            StoreError::AccountingMismatch("mismatch".to_owned()),
        ]
    }

    #[test]
    fn test_reason_codes_align_with_error_codes_and_ipc_projection() {
        for err in build_error_samples() {
            if let Some(rc) = err.reason_code() {
                assert_eq!(
                    err.error_code(),
                    rc.error_code(),
                    "error_code diverge pour {err:?} ({rc:?})"
                );
                let ipc = err.to_ipc_error();
                assert_eq!(ipc.code, rc.error_code());
                assert_eq!(ipc.reason_code, Some(rc));
            }
        }
    }

    #[test]
    fn command_commit_uncertainty_disables_retry() {
        let command_id = CommandId::from_u128(6);
        let error = StoreError::CommandCommitOutcomeUnknown { command_id };
        let ipc = error.to_ipc_error();
        assert_eq!(ipc.code, ErrorCode::OutcomeUnknown);
        assert_eq!(ipc.command_id, Some(command_id));
        assert_eq!(error.retry_class(), RetryClass::Never);
    }

    #[test]
    fn recovery_entry_commit_uncertainty_disables_retry() {
        let daemon_instance_id = DaemonInstanceId::from_u128(7);
        let error = StoreError::RecoveryEntryCommitOutcomeUnknown { daemon_instance_id };
        let ipc = error.to_ipc_error();
        assert_eq!(ipc.code, ErrorCode::OutcomeUnknown);
        assert_eq!(ipc.retry_class, RetryClass::Never);
        assert_eq!(ipc.reason_code, None);
        assert_eq!(ipc.command_id, None);
        assert!(ipc.message.contains(&daemon_instance_id.to_string()));
    }

    #[test]
    fn recovery_completion_commit_uncertainty_disables_retry() {
        let started_event_id = Uuid::from_u128(9);
        let ready_event_id = Uuid::from_u128(10);
        let ipc = StoreError::RecoveryCompletionCommitOutcomeUnknown {
            started_event_id,
            ready_event_id,
        }
        .to_ipc_error();
        assert_eq!(ipc.code, ErrorCode::OutcomeUnknown);
        assert_eq!(ipc.retry_class, RetryClass::Never);
        assert_eq!(ipc.reason_code, None);
        assert_eq!(ipc.command_id, None);
        assert!(ipc.message.contains(&started_event_id.to_string()));
        assert!(ipc.message.contains(&ready_event_id.to_string()));
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle F017/F018/F003/F011 : sessions d'import de secrets sans
//! octets sensibles, chaîne d'évaluations d'autorisation, rapports de reprise, reprise
//! d'invocations récupérées, compaction et comparaison de contexte, consultation d'opérations,
//! vue d'ensemble, découverte de terminaux et gestion des processus.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AgentId, AuthorityGeneration, CommandId, DaemonEpoch, DaemonMode,
    InvocationId, ManifestId, MissionId, ProcessId, ProcessRunUuid, ProjectId, ReceiptId,
    RequestId, RestoreId, Revision, RunId, SessionId, Sha256Digest, TerminalId, TimestampMs,
    WorktreeId,
};
use unleash_protocol::{CommandReceipt, ReasonCode};

use crate::automations::{
    ReceiptCommandMeta, check_lineage_and_idempotency_tx, compute_idempotent_command_digest,
    contract_err, record_event_and_receipt, require_live_object_tx, require_non_empty, rev_to_i64,
    u64_to_i64,
};
use crate::commands::{
    AggregateKind, ensure_command_write_mode, ensure_scope_not_frozen_tx, read_daemon_state_conn,
    read_daemon_state_tx,
};
use crate::config::{StoreConfig, WriteCriticality};
use crate::error::StoreError;
use crate::store::{SnapshotProjection, UnleashStore};

const DEFAULT_LIST_LIMIT: u32 = 50;
const MAX_LIST_LIMIT: u32 = 200;

/// Type de client initiant une session d'import de secret hors `WebView`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretImportClientKind {
    /// Fenêtre native Rust de la GUI (hors `WebView`).
    GuiNative,
    /// Client TUI local.
    Tui,
    /// Client CLI local.
    Cli,
}

impl SecretImportClientKind {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::GuiNative => "gui_native",
            Self::Tui => "tui",
            Self::Cli => "cli",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "gui_native" => Ok(Self::GuiNative),
            "tui" => Ok(Self::Tui),
            "cli" => Ok(Self::Cli),
            other => Err(StoreError::InvariantViolation(format!(
                "client_kind secret_import_sessions inconnu : '{other}'"
            ))),
        }
    }
}

/// État d'une session d'import de secret (`secret_import_sessions.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretImportSessionState {
    /// Session ouverte en attente de démarrage de saisie.
    Pending,
    /// En attente de saisie sécurisée par le client autorisé.
    AwaitingInput,
    /// Import terminé et lié à `secret_ref_id`.
    Completed,
    /// Session annulée.
    Cancelled,
    /// Session expirée.
    Expired,
    /// Import échoué.
    Failed,
}

impl SecretImportSessionState {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::AwaitingInput => "awaiting_input",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Failed => "failed",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "awaiting_input" => Ok(Self::AwaitingInput),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            "expired" => Ok(Self::Expired),
            "failed" => Ok(Self::Failed),
            other => Err(StoreError::InvariantViolation(format!(
                "état secret_import_sessions inconnu : '{other}'"
            ))),
        }
    }
}

/// État d'une évaluation d'autorisation (`authorization_evaluations.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizationEvaluationState {
    /// Évaluation en cours.
    Authorizing,
    /// Action autorisée.
    Authorized,
    /// Approbation humaine requise.
    ApprovalRequired,
    /// Action refusée.
    Denied,
    /// Échec transitoire réessayable après délai.
    Retryable,
}

impl AuthorizationEvaluationState {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Authorizing => "authorizing",
            Self::Authorized => "authorized",
            Self::ApprovalRequired => "approval_required",
            Self::Denied => "denied",
            Self::Retryable => "retryable",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "authorizing" => Ok(Self::Authorizing),
            "authorized" => Ok(Self::Authorized),
            "approval_required" => Ok(Self::ApprovalRequired),
            "denied" => Ok(Self::Denied),
            "retryable" => Ok(Self::Retryable),
            other => Err(StoreError::InvariantViolation(format!(
                "état authorization_evaluations inconnu : '{other}'"
            ))),
        }
    }
}

/// État d'un rapport de reprise (`recovery_reports.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryReportState {
    /// Reprise en cours.
    InProgress,
    /// Reprise terminée en mode dégradé.
    Degraded,
    /// Reprise bloquée en attente d'intervention.
    Blocked,
    /// Plan de reprise exécuté.
    Completed,
}

impl RecoveryReportState {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::Degraded => "degraded",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "in_progress" => Ok(Self::InProgress),
            "degraded" => Ok(Self::Degraded),
            "blocked" => Ok(Self::Blocked),
            "completed" => Ok(Self::Completed),
            other => Err(StoreError::InvariantViolation(format!(
                "état recovery_reports inconnu : '{other}'"
            ))),
        }
    }
}

/// Couverture d'inventaire d'un rapport de reprise (`recovery_reports.inventory_coverage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryInventoryCoverage {
    /// Inventaire complet.
    Complete,
    /// Inventaire partiel.
    Partial,
    /// Couverture inconnue (gel global requis).
    Unknown,
}

impl RecoveryInventoryCoverage {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unknown => "unknown",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "complete" => Ok(Self::Complete),
            "partial" => Ok(Self::Partial),
            "unknown" => Ok(Self::Unknown),
            other => Err(StoreError::InvariantViolation(format!(
                "inventory_coverage inconnu : '{other}'"
            ))),
        }
    }
}

/// Relation généalogique entre deux manifestes de contexte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextAncestryRelation {
    /// Même identifiant de manifeste.
    Identical,
    /// Le manifeste de gauche est un ancêtre strict du manifeste de droite.
    LeftAncestorOfRight,
    /// Le manifeste de droite est un ancêtre strict du manifeste de gauche.
    RightAncestorOfLeft,
    /// Même session mais branches divergentes.
    Divergent,
    /// Manifestes appartenant à deux sessions distinctes.
    DifferentSessions,
}

/// Statut de lignée d'une opération consultée par `GetOperation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationLineageStatus {
    /// L'opération appartient à la lignée d'autorité active.
    Current,
    /// L'opération provient d'une lignée d'autorité antérieure.
    Historical,
}

/// Clé de recherche d'une opération dans `command_receipts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OperationLookupKey {
    /// Recherche par `receipt_id`.
    ReceiptId {
        /// Identifiant de reçu recherché.
        receipt_id: ReceiptId,
    },
    /// Recherche par clé primaire d'idempotence `(actor_id, command_id)`.
    ActorCommand {
        /// Acteur émetteur.
        actor_id: ActorId,
        /// Identifiant de commande.
        command_id: CommandId,
    },
    /// Recherche par `request_id`.
    RequestId {
        /// Identifiant de requête recherché.
        request_id: RequestId,
    },
}

/// Requête `BeginSecretImport` (métadonnées uniquement, aucun octet secret toléré).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeginSecretImportRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Identifiant unique de la session d'import.
    pub import_session_id: String,
    /// Espace de noms logique du secret.
    pub namespace: String,
    /// Usage déclaré (`api_key`, `oauth`, etc.).
    pub purpose: String,
    /// Catégorie du secret.
    pub secret_kind: String,
    /// Type de cible métier.
    pub target_kind: String,
    /// Identifiant de la cible métier.
    pub target_id: String,
    /// Type de portée (`user` ou `project`).
    pub scope_kind: String,
    /// Identifiant de portée.
    pub scope_id: String,
    /// Client autorisé à conduire la saisie.
    pub client_kind: SecretImportClientKind,
    /// Durée de validité de la session en millisecondes (`> 0`).
    pub ttl_ms: u64,
}

/// Requête `CompleteSecretImport` liant un `secret_ref_id` opaque sans valeur secrète.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteSecretImportRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Session d'import ciblée.
    pub import_session_id: String,
    /// Révision attendue pour concurrence optimiste.
    pub expected_revision: Revision,
    /// Référence opaque déjà persistée et `active` dans `secret_references`.
    pub secret_ref_id: String,
}

/// Requête d'enregistrement d'une évaluation dans `authorization_evaluations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAuthorizationEvaluationRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Identifiant unique de l'évaluation.
    pub authorization_evaluation_id: String,
    /// Action broker évaluée.
    pub action_id: ActionId,
    /// Évaluation prédécesseur éventuelle (non auto-référentielle, même action, racine unique).
    pub predecessor_id: Option<String>,
    /// Empreinte canonique de l'intention évaluée.
    pub intent_digest: Sha256Digest,
    /// État produit par l'évaluation.
    pub state: AuthorizationEvaluationState,
    /// Décision ou motif résumé éventuel.
    pub outcome: Option<String>,
    /// Délai minimal de réessai éventuel (ms UTC).
    pub backoff_until_ms: Option<TimestampMs>,
}

/// Requête d'enregistrement ou de mise à jour d'un rapport dans `recovery_reports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordRecoveryReportRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Identifiant du rapport de reprise.
    pub recovery_id: String,
    /// `None` pour création, `Some(rev)` pour mise à jour optimiste.
    pub expected_revision: Option<Revision>,
    /// Restauration associée éventuelle dans `restore_imports`.
    pub restore_id: Option<RestoreId>,
    /// État du rapport de reprise.
    pub state: RecoveryReportState,
    /// Couverture d'inventaire observée.
    pub inventory_coverage: RecoveryInventoryCoverage,
    /// Nombre d'éléments restant non résolus.
    pub unresolved_count: u64,
    /// Items classifiés JSON.
    pub items: Value,
    /// Portées encore gelées.
    pub frozen_scopes: Vec<String>,
    /// Portées prêtes.
    pub ready_scopes: Vec<String>,
    /// Référence éventuelle de capsule de restauration.
    pub capsule_ref: Option<String>,
    /// Objet CAS optionnel dans `object_records`.
    pub content_hash: Option<Sha256Digest>,
    /// Horodatage de début de reprise.
    pub started_at_ms: TimestampMs,
    /// Horodatage de fin éventuel (`>= started_at_ms`).
    pub completed_at_ms: Option<TimestampMs>,
}

/// Requête `ResumeRecoveredInvocation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeRecoveredInvocationRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Invocation récupérable (`waiting_durable` ou `reconciling`).
    pub invocation_id: InvocationId,
    /// Révision attendue de `invocations`.
    pub expected_revision: Revision,
    /// Motif de reprise.
    pub reason: String,
}

/// Requête `RequestContextCompaction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestContextCompactionRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Session ouverte ciblée.
    pub session_id: SessionId,
    /// Révision attendue de `sessions`.
    pub expected_session_revision: Revision,
    /// Identifiant du nouveau manifeste enfant dans `context_manifests`.
    pub new_manifest_id: ManifestId,
    /// Empreinte `live` dans `object_records` du contexte compacté.
    pub content_hash: Sha256Digest,
    /// Version de schéma du manifeste (`>= 1`).
    pub schema_version: u32,
    /// Motif de compaction.
    pub reason: String,
}

/// Requête `StopProcess` avec vérification d'incarnation complète et révision optimiste.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopProcessRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Identifiant logique du processus supervisé.
    pub process_id: ProcessId,
    /// Identité d'incarnation complète (jamais le PID seul).
    pub process_run_uuid: ProcessRunUuid,
    /// Révision optimiste attendue de l'action propriétaire (`actions.revision`).
    pub expected_revision: Revision,
    /// Motif explicite de la demande d'arrêt.
    pub reason: String,
}

/// Filtres de lecture `ListInvocations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListInvocationsQuery {
    /// Filtre optionnel par projet de l'agent.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par agent.
    pub agent_id: Option<AgentId>,
    /// Filtre optionnel par run.
    pub run_id: Option<RunId>,
    /// Filtre optionnel par état d'invocation.
    pub state: Option<String>,
    /// Borne maximale (`1..=200`, défaut `50`).
    pub limit: Option<u32>,
}

/// Requête de lecture `GetOperation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetOperationQuery {
    /// Clé de recherche dans `command_receipts`.
    pub lookup: OperationLookupKey,
}

/// Filtres de lecture `DiscoverTerminals`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverTerminalsQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par mission.
    pub mission_id: Option<MissionId>,
    /// Filtre optionnel par `purpose_key`.
    pub purpose_key: Option<String>,
    /// Ne renvoyer que les terminaux dans un état réutilisable (`preparing`/`ready`/`busy`/`detached`).
    pub reusable_only: bool,
    /// Borne maximale (`1..=200`, défaut `50`).
    pub limit: Option<u32>,
}

/// Filtres de lecture `ListProcesses`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListProcessesQuery {
    /// Filtre optionnel par état (`prepared`, `live`, `exited`, etc.).
    pub state: Option<String>,
    /// Filtre optionnel par lignée d'autorité.
    pub authority_generation: Option<AuthorityGeneration>,
    /// Filtre optionnel par worktree.
    pub worktree_id: Option<WorktreeId>,
    /// Filtre optionnel par action propriétaire.
    pub action_id: Option<ActionId>,
    /// Borne maximale (`1..=200`, défaut `50`).
    pub limit: Option<u32>,
}

/// Projection d'une session d'import de secret (`secret_import_sessions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretImportSessionRecord {
    /// Identifiant de la session.
    pub import_session_id: String,
    /// Espace de noms.
    pub namespace: String,
    /// Usage déclaré.
    pub purpose: String,
    /// Nature du secret.
    pub secret_kind: String,
    /// Type de cible.
    pub target_kind: String,
    /// Identifiant de cible.
    pub target_id: String,
    /// Type de portée.
    pub scope_kind: String,
    /// Identifiant de portée.
    pub scope_id: String,
    /// Type de client autorisé.
    pub client_kind: SecretImportClientKind,
    /// Référence opaque attachée à la clôture (aucune valeur secrète).
    pub secret_ref_id: Option<String>,
    /// État courant.
    pub state: SecretImportSessionState,
    /// Code d'échec éventuel.
    pub failure_reason_code: Option<String>,
    /// Échéance d'expiration.
    pub expires_at_ms: TimestampMs,
    /// Acteur demandeur.
    pub requested_by_actor: String,
    /// Reçu causal d'ouverture.
    pub command_receipt_id: ReceiptId,
    /// Révision courante.
    pub revision: Revision,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour.
    pub updated_at_ms: TimestampMs,
}

/// Résultat de `BeginSecretImport` ou `CompleteSecretImport`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretImportSessionCommit {
    /// Session persistée.
    pub session: SecretImportSessionRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'une évaluation d'autorisation (`authorization_evaluations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizationEvaluationRecord {
    /// Identifiant de l'évaluation.
    pub authorization_evaluation_id: String,
    /// Action évaluée.
    pub action_id: ActionId,
    /// Évaluation précédente dans la chaîne linéaire.
    pub predecessor_id: Option<String>,
    /// Lignée d'autorité.
    pub authority_generation: AuthorityGeneration,
    /// Empreinte de l'intention.
    pub intent_digest: Sha256Digest,
    /// État d'évaluation.
    pub state: AuthorizationEvaluationState,
    /// Résultat résumé éventuel.
    pub outcome: Option<String>,
    /// Échéance de backoff éventuelle.
    pub backoff_until_ms: Option<TimestampMs>,
    /// Révision dans la chaîne d'évaluations.
    pub revision: Revision,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

/// Résultat de `record_authorization_evaluation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizationEvaluationCommit {
    /// Évaluation persistée.
    pub evaluation: AuthorizationEvaluationRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'un rapport durable de reprise (`recovery_reports`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryReportRecord {
    /// Identifiant du rapport.
    pub recovery_id: String,
    /// Lignée d'autorité.
    pub authority_generation: AuthorityGeneration,
    /// Époque daemon.
    pub daemon_epoch: DaemonEpoch,
    /// Restauration associée éventuelle.
    pub restore_id: Option<RestoreId>,
    /// État du rapport.
    pub state: RecoveryReportState,
    /// Couverture d'inventaire.
    pub inventory_coverage: RecoveryInventoryCoverage,
    /// Nombre d'éléments non résolus.
    pub unresolved_count: u64,
    /// Items classifiés JSON.
    pub items: Value,
    /// Portées gelées.
    pub frozen_scopes: Vec<String>,
    /// Portées prêtes.
    pub ready_scopes: Vec<String>,
    /// Référence de capsule éventuelle.
    pub capsule_ref: Option<String>,
    /// Objet CAS éventuel.
    pub content_hash: Option<Sha256Digest>,
    /// Révision du rapport.
    pub revision: Revision,
    /// Horodatage de début.
    pub started_at_ms: TimestampMs,
    /// Horodatage de fin éventuel.
    pub completed_at_ms: Option<TimestampMs>,
    /// Horodatage de mise à jour.
    pub updated_at_ms: TimestampMs,
}

/// Résultat de `record_recovery_report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryReportCommit {
    /// Rapport persisté.
    pub report: RecoveryReportRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Résultat de `ResumeRecoveredInvocation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveredInvocationCommit {
    /// Identifiant de l'invocation reprise.
    pub invocation_id: InvocationId,
    /// Nouvel état (`queued`).
    pub state: String,
    /// Nouvelle révision de l'invocation.
    pub revision: Revision,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'un manifeste de contexte (`context_manifests`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextManifestRecord {
    /// Identifiant du manifeste.
    pub manifest_id: ManifestId,
    /// Session propriétaire.
    pub session_id: SessionId,
    /// Manifeste parent éventuel.
    pub parent_manifest_id: Option<ManifestId>,
    /// Révision de session de base.
    pub base_session_revision: Revision,
    /// Empreinte CAS du contenu.
    pub content_hash: Sha256Digest,
    /// Version de schéma.
    pub schema_version: u32,
    /// Taille en octets enregistrée dans `object_records` (si présente).
    pub byte_length: Option<u64>,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

/// Résultat de `RequestContextCompaction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextCompactionCommit {
    /// Nouveau manifeste compacté.
    pub manifest: ContextManifestRecord,
    /// Nouvelle révision de la session.
    pub session_revision: Revision,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Rapport de comparaison de deux manifestes de contexte (`CompareContexts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextComparisonReport {
    /// Manifeste gauche.
    pub left: ContextManifestRecord,
    /// Manifeste droit.
    pub right: ContextManifestRecord,
    /// Vrai si les deux manifestes appartiennent à la même session.
    pub same_session: bool,
    /// Vrai si `left` est un ancêtre strict de `right`.
    pub left_is_ancestor_of_right: bool,
    /// Vrai si les empreintes `content_hash` sont identiques.
    pub same_content: bool,
    /// Relation généalogique exacte.
    pub ancestry: ContextAncestryRelation,
    /// Plus proche ancêtre commun éventuel.
    pub common_ancestor_id: Option<ManifestId>,
    /// Écart de taille (`right.byte_length - left.byte_length`) si connu.
    pub byte_length_delta: Option<i64>,
}

/// Projection du manifeste complet d'une invocation (`GetInvocationManifest`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvocationManifestRecord {
    /// Identifiant de l'invocation.
    pub invocation_id: InvocationId,
    /// Agent propriétaire.
    pub agent_id: AgentId,
    /// Session engagée.
    pub session_id: SessionId,
    /// État courant de l'invocation.
    pub state: String,
    /// Empreinte du bundle effectif engagé.
    pub effective_bundle_hash: Sha256Digest,
    /// Version de rôle du bundle.
    pub role_version_id: String,
    /// Version de workflow du bundle éventuelle.
    pub workflow_version_id: Option<String>,
    /// Profil modèle demandé par le bundle.
    pub requested_model_profile_version_id: String,
    /// Empreinte de la politique modèle autorisée.
    pub allowed_model_policy_hash: Sha256Digest,
    /// Identifiant et révision de scope du bundle.
    pub scope_id: String,
    /// Révision du scope engagé.
    pub scope_revision: Revision,
    /// Manifeste de contexte rattaché à l'invocation.
    pub context_manifest: ContextManifestRecord,
    /// Nombre de manifestes d'appels modèle liés à cette invocation.
    pub model_call_manifest_count: u64,
}

/// Résumé d'invocation renvoyé par `ListInvocations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvocationSummaryRecord {
    /// Identifiant de l'invocation.
    pub invocation_id: InvocationId,
    /// Agent propriétaire.
    pub agent_id: AgentId,
    /// Session associée.
    pub session_id: SessionId,
    /// Projet éventuel de l'agent.
    pub project_id: Option<ProjectId>,
    /// Run éventuel.
    pub run_id: Option<RunId>,
    /// État courant.
    pub state: String,
    /// Motif d'attente durable éventuel.
    pub wait_reason: Option<String>,
    /// Classe d'admission éventuelle.
    pub admission_class: Option<String>,
    /// Révision courante.
    pub revision: Revision,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

/// État d'une opération consultée par `GetOperation` (`command_receipts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationStatusRecord {
    /// Identifiant du reçu.
    pub receipt_id: ReceiptId,
    /// Identifiant de commande.
    pub command_id: CommandId,
    /// Identifiant de requête.
    pub request_id: RequestId,
    /// Acteur émetteur.
    pub actor_id: ActorId,
    /// Lignée d'autorité d'origine.
    pub authority_generation: AuthorityGeneration,
    /// Statut vis-à-vis de la lignée active (`current` ou `historical`).
    pub lineage_status: OperationLineageStatus,
    /// Nom de la commande.
    pub command_type: String,
    /// Agrégat ciblé.
    pub aggregate_id: String,
    /// État du reçu (`accepted`, `completed`, `blocked`, `rejected`).
    pub state: String,
    /// État de rétention de la réponse (`full` ou `tombstone`).
    pub response_state: String,
    /// Première séquence d'événement liée éventuellement.
    pub first_event_seq: Option<u64>,
    /// Dernière séquence d'événement liée éventuellement.
    pub last_event_seq: Option<u64>,
    /// Horodatage de commit.
    pub committed_at_ms: TimestampMs,
    /// Reçu complet si encore dans la fenêtre de rétention (`full`).
    pub receipt: Option<CommandReceipt>,
}

/// Synthèse du pool d'exécution dans `GetOverview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewExecutionPoolSummary {
    /// Limite demandée.
    pub requested_limit: u32,
    /// Limite effective.
    pub effective_limit: u32,
    /// Plafond absolu (50).
    pub hard_limit: u32,
    /// Indique si les admissions sont gelées.
    pub admissions_frozen: bool,
    /// Nombre de réservations actives (`held` ou `reconciling`).
    pub active_reservations_count: u64,
}

/// Synthèse de reprise dans `GetOverview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewRecoverySummary {
    /// Nombre de scopes actuellement gelés dans la portée demandée.
    pub frozen_scopes_count: u64,
    /// Vrai si un gel global de restauration est actif.
    pub global_freeze_active: bool,
    /// Nombre d'actions en état `outcome_unknown`.
    pub unresolved_actions_count: u64,
    /// Identifiant du dernier rapport de reprise persisté.
    pub latest_recovery_id: Option<String>,
    /// État du dernier rapport de reprise.
    pub latest_recovery_state: Option<RecoveryReportState>,
}

/// Agrégat global ou par projet renvoyé par `GetOverview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewRecord {
    /// Projet filtré éventuel (`None` pour vue globale).
    pub project_id: Option<ProjectId>,
    /// Mode courant du daemon.
    pub daemon_mode: DaemonMode,
    /// Lignée d'autorité active.
    pub authority_generation: AuthorityGeneration,
    /// Époque active du daemon.
    pub daemon_epoch: DaemonEpoch,
    /// Nombre total de projets dans la portée.
    pub projects_total: u64,
    /// Nombre de projets actifs.
    pub projects_active: u64,
    /// Nombre total de missions.
    pub missions_total: u64,
    /// Nombre de missions actives.
    pub missions_active: u64,
    /// Nombre de missions bloquées.
    pub missions_blocked: u64,
    /// Nombre total de runs.
    pub runs_total: u64,
    /// Nombre de runs `running`.
    pub runs_running: u64,
    /// Nombre de runs `paused`.
    pub runs_paused: u64,
    /// Nombre de runs `blocked`.
    pub runs_blocked: u64,
    /// Nombre d'alertes actives.
    pub alerts_active: u64,
    /// Nombre d'alertes bloquantes actives.
    pub alerts_blocking: u64,
    /// Capacité du pool d'exécution si initialisé.
    pub execution_pool: Option<OverviewExecutionPoolSummary>,
    /// État de reprise et gels.
    pub recovery: OverviewRecoverySummary,
}

/// Entrée découverte en lecture seule par `DiscoverTerminals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalDiscoveryRecord {
    /// Identifiant du terminal.
    pub terminal_id: TerminalId,
    /// Processus supervisé rattaché.
    pub process_id: ProcessId,
    /// Identité d'incarnation du processus.
    pub process_run_uuid: ProcessRunUuid,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Mission associée.
    pub mission_id: MissionId,
    /// Clé d'usage (`purpose_key`).
    pub purpose_key: String,
    /// État du terminal (`terminal_sessions.state`).
    pub terminal_state: String,
    /// État du processus (`processes.state`).
    pub process_state: String,
    /// Identifiant du bail courant.
    pub lease_id: String,
    /// État du bail courant.
    pub lease_state: String,
    /// Révision du contrôle courant.
    pub control_revision: Revision,
    /// Dimensions PTY (lignes).
    pub rows: u16,
    /// Dimensions PTY (colonnes).
    pub cols: u16,
}

/// Projection d'un processus supervisé (`processes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessRecord {
    /// Identifiant logique du processus.
    pub process_id: ProcessId,
    /// Action propriétaire dans `actions`.
    pub action_id: ActionId,
    /// Révision courante de l'action propriétaire (`actions.revision`).
    pub action_revision: Revision,
    /// Identité d'incarnation complète.
    pub process_run_uuid: ProcessRunUuid,
    /// Lignée d'autorité.
    pub authority_generation: AuthorityGeneration,
    /// Hôte d'exécution éventuel.
    pub host_id: Option<String>,
    /// PID observé éventuel.
    pub pid: Option<u32>,
    /// PGID observé éventuel.
    pub pgid: Option<u32>,
    /// Identité de boot observée.
    pub boot_identity: Option<String>,
    /// Identité de démarrage observée.
    pub start_identity: Option<String>,
    /// Backend d'identification OS.
    pub identity_backend: String,
    /// UID propriétaire.
    pub owner_uid: u32,
    /// Référence du répertoire courant.
    pub cwd_ref: String,
    /// Worktree associé éventuel.
    pub worktree_id: Option<WorktreeId>,
    /// État observé (`prepared`, `live`, `exited`, `lost`, `suspect`, `identity_mismatch`, `unknown`).
    pub state: String,
    /// Dernier horodatage d'observation.
    pub last_observed_at_ms: TimestampMs,
    /// Code de sortie observé éventuel.
    pub exit_code: Option<i32>,
    /// Signal de sortie observé éventuel.
    pub exit_signal: Option<i32>,
}

/// Résultat de `StopProcess`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopProcessCommit {
    /// Processus ciblé (état conservé tant que la sortie OS n'est pas observée).
    pub process: ProcessRecord,
    /// État de l'action propriétaire après demande d'arrêt (`cancel_requested` si en vol).
    pub action_state: String,
    /// Nouvelle révision de l'action propriétaire.
    pub action_revision: Revision,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Observation OS retournée par `unleash-process-host` après `HostRequest::Stop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessStopObservationInput {
    /// Identifiant logique du processus supervisé.
    pub process_id: ProcessId,
    /// Identifiant d'incarnation du lancement du processus.
    pub process_run_uuid: ProcessRunUuid,
    /// Projet propriétaire du processus.
    pub project_id: ProjectId,
    /// Code de sortie normal de l'enfant direct si récolté.
    pub direct_exit_code: Option<i32>,
    /// Signal POSIX ayant terminé l'enfant direct si récolté.
    pub direct_exit_signal: Option<i32>,
    /// Vrai si la récolte OS de l'enfant direct a été observée.
    pub direct_exit_observed: bool,
    /// Vrai si l'envoi du signal au groupe `pgid` a été effectué sous ancrage.
    pub group_signaled: bool,
    /// PIDs survivants observés dans le PGID après le signal.
    pub remaining_group_pids: Vec<u32>,
    /// Descendants détachés (hors PGID ou inobservables dans le groupe).
    pub detached_or_unknown_descendants: Vec<u32>,
    /// Vrai uniquement si l'enfant direct est récolté sans survivant ni détaché connu.
    pub confirmed_group_clear: bool,
    /// Note explicite produite par l'hôte de processus.
    pub observation_note: String,
}

/// Résultat persisté d'une observation d'arrêt de processus (`A06-214`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessStopObservationCommit {
    /// Enregistrement `processes` mis à jour.
    pub process: ProcessRecord,
    /// Curseur de l'événement `ProcessStopObserved` engagé.
    pub event_cursor: unleash_protocol::EventCursor,
    /// Vrai si une alerte d'arrêt partiel ou descendant détaché a été émise.
    pub partial_alert_recorded: bool,
}

impl UnleashStore {
    /// Ouvre une session d'import de secret hors `WebView` (`BeginSecretImport`)
    /// sans jamais persister d'octets secrets.
    ///
    /// # Errors
    /// Refuse une lignée obsolète, les champs vides, `ttl_ms == 0`, une portée gelée,
    /// un conflit d'idempotence ou `read_only_recovery`.
    pub fn begin_secret_import(
        &self,
        req: BeginSecretImportRequest,
    ) -> Result<SecretImportSessionCommit, StoreError> {
        require_non_empty(&req.import_session_id, "import_session_id")?;
        require_non_empty(&req.namespace, "namespace")?;
        require_non_empty(&req.purpose, "purpose")?;
        require_non_empty(&req.secret_kind, "secret_kind")?;
        require_non_empty(&req.target_kind, "target_kind")?;
        require_non_empty(&req.target_id, "target_id")?;
        require_non_empty(&req.scope_kind, "scope_kind")?;
        require_non_empty(&req.scope_id, "scope_id")?;
        if req.ttl_ms == 0 {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "ttl_ms doit être strictement positif".to_owned(),
            });
        }
        let ttl_i64 = u64_to_i64(req.ttl_ms, "ttl_ms")?;
        let digest =
            compute_idempotent_command_digest("BeginSecretImport", req.authority_generation, &req)?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if let Some(receipt) = check_lineage_and_idempotency_tx(
                tx,
                &daemon,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                digest,
            )? {
                let session = read_secret_import_session_conn(tx, &req.import_session_id)?;
                return Ok(SecretImportSessionCommit {
                    session,
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            let scope_project = if req.scope_kind == "project" {
                req.scope_id.parse::<ProjectId>().ok()
            } else {
                None
            };
            ensure_scope_not_frozen_tx(tx, scope_project, Some(&req.scope_id), None)?;
            let expires_at_ms = now.as_i64().saturating_add(ttl_i64);
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "BeginSecretImport",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::SecretImportSession,
                    aggregate_id: &req.import_session_id,
                    new_revision: Revision::new(1),
                    project_id: scope_project,
                    event_type: "SecretImportSessionStarted",
                    payload: json!({
                        "import_session_id": req.import_session_id,
                        "namespace": req.namespace,
                        "target_kind": req.target_kind,
                        "target_id": req.target_id,
                        "client_kind": req.client_kind.as_str(),
                        "expires_at_ms": expires_at_ms,
                    }),
                    result_ref: Some(format!("secret-import-session:{}", req.import_session_id)),
                },
            )?;
            tx.execute(
                "INSERT INTO secret_import_sessions
                 (import_session_id, namespace, purpose, secret_kind, target_kind, target_id,
                  scope_kind, scope_id, client_kind, secret_ref_id, state, failure_reason_code,
                  expires_at_ms, requested_by_actor, command_receipt_id, revision,
                  created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, 'pending', NULL, ?10, ?11, ?12, 1, ?13, ?13)",
                params![
                    req.import_session_id,
                    req.namespace,
                    req.purpose,
                    req.secret_kind,
                    req.target_kind,
                    req.target_id,
                    req.scope_kind,
                    req.scope_id,
                    req.client_kind.as_str(),
                    expires_at_ms,
                    req.actor_id.as_str(),
                    receipt.receipt_id.to_string(),
                    now.as_i64(),
                ],
            )?;
            let session = read_secret_import_session_conn(tx, &req.import_session_id)?;
            Ok(SecretImportSessionCommit {
                session,
                receipt,
                replayed: false,
            })
        })
    }

    /// Clôture une session d'import de secret (`CompleteSecretImport`) en la liant à un
    /// `secret_ref_id` opaque `active` et strictement concordant dans `secret_references`.
    ///
    /// # Errors
    /// Refuse une lignée obsolète, une session absente, expirée (`now >= expires_at_ms`),
    /// déjà close, une portée gelée, une révision obsolète ou un `secret_ref_id` absent,
    /// non `active` ou divergent sur l'un quelconque des 7 champs de portée/cible.
    pub fn complete_secret_import(
        &self,
        req: CompleteSecretImportRequest,
    ) -> Result<SecretImportSessionCommit, StoreError> {
        require_non_empty(&req.import_session_id, "import_session_id")?;
        require_non_empty(&req.secret_ref_id, "secret_ref_id")?;
        let digest = compute_idempotent_command_digest(
            "CompleteSecretImport",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if let Some(receipt) = check_lineage_and_idempotency_tx(
                tx,
                &daemon,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                digest,
            )? {
                let session = read_secret_import_session_conn(tx, &req.import_session_id)?;
                return Ok(SecretImportSessionCommit {
                    session,
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            let current = read_secret_import_session_conn(tx, &req.import_session_id)?;
            let scope_project = if current.scope_kind == "project" {
                current.scope_id.parse::<ProjectId>().ok()
            } else {
                None
            };
            ensure_scope_not_frozen_tx(tx, scope_project, Some(&current.scope_id), None)?;
            verify_secret_ref_matches_session_tx(
                tx,
                now,
                &current,
                req.expected_revision,
                req.command_id,
                &req.secret_ref_id,
            )?;
            let new_rev = current.revision.next();
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "CompleteSecretImport",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::SecretImportSession,
                    aggregate_id: &req.import_session_id,
                    new_revision: new_rev,
                    project_id: scope_project,
                    event_type: "SecretImportSessionCompleted",
                    payload: json!({
                        "import_session_id": req.import_session_id,
                        "secret_ref_id": req.secret_ref_id,
                    }),
                    result_ref: Some(format!("secret-import-session:{}", req.import_session_id)),
                },
            )?;
            tx.execute(
                "UPDATE secret_import_sessions
                 SET secret_ref_id = ?1, state = 'completed', revision = ?2, updated_at_ms = ?3
                 WHERE import_session_id = ?4",
                params![
                    req.secret_ref_id,
                    rev_to_i64(new_rev)?,
                    now.as_i64(),
                    req.import_session_id,
                ],
            )?;
            let session = read_secret_import_session_conn(tx, &req.import_session_id)?;
            Ok(SecretImportSessionCommit {
                session,
                receipt,
                replayed: false,
            })
        })
    }

    /// Enregistre une évaluation d'autorisation dans la chaîne linéaire `authorization_evaluations`.
    ///
    /// # Errors
    /// Refuse une lignée obsolète, une chaîne auto-référentielle, une seconde racine
    /// (`predecessor_id: None` alors qu'une évaluation existe déjà pour `action_id`), un
    /// prédécesseur absent ou lié à une autre action, un successeur déjà présent ou une action absente.
    pub fn record_authorization_evaluation(
        &self,
        req: RecordAuthorizationEvaluationRequest,
    ) -> Result<AuthorizationEvaluationCommit, StoreError> {
        require_non_empty(
            &req.authorization_evaluation_id,
            "authorization_evaluation_id",
        )?;
        if req.predecessor_id.as_deref() == Some(req.authorization_evaluation_id.as_str()) {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "predecessor_id ne peut pas référencer authorization_evaluation_id"
                    .to_owned(),
            });
        }
        let digest = compute_idempotent_command_digest(
            "RecordAuthorizationEvaluation",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if let Some(receipt) = check_lineage_and_idempotency_tx(
                tx,
                &daemon,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                digest,
            )? {
                let evaluation =
                    read_authorization_evaluation_conn(tx, &req.authorization_evaluation_id)?;
                return Ok(AuthorizationEvaluationCommit {
                    evaluation,
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            let action_str = req.action_id.to_string();
            let (next_rev, project_id) =
                resolve_auth_eval_revision_tx(tx, &action_str, req.predecessor_id.as_deref())?;
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "RecordAuthorizationEvaluation",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::Action,
                    aggregate_id: &action_str,
                    new_revision: next_rev,
                    project_id,
                    event_type: "AuthorizationEvaluationRecorded",
                    payload: json!({
                        "authorization_evaluation_id": req.authorization_evaluation_id,
                        "action_id": action_str,
                        "predecessor_id": req.predecessor_id,
                        "state": req.state.as_str(),
                    }),
                    result_ref: Some(format!(
                        "authorization-evaluation:{}",
                        req.authorization_evaluation_id
                    )),
                },
            )?;
            tx.execute(
                "INSERT INTO authorization_evaluations
                 (authorization_evaluation_id, action_id, predecessor_id, authority_generation,
                  intent_digest, state, outcome, backoff_until_ms, revision, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    req.authorization_evaluation_id,
                    action_str,
                    req.predecessor_id,
                    daemon.authority_generation.to_string(),
                    req.intent_digest.as_prefixed_str(),
                    req.state.as_str(),
                    req.outcome,
                    req.backoff_until_ms.map(|ts| ts.as_i64()),
                    rev_to_i64(next_rev)?,
                    now.as_i64(),
                ],
            )?;
            let evaluation =
                read_authorization_evaluation_conn(tx, &req.authorization_evaluation_id)?;
            Ok(AuthorizationEvaluationCommit {
                evaluation,
                receipt,
                replayed: false,
            })
        })
    }

    /// Enregistre ou met à jour durablement un rapport de reprise dans `recovery_reports`.
    ///
    /// # Errors
    /// Refuse une lignée obsolète, `completed_at_ms < started_at_ms`, un objet `content_hash`
    /// non `live`, une révision obsolète ou un daemon arrêté (`stopped`).
    pub fn record_recovery_report(
        &self,
        req: RecordRecoveryReportRequest,
    ) -> Result<RecoveryReportCommit, StoreError> {
        require_non_empty(&req.recovery_id, "recovery_id")?;
        if let Some(completed) = req.completed_at_ms
            && completed.as_i64() < req.started_at_ms.as_i64()
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "completed_at_ms ne peut précéder started_at_ms".to_owned(),
            });
        }
        let digest = compute_idempotent_command_digest(
            "RecordRecoveryReport",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if let Some(receipt) = check_lineage_and_idempotency_tx(
                tx,
                &daemon,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                digest,
            )? {
                let report = read_recovery_report_conn(tx, &req.recovery_id)?;
                return Ok(RecoveryReportCommit {
                    report,
                    receipt,
                    replayed: true,
                });
            }
            if daemon.mode == DaemonMode::Stopped {
                return Err(StoreError::RecoveryInProgress(
                    "daemon arrêté : écriture recovery_reports impossible".to_owned(),
                ));
            }
            if let Some(hash) = req.content_hash {
                require_live_object_tx(tx, hash)?;
            }
            let (existing, new_rev) = resolve_recovery_report_revision_tx(
                tx,
                &req.recovery_id,
                req.expected_revision,
                req.command_id,
            )?;
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "RecordRecoveryReport",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::RecoveryReport,
                    aggregate_id: &req.recovery_id,
                    new_revision: new_rev,
                    project_id: None,
                    event_type: "RecoveryReportRecorded",
                    payload: json!({
                        "recovery_id": req.recovery_id,
                        "state": req.state.as_str(),
                        "inventory_coverage": req.inventory_coverage.as_str(),
                        "unresolved_count": req.unresolved_count,
                    }),
                    result_ref: Some(format!("recovery-report:{}", req.recovery_id)),
                },
            )?;
            upsert_recovery_report_row_tx(tx, &daemon, now, &req, existing, new_rev)?;
            let report = read_recovery_report_conn(tx, &req.recovery_id)?;
            Ok(RecoveryReportCommit {
                report,
                receipt,
                replayed: false,
            })
        })
    }

    /// Remet en file (`queued`) une invocation récupérable (`waiting_durable` ou `reconciling`)
    /// après vérification qu'aucune portée (projet, run, projet du run ou gel global) n'est gelée
    /// et que l'ancien exécuteur est neutralisé (`ResumeRecoveredInvocation`).
    ///
    /// # Errors
    /// Refuse une lignée obsolète, toute invocation terminale (`completed`/`failed`/`cancelled`),
    /// une portée gelée, une tentative encore active, une action `outcome_unknown` ou une révision obsolète.
    pub fn resume_recovered_invocation(
        &self,
        req: ResumeRecoveredInvocationRequest,
    ) -> Result<RecoveredInvocationCommit, StoreError> {
        require_non_empty(&req.reason, "reason")?;
        let digest = compute_idempotent_command_digest(
            "ResumeRecoveredInvocation",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            let inv_str = req.invocation_id.to_string();
            if let Some(receipt) = check_lineage_and_idempotency_tx(
                tx,
                &daemon,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                digest,
            )? {
                let (state, rev_i64): (String, i64) = tx.query_row(
                    "SELECT state, revision FROM invocations WHERE invocation_id = ?1",
                    [&inv_str],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                return Ok(RecoveredInvocationCommit {
                    invocation_id: req.invocation_id,
                    state,
                    revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            let (state, current_rev, project_id) = verify_invocation_resumable_tx(
                tx,
                req.invocation_id,
                req.expected_revision,
                req.command_id,
            )?;
            let new_rev = current_rev.next();
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "ResumeRecoveredInvocation",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::Invocation,
                    aggregate_id: &inv_str,
                    new_revision: new_rev,
                    project_id,
                    event_type: "InvocationQueued",
                    payload: json!({
                        "invocation_id": inv_str,
                        "previous_state": state,
                        "resumed_from_recovery": true,
                        "reason": req.reason,
                    }),
                    result_ref: Some(format!("invocation:{inv_str}")),
                },
            )?;
            tx.execute(
                "UPDATE invocations
                 SET state = 'queued', wait_reason = NULL,
                     admission_class = COALESCE(admission_class, 'work'),
                     queued_at_ms = ?1, revision = ?2
                 WHERE invocation_id = ?3",
                params![now.as_i64(), rev_to_i64(new_rev)?, inv_str],
            )?;
            Ok(RecoveredInvocationCommit {
                invocation_id: req.invocation_id,
                state: "queued".to_owned(),
                revision: new_rev,
                receipt,
                replayed: false,
            })
        })
    }

    /// Engage une compaction durable du contexte d'une session ouverte (`RequestContextCompaction`),
    /// créant un nouveau manifeste enfant dans `context_manifests` et avançant `sessions.head_manifest_id`.
    ///
    /// # Errors
    /// Refuse une lignée obsolète, une session close/retirée, une portée gelée, une révision
    /// obsolète, `schema_version == 0` ou un objet CAS non `live`.
    pub fn request_context_compaction(
        &self,
        req: RequestContextCompactionRequest,
    ) -> Result<ContextCompactionCommit, StoreError> {
        require_non_empty(&req.reason, "reason")?;
        if req.schema_version == 0 {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "schema_version doit être >= 1".to_owned(),
            });
        }
        let digest = compute_idempotent_command_digest(
            "RequestContextCompaction",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            request_context_compaction_tx(tx, &cfg, now, &req, digest)
        })
    }

    /// Enregistre une demande d'arrêt de processus (`StopProcess`) avec contrôle d'incarnation
    /// (`process_run_uuid` + lignée + état d'identité) et concurrence optimiste sur l'action.
    ///
    /// Ne fabrique jamais un état `exited` avant observation réelle de l'OS et refuse tout arrêt
    /// si l'identité du processus n'est pas prouvée (`identity_mismatch`/`suspect`/`unknown`) ou
    /// si l'action propriétaire est déjà terminale (hors lancement terminal/service actif en
    /// `observed_success`) ou `outcome_unknown`.
    ///
    /// # Errors
    /// Refuse une lignée obsolète (`StaleAuthorityGeneration`), une divergence d'incarnation
    /// (`StaleFence`), une identité non prouvée (`IdentityUnverified`), une révision obsolète
    /// (`RevisionConflict`), un processus terminal, une action terminale ou `outcome_unknown`,
    /// une portée gelée ou un processus absent.
    pub fn stop_process(&self, req: StopProcessRequest) -> Result<StopProcessCommit, StoreError> {
        require_non_empty(&req.reason, "reason")?;
        let digest =
            compute_idempotent_command_digest("StopProcess", req.authority_generation, &req)?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            let proc_str = req.process_id.to_string();
            if let Some(receipt) = check_lineage_and_idempotency_tx(
                tx,
                &daemon,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                digest,
            )? {
                let process = read_process_conn(tx, req.process_id)?;
                let action_state: String = tx.query_row(
                    "SELECT state FROM actions WHERE action_id = ?1",
                    [process.action_id.to_string()],
                    |r| r.get(0),
                )?;
                let action_revision = process.action_revision;
                return Ok(StopProcessCommit {
                    process,
                    action_state,
                    action_revision,
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            let (current, next_action_state, project_id) =
                verify_process_stoppable_tx(tx, &daemon, &req)?;
            let action_str = current.action_id.to_string();
            let new_action_rev = current.action_revision.next();
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "StopProcess",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::Process,
                    aggregate_id: &proc_str,
                    new_revision: new_action_rev,
                    project_id,
                    event_type: "ProcessStopRequested",
                    payload: json!({
                        "process_id": proc_str,
                        "process_run_uuid": req.process_run_uuid.to_string(),
                        "action_id": action_str,
                        "reason": req.reason,
                    }),
                    result_ref: Some(format!("process:{proc_str}")),
                },
            )?;
            tx.execute(
                "UPDATE actions SET state = ?1, revision = ?2, updated_at_ms = ?3
                 WHERE action_id = ?4",
                params![
                    next_action_state,
                    rev_to_i64(new_action_rev)?,
                    now.as_i64(),
                    action_str,
                ],
            )?;
            tx.execute(
                "UPDATE terminal_sessions SET state = 'stopping'
                 WHERE process_id = ?1 AND state IN ('preparing', 'ready', 'busy', 'detached')",
                [&proc_str],
            )?;
            let process = read_process_conn(tx, req.process_id)?;
            Ok(StopProcessCommit {
                process,
                action_state: next_action_state,
                action_revision: new_action_rev,
                receipt,
                replayed: false,
            })
        })
    }

    /// Persiste l'observation OS réelle retournée par `unleash-process-host` après `StopProcess` :
    /// met à jour `processes` (`exited` + `exit_code`/`exit_signal`), `terminal_sessions` (`exited`),
    /// libère le bail terminal associé, journalise `ProcessStopObserved` et crée une alerte visible
    /// si des survivants du groupe ou descendants détachés persistent (`A06-214`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'incarnation du processus est absente ou [`StoreError`] `SQLite`.
    #[expect(
        clippy::too_many_lines,
        reason = "Transaction atomique mettant à jour processus, terminal, bail, événement et alerte partielle"
    )]
    pub fn record_process_stop_observation(
        &self,
        obs: ProcessStopObservationInput,
    ) -> Result<ProcessStopObservationCommit, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            let proc_str = obs.process_id.to_string();
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT state, action_id FROM processes
                     WHERE process_id = ?1 AND process_run_uuid = ?2",
                    params![&proc_str, obs.process_run_uuid.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((_proc_state, action_id_s)) = row else {
                return Err(StoreError::NotFound(format!(
                    "processus {} ({}) introuvable pour observation d'arrêt",
                    obs.process_id, obs.process_run_uuid
                )));
            };

            let (action_state, action_rev_i64): (String, i64) = tx.query_row(
                "SELECT state, revision FROM actions WHERE action_id = ?1",
                [&action_id_s],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let next_action_rev = u64::try_from(action_rev_i64).unwrap_or(0).saturating_add(1);

            if obs.direct_exit_observed {
                tx.execute(
                    "UPDATE processes
                     SET state = 'exited',
                         exit_code = COALESCE(?1, exit_code),
                         exit_signal = COALESCE(?2, exit_signal),
                         last_observed_at_ms = ?3
                     WHERE process_id = ?4
                       AND process_run_uuid = ?5
                       AND state IN ('prepared', 'live', 'suspect', 'unknown')",
                    params![
                        obs.direct_exit_code,
                        obs.direct_exit_signal,
                        now.as_i64(),
                        &proc_str,
                        obs.process_run_uuid.to_string(),
                    ],
                )?;
                tx.execute(
                    "UPDATE terminal_sessions
                     SET state = 'exited'
                     WHERE process_id = ?1
                       AND state IN ('preparing', 'ready', 'busy', 'detached', 'stopping')",
                    [&proc_str],
                )?;
                let lease_ids: Vec<String> = {
                    let mut stmt = tx.prepare(
                        "SELECT l.lease_id
                         FROM terminal_sessions t
                         JOIN resource_leases l ON l.lease_id = t.lease_id
                         WHERE t.process_id = ?1
                           AND l.state IN ('held', 'suspect', 'reconciling')",
                    )?;
                    let rows = stmt.query_map([&proc_str], |r| r.get(0))?;
                    let mut out = Vec::new();
                    for item in rows {
                        out.push(item?);
                    }
                    out
                };
                for lease_s in lease_ids {
                    let lease_id: unleash_domain::LeaseId = lease_s.parse()?;
                    crate::leases::tx_release_lease(tx, lease_id)?;
                }
                if action_state == "cancel_requested" {
                    tx.execute(
                        "UPDATE actions
                         SET state = 'cancelled', revision = ?1, updated_at_ms = ?2
                         WHERE action_id = ?3",
                        params![
                            i64::try_from(next_action_rev).unwrap_or(i64::MAX),
                            now.as_i64(),
                            &action_id_s
                        ],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE actions
                         SET revision = ?1, updated_at_ms = ?2
                         WHERE action_id = ?3",
                        params![
                            i64::try_from(next_action_rev).unwrap_or(i64::MAX),
                            now.as_i64(),
                            &action_id_s
                        ],
                    )?;
                }
            } else {
                tx.execute(
                    "UPDATE processes SET last_observed_at_ms = ?1
                     WHERE process_id = ?2 AND process_run_uuid = ?3",
                    params![now.as_i64(), &proc_str, obs.process_run_uuid.to_string()],
                )?;
                tx.execute(
                    "UPDATE actions SET revision = ?1, updated_at_ms = ?2 WHERE action_id = ?3",
                    params![
                        i64::try_from(next_action_rev).unwrap_or(i64::MAX),
                        now.as_i64(),
                        &action_id_s
                    ],
                )?;
            }

            let max_ev_rev: i64 = tx.query_row(
                "SELECT COALESCE(MAX(aggregate_revision), 0) FROM events
                 WHERE aggregate_type = 'process' AND aggregate_id = ?1",
                [&proc_str],
                |r| r.get(0),
            )?;
            let ev_rev = Revision::new(
                u64::try_from(max_ev_rev)
                    .unwrap_or(0)
                    .saturating_add(1)
                    .max(next_action_rev),
            );
            let payload = json!({
                "process_id": proc_str,
                "process_run_uuid": obs.process_run_uuid.to_string(),
                "action_id": action_id_s,
                "direct_exit": obs.direct_exit_observed.then(|| json!({
                    "exit_code": obs.direct_exit_code,
                    "exit_signal": obs.direct_exit_signal,
                })),
                "direct_exit_observed": obs.direct_exit_observed,
                "exit_code": obs.direct_exit_code,
                "exit_signal": obs.direct_exit_signal,
                "group_signaled": obs.group_signaled,
                "remaining_group_pids": obs.remaining_group_pids,
                "detached_or_unknown_descendants": obs.detached_or_unknown_descendants,
                "confirmed_group_clear": obs.confirmed_group_clear,
                "observation_note": obs.observation_note,
            });
            let event_cursor = crate::mechanical_replay::append_internal_event(
                tx,
                &cfg,
                &daemon,
                now,
                AggregateKind::Process.as_str(),
                obs.process_id.as_uuid(),
                ev_rev,
                Some(obs.project_id),
                "ProcessStopObserved",
                &payload,
            )?;

            let partial = !obs.confirmed_group_clear
                || !obs.remaining_group_pids.is_empty()
                || !obs.detached_or_unknown_descendants.is_empty();
            if partial {
                crate::policies_secrets::record_alert_tx(
                    tx,
                    now,
                    &crate::policies_secrets::NewAlertSpec {
                        alert_id: format!("stop-process-partial:{proc_str}"),
                        kind: String::from("process_stop_partial"),
                        severity: crate::policies_secrets::AlertSeverity::Warning,
                        blocking: false,
                        project_id: Some(obs.project_id),
                        subject_kind: String::from("process"),
                        subject_id: proc_str.clone(),
                        title: String::from("Arrêt de processus partiel : descendants détectés"),
                        summary: format!(
                            "{} (remaining_group_pids={:?}, detached_or_unknown_descendants={:?})",
                            obs.observation_note,
                            obs.remaining_group_pids,
                            obs.detached_or_unknown_descendants
                        ),
                        reason_code: Some(String::from("PROCESS_STOP_PARTIAL")),
                        evidence_ref: None,
                        allowed_operations: vec![
                            String::from("GetProcess"),
                            String::from("DiscoverTerminals"),
                        ],
                    },
                )?;
            }

            let process = read_process_conn(tx, obs.process_id)?;
            Ok(ProcessStopObservationCommit {
                process,
                event_cursor,
                partial_alert_recorded: partial,
            })
        })
    }

    /// Lit un manifeste de contexte (`GetContextManifest`) dans un snapshot transactionnel.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le manifeste est absent.
    pub fn get_context_manifest(
        &self,
        manifest_id: ManifestId,
    ) -> Result<SnapshotProjection<ContextManifestRecord>, StoreError> {
        self.project_snapshot(move |conn| read_context_manifest_conn(conn, manifest_id))
    }

    /// Compare deux manifestes de contexte (`CompareContexts`) : généalogie, ancêtre commun,
    /// égalité d'empreinte et écart de taille.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'un des deux manifestes est absent.
    pub fn compare_contexts(
        &self,
        left_manifest_id: ManifestId,
        right_manifest_id: ManifestId,
    ) -> Result<SnapshotProjection<ContextComparisonReport>, StoreError> {
        self.project_snapshot(move |conn| {
            compare_contexts_conn(conn, left_manifest_id, right_manifest_id)
        })
    }

    /// Lit le manifeste complet (bundle + contexte + compteur d'appels modèle) d'une invocation
    /// (`GetInvocationManifest`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'invocation est absente.
    pub fn get_invocation_manifest(
        &self,
        invocation_id: InvocationId,
    ) -> Result<SnapshotProjection<InvocationManifestRecord>, StoreError> {
        self.project_snapshot(move |conn| read_invocation_manifest_conn(conn, invocation_id))
    }

    /// Liste les invocations filtrées (`ListInvocations`) dans un snapshot transactionnel.
    ///
    /// # Errors
    /// Retourne [`StoreError::InvalidArgument`] si `limit` est hors borne `1..=200`.
    pub fn list_invocations(
        &self,
        query: ListInvocationsQuery,
    ) -> Result<SnapshotProjection<Vec<InvocationSummaryRecord>>, StoreError> {
        let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT);
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("limit doit être dans 1..={MAX_LIST_LIMIT}"),
            });
        }
        self.project_snapshot(move |conn| list_invocations_conn(conn, &query, i64::from(limit)))
    }

    /// Consulte un reçu et l'état d'une opération dans `command_receipts` (`GetOperation`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si aucune opération ne correspond.
    pub fn get_operation(
        &self,
        query: GetOperationQuery,
    ) -> Result<SnapshotProjection<OperationStatusRecord>, StoreError> {
        self.project_snapshot(move |conn| read_operation_conn(conn, &query))
    }

    /// Agrège dans un snapshot unique l'état global ou projet (`GetOverview`) : projets,
    /// missions, runs, alertes, capacité du pool d'exécution et reprise.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture `SQLite` ou d'intégrité.
    pub fn get_overview(
        &self,
        project_id: Option<ProjectId>,
    ) -> Result<SnapshotProjection<OverviewRecord>, StoreError> {
        self.project_snapshot(move |conn| read_overview_conn(conn, project_id))
    }

    /// Découvre en lecture seule les terminaux persistés (`DiscoverTerminals`) sans modifier
    /// aucun bail ni contacter l'hôte OS.
    ///
    /// # Errors
    /// Retourne [`StoreError::InvalidArgument`] si `limit` est hors borne `1..=200`.
    pub fn discover_terminals(
        &self,
        query: DiscoverTerminalsQuery,
    ) -> Result<SnapshotProjection<Vec<TerminalDiscoveryRecord>>, StoreError> {
        let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT);
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("limit doit être dans 1..={MAX_LIST_LIMIT}"),
            });
        }
        self.project_snapshot(move |conn| discover_terminals_conn(conn, &query, i64::from(limit)))
    }

    /// Lit un processus supervisé (`GetProcess`) dans un snapshot transactionnel.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le processus est absent.
    pub fn get_process(
        &self,
        process_id: ProcessId,
    ) -> Result<SnapshotProjection<ProcessRecord>, StoreError> {
        self.project_snapshot(move |conn| read_process_conn(conn, process_id))
    }

    /// Liste les processus supervisés (`ListProcesses`) dans un snapshot transactionnel.
    ///
    /// # Errors
    /// Retourne [`StoreError::InvalidArgument`] si `limit` est hors borne `1..=200`.
    pub fn list_processes(
        &self,
        query: ListProcessesQuery,
    ) -> Result<SnapshotProjection<Vec<ProcessRecord>>, StoreError> {
        let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT);
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("limit doit être dans 1..={MAX_LIST_LIMIT}"),
            });
        }
        self.project_snapshot(move |conn| list_processes_conn(conn, &query, i64::from(limit)))
    }
}

fn verify_secret_ref_matches_session_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    current: &SecretImportSessionRecord,
    expected_revision: Revision,
    command_id: CommandId,
    secret_ref_id: &str,
) -> Result<(), StoreError> {
    if current.revision != expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision,
            command_id: Some(command_id),
        });
    }
    if !matches!(
        current.state,
        SecretImportSessionState::Pending | SecretImportSessionState::AwaitingInput
    ) {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!(
                "session d'import '{}' déjà close ({})",
                current.import_session_id,
                current.state.as_str()
            ),
        ));
    }
    if now.as_i64() >= current.expires_at_ms.as_i64() {
        return Err(contract_err(
            ReasonCode::ReceiptValidationExpired,
            format!("session d'import '{}' expirée", current.import_session_id),
        ));
    }
    let ref_meta: Option<(
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    )> = tx
        .query_row(
            "SELECT namespace, purpose, secret_kind, target_kind, target_id,
                    scope_kind, scope_id, status
             FROM secret_references
             WHERE secret_ref_id = ?1",
            [secret_ref_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((
        ref_ns,
        ref_purpose,
        ref_secret_kind,
        ref_target_kind,
        ref_target_id,
        ref_scope_kind,
        ref_scope_id,
        ref_status,
    )) = ref_meta
    else {
        return Err(StoreError::NotFound(format!(
            "secret_ref_id introuvable : '{secret_ref_id}'"
        )));
    };
    if ref_status != "active" {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            format!("secret_ref_id '{secret_ref_id}' n'est pas actif (status='{ref_status}')"),
        ));
    }
    if ref_ns != current.namespace
        || ref_purpose != current.purpose
        || ref_secret_kind != current.secret_kind
        || ref_target_kind != current.target_kind
        || ref_target_id != current.target_id
        || ref_scope_kind != current.scope_kind
        || ref_scope_id != current.scope_id
    {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            "secret_ref_id ne concorde pas avec les métadonnées de la session d'import",
        ));
    }
    Ok(())
}

fn resolve_auth_eval_revision_tx(
    tx: &Transaction<'_>,
    action_str: &str,
    predecessor_id: Option<&str>,
) -> Result<(Revision, Option<ProjectId>), StoreError> {
    let action_meta: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT project_id, run_id FROM actions WHERE action_id = ?1",
            [action_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((proj_str, run_str)) = action_meta else {
        return Err(StoreError::NotFound(format!(
            "action introuvable : {action_str}"
        )));
    };
    let project_id: Option<ProjectId> = proj_str.map(|s| s.parse()).transpose()?;
    let run_id: Option<RunId> = run_str.map(|s| s.parse()).transpose()?;
    ensure_scope_not_frozen_tx(tx, project_id, None, run_id)?;
    let Some(pred_id) = predecessor_id else {
        let already_has_eval: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM authorization_evaluations WHERE action_id = ?1)",
            [action_str],
            |r| r.get(0),
        )?;
        if already_has_eval {
            return Err(contract_err(
                ReasonCode::ContractRejected,
                format!(
                    "une chaîne d'évaluation existe déjà pour l'action {action_str} : predecessor_id obligatoire"
                ),
            ));
        }
        return Ok((Revision::new(1), project_id));
    };
    let pred: Option<(String, i64)> = tx
        .query_row(
            "SELECT action_id, revision FROM authorization_evaluations
             WHERE authorization_evaluation_id = ?1",
            [pred_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((pred_action, pred_rev)) = pred else {
        return Err(StoreError::NotFound(format!(
            "évaluation prédécesseur introuvable : '{pred_id}'"
        )));
    };
    if pred_action != action_str {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            "predecessor_id appartient à une autre action",
        ));
    }
    let already_chained: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM authorization_evaluations WHERE predecessor_id = ?1)",
        [pred_id],
        |r| r.get(0),
    )?;
    if already_chained {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            format!("predecessor_id '{pred_id}' possède déjà un successeur"),
        ));
    }
    Ok((
        Revision::new(u64::try_from(pred_rev).unwrap_or(0).saturating_add(1)),
        project_id,
    ))
}

fn resolve_recovery_report_revision_tx(
    tx: &Transaction<'_>,
    recovery_id: &str,
    expected_revision: Option<Revision>,
    command_id: CommandId,
) -> Result<(bool, Revision), StoreError> {
    let existing_rev: Option<i64> = tx
        .query_row(
            "SELECT revision FROM recovery_reports WHERE recovery_id = ?1",
            [recovery_id],
            |r| r.get(0),
        )
        .optional()?;
    match (existing_rev, expected_revision) {
        (None, None) => Ok((false, Revision::new(1))),
        (Some(cur_i64), Some(expected)) => {
            let current = Revision::new(u64::try_from(cur_i64).unwrap_or(0));
            if current != expected {
                return Err(StoreError::RevisionConflict {
                    current_revision: current,
                    expected_revision: expected,
                    command_id: Some(command_id),
                });
            }
            Ok((true, current.next()))
        }
        (Some(cur_i64), None) => Err(StoreError::RevisionConflict {
            current_revision: Revision::new(u64::try_from(cur_i64).unwrap_or(0)),
            expected_revision: Revision::INITIAL,
            command_id: Some(command_id),
        }),
        (None, Some(_)) => Err(StoreError::NotFound(format!(
            "rapport de reprise introuvable : '{recovery_id}'"
        ))),
    }
}

fn upsert_recovery_report_row_tx(
    tx: &Transaction<'_>,
    daemon: &crate::commands::DaemonStateRow,
    now: TimestampMs,
    req: &RecordRecoveryReportRequest,
    existing: bool,
    new_rev: Revision,
) -> Result<(), StoreError> {
    let items_json = serde_json::to_string(&req.items)?;
    let frozen_json = serde_json::to_string(&req.frozen_scopes)?;
    let ready_json = serde_json::to_string(&req.ready_scopes)?;
    let epoch_i64 = u64_to_i64(daemon.daemon_epoch.as_u64(), "daemon_epoch")?;
    let unresolved_i64 = u64_to_i64(req.unresolved_count, "unresolved_count")?;
    let content_hash_opt = req.content_hash.map(|h| h.as_prefixed_str());
    if existing {
        tx.execute(
            "UPDATE recovery_reports
             SET restore_id = ?1, state = ?2, inventory_coverage = ?3,
                 unresolved_count = ?4, items_json = ?5, frozen_scopes_json = ?6,
                 ready_scopes_json = ?7, capsule_ref = ?8, content_hash = ?9,
                 revision = ?10, completed_at_ms = ?11, updated_at_ms = ?12
             WHERE recovery_id = ?13",
            params![
                req.restore_id.map(|id| id.to_string()),
                req.state.as_str(),
                req.inventory_coverage.as_str(),
                unresolved_i64,
                items_json,
                frozen_json,
                ready_json,
                req.capsule_ref,
                content_hash_opt,
                rev_to_i64(new_rev)?,
                req.completed_at_ms.map(|ts| ts.as_i64()),
                now.as_i64(),
                req.recovery_id,
            ],
        )?;
    } else {
        tx.execute(
            "INSERT INTO recovery_reports
             (recovery_id, authority_generation, daemon_epoch, restore_id, state,
              inventory_coverage, unresolved_count, items_json, frozen_scopes_json,
              ready_scopes_json, capsule_ref, content_hash, revision, started_at_ms,
              completed_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?14, ?15)",
            params![
                req.recovery_id,
                daemon.authority_generation.to_string(),
                epoch_i64,
                req.restore_id.map(|id| id.to_string()),
                req.state.as_str(),
                req.inventory_coverage.as_str(),
                unresolved_i64,
                items_json,
                frozen_json,
                ready_json,
                req.capsule_ref,
                content_hash_opt,
                req.started_at_ms.as_i64(),
                req.completed_at_ms.map(|ts| ts.as_i64()),
                now.as_i64(),
            ],
        )?;
    }
    Ok(())
}

fn verify_invocation_resumable_tx(
    tx: &Transaction<'_>,
    invocation_id: InvocationId,
    expected_revision: Revision,
    command_id: CommandId,
) -> Result<(String, Revision, Option<ProjectId>), StoreError> {
    let inv_str = invocation_id.to_string();
    let row: Option<(String, i64, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT i.state, i.revision, a.project_id, i.run_id
             FROM invocations i
             JOIN agents a ON a.agent_id = i.agent_id
             WHERE i.invocation_id = ?1",
            [&inv_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((state, rev_i64, proj_str, run_str)) = row else {
        return Err(StoreError::NotFound(format!(
            "invocation introuvable : {invocation_id}"
        )));
    };
    let current_rev = Revision::new(u64::try_from(rev_i64).unwrap_or(0));
    if current_rev != expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current_rev,
            expected_revision,
            command_id: Some(command_id),
        });
    }
    let project_id: Option<ProjectId> = proj_str.map(|s| s.parse()).transpose()?;
    let run_id: Option<RunId> = run_str.map(|s| s.parse()).transpose()?;
    ensure_scope_not_frozen_tx(tx, project_id, None, run_id)?;
    match state.as_str() {
        "waiting_durable" | "reconciling" => {}
        "completed" | "failed" | "cancelled" => {
            return Err(contract_err(
                ReasonCode::TerminalImmutable,
                format!(
                    "l'invocation terminale {invocation_id} ('{state}') ne peut jamais être reprise"
                ),
            ));
        }
        other => {
            return Err(contract_err(
                ReasonCode::ContractRejected,
                format!(
                    "l'invocation {invocation_id} en état '{other}' n'est pas dans un état récupérable"
                ),
            ));
        }
    }
    let has_active_attempt: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM invocation_attempts
            WHERE invocation_id = ?1
              AND state IN ('admitted', 'running', 'checkpointing', 'reconciling')
        )",
        [&inv_str],
        |r| r.get(0),
    )?;
    if has_active_attempt {
        return Err(StoreError::RecoveryInProgress(format!(
            "l'invocation {invocation_id} possède encore une tentative active non neutralisée"
        )));
    }
    let unknown_action: Option<String> = tx
        .query_row(
            "SELECT action_id FROM actions
             WHERE invocation_id = ?1 AND state = 'outcome_unknown' LIMIT 1",
            [&inv_str],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(act_str) = unknown_action {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id: act_str.parse()?,
            detail: "action en issue inconnue empêchant la reprise de l'invocation".to_owned(),
        });
    }
    Ok((state, current_rev, project_id))
}

fn request_context_compaction_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &RequestContextCompactionRequest,
    digest: Sha256Digest,
) -> Result<ContextCompactionCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let sess_str = req.session_id.to_string();
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        let manifest = read_context_manifest_conn(tx, req.new_manifest_id)?;
        let rev_i64: i64 = tx.query_row(
            "SELECT revision FROM sessions WHERE session_id = ?1",
            [&sess_str],
            |r| r.get(0),
        )?;
        return Ok(ContextCompactionCommit {
            manifest,
            session_revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    let (parent_manifest_id, current_rev, project_id) = verify_open_session_for_compaction_tx(
        tx,
        req.session_id,
        req.expected_session_revision,
        req.command_id,
        req.content_hash,
    )?;
    let new_rev = current_rev.next();
    let new_manifest_str = req.new_manifest_id.to_string();
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            command_type: "RequestContextCompaction",
            command_digest: digest,
            aggregate_kind: AggregateKind::Session,
            aggregate_id: &sess_str,
            new_revision: new_rev,
            project_id,
            event_type: "ContextCompactionCommitted",
            payload: json!({
                "session_id": sess_str,
                "parent_manifest_id": parent_manifest_id,
                "new_manifest_id": new_manifest_str,
                "content_hash": req.content_hash.as_prefixed_str(),
                "reason": req.reason,
            }),
            result_ref: Some(format!("context-manifest:{new_manifest_str}")),
        },
    )?;
    tx.execute(
        "INSERT INTO context_manifests
         (manifest_id, session_id, parent_manifest_id, base_session_revision,
          content_hash, schema_version, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            new_manifest_str,
            sess_str,
            parent_manifest_id,
            rev_to_i64(current_rev)?,
            req.content_hash.as_prefixed_str(),
            i64::from(req.schema_version),
            now.as_i64(),
        ],
    )?;
    tx.execute(
        "UPDATE sessions SET head_manifest_id = ?1, revision = ?2 WHERE session_id = ?3",
        params![new_manifest_str, rev_to_i64(new_rev)?, sess_str],
    )?;
    let manifest = read_context_manifest_conn(tx, req.new_manifest_id)?;
    Ok(ContextCompactionCommit {
        manifest,
        session_revision: new_rev,
        receipt,
        replayed: false,
    })
}

fn verify_open_session_for_compaction_tx(
    tx: &Transaction<'_>,
    session_id: SessionId,
    expected_revision: Revision,
    command_id: CommandId,
    content_hash: Sha256Digest,
) -> Result<(Option<String>, Revision, Option<ProjectId>), StoreError> {
    let sess_str = session_id.to_string();
    let row: Option<(Option<String>, i64, String, Option<String>)> = tx
        .query_row(
            "SELECT s.head_manifest_id, s.revision, s.state, a.project_id
             FROM sessions s
             JOIN agents a ON a.agent_id = s.agent_id
             WHERE s.session_id = ?1",
            [&sess_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((parent_manifest_id, rev_i64, state, proj_str)) = row else {
        return Err(StoreError::NotFound(format!(
            "session introuvable : {session_id}"
        )));
    };
    let project_id: Option<ProjectId> = proj_str.map(|s| s.parse()).transpose()?;
    ensure_scope_not_frozen_tx(tx, project_id, None, None)?;
    let current_rev = Revision::new(u64::try_from(rev_i64).unwrap_or(0));
    if current_rev != expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current_rev,
            expected_revision,
            command_id: Some(command_id),
        });
    }
    if state != "open" {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!("la session {session_id} n'est pas ouverte ('{state}')"),
        ));
    }
    require_live_object_tx(tx, content_hash)?;
    Ok((parent_manifest_id, current_rev, project_id))
}

fn verify_process_stoppable_tx(
    tx: &Transaction<'_>,
    daemon: &crate::commands::DaemonStateRow,
    req: &StopProcessRequest,
) -> Result<(ProcessRecord, String, Option<ProjectId>), StoreError> {
    let current = read_process_conn(tx, req.process_id)?;
    if current.process_run_uuid != req.process_run_uuid {
        return Err(StoreError::StaleFence {
            message: format!(
                "incarnation process_run_uuid divergente pour {}",
                req.process_id
            ),
        });
    }
    if current.authority_generation != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: current.authority_generation,
            command_id: Some(req.command_id),
        });
    }
    if matches!(
        current.state.as_str(),
        "identity_mismatch" | "suspect" | "unknown"
    ) {
        return Err(StoreError::IdentityUnverified(format!(
            "identité du processus {} non prouvée ('{}') : arrêt refusé",
            req.process_id, current.state
        )));
    }
    if matches!(current.state.as_str(), "exited" | "lost") {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!(
                "le processus {} est déjà terminal ('{}')",
                req.process_id, current.state
            ),
        ));
    }
    let (current_action_state, action_type, proj_str, run_str): (
        String,
        String,
        Option<String>,
        Option<String>,
    ) = tx.query_row(
        "SELECT state, action_type, project_id, run_id FROM actions WHERE action_id = ?1",
        [current.action_id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let project_id: Option<ProjectId> = proj_str.map(|s| s.parse()).transpose()?;
    let run_id: Option<RunId> = run_str.map(|s| s.parse()).transpose()?;
    ensure_scope_not_frozen_tx(tx, project_id, None, run_id)?;
    if current.action_revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.action_revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }
    if current_action_state == "outcome_unknown" {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id: current.action_id,
            detail:
                "action propriétaire en issue inconnue : réconciliation requise avant StopProcess"
                    .to_owned(),
        });
    }
    let is_live_spawn_launch = current_action_state == "observed_success"
        && (action_type == crate::terminal_allocations::TERMINAL_ALLOCATION_VERB
            || matches!(action_type.as_str(), "terminal_spawn" | "service_spawn"))
        && matches!(current.state.as_str(), "prepared" | "live");
    if matches!(
        current_action_state.as_str(),
        "observed_success" | "observed_failure" | "denied" | "cancelled"
    ) && !is_live_spawn_launch
    {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!(
                "action propriétaire {} déjà terminale ('{current_action_state}')",
                current.action_id
            ),
        ));
    }
    let next_action_state = match current_action_state.as_str() {
        "dispatching" | "in_flight" => "cancel_requested".to_owned(),
        other => other.to_owned(),
    };
    Ok((current, next_action_state, project_id))
}

fn read_secret_import_session_conn(
    conn: &Connection,
    import_session_id: &str,
) -> Result<SecretImportSessionRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT import_session_id, namespace, purpose, secret_kind, target_kind, target_id,
                    scope_kind, scope_id, client_kind, secret_ref_id, state, failure_reason_code,
                    expires_at_ms, requested_by_actor, command_receipt_id, revision,
                    created_at_ms, updated_at_ms
             FROM secret_import_sessions
             WHERE import_session_id = ?1",
            [import_session_id],
            parse_secret_import_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "session d'import de secret introuvable : '{import_session_id}'"
        ))),
    }
}

fn parse_secret_import_row(
    row: &Row<'_>,
) -> Result<Result<SecretImportSessionRecord, StoreError>, rusqlite::Error> {
    let import_session_id: String = row.get(0)?;
    let namespace: String = row.get(1)?;
    let purpose: String = row.get(2)?;
    let secret_kind: String = row.get(3)?;
    let target_kind: String = row.get(4)?;
    let target_id: String = row.get(5)?;
    let scope_kind: String = row.get(6)?;
    let scope_id: String = row.get(7)?;
    let client_str: String = row.get(8)?;
    let secret_ref_id: Option<String> = row.get(9)?;
    let state_str: String = row.get(10)?;
    let failure_reason_code: Option<String> = row.get(11)?;
    let expires_at_ms: i64 = row.get(12)?;
    let requested_by_actor: String = row.get(13)?;
    let receipt_str: String = row.get(14)?;
    let revision_i64: i64 = row.get(15)?;
    let created_at_ms: i64 = row.get(16)?;
    let updated_at_ms: i64 = row.get(17)?;

    let parsed = (|| -> Result<SecretImportSessionRecord, StoreError> {
        Ok(SecretImportSessionRecord {
            import_session_id,
            namespace,
            purpose,
            secret_kind,
            target_kind,
            target_id,
            scope_kind,
            scope_id,
            client_kind: SecretImportClientKind::parse(&client_str)?,
            secret_ref_id,
            state: SecretImportSessionState::parse(&state_str)?,
            failure_reason_code,
            expires_at_ms: TimestampMs::new(expires_at_ms),
            requested_by_actor,
            command_receipt_id: receipt_str.parse()?,
            revision: Revision::new(u64::try_from(revision_i64).unwrap_or(0)),
            created_at_ms: TimestampMs::new(created_at_ms),
            updated_at_ms: TimestampMs::new(updated_at_ms),
        })
    })();
    Ok(parsed)
}

fn read_authorization_evaluation_conn(
    conn: &Connection,
    eval_id: &str,
) -> Result<AuthorizationEvaluationRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT authorization_evaluation_id, action_id, predecessor_id, authority_generation,
                    intent_digest, state, outcome, backoff_until_ms, revision, created_at_ms
             FROM authorization_evaluations
             WHERE authorization_evaluation_id = ?1",
            [eval_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, i64>(9)?,
                ))
            },
        )
        .optional()?;
    let Some((
        id,
        action_str,
        predecessor_id,
        auth_str,
        digest_str,
        state_str,
        outcome,
        backoff_until_ms,
        rev_i64,
        created_at_ms,
    )) = row
    else {
        return Err(StoreError::NotFound(format!(
            "évaluation d'autorisation introuvable : '{eval_id}'"
        )));
    };
    Ok(AuthorizationEvaluationRecord {
        authorization_evaluation_id: id,
        action_id: action_str.parse()?,
        predecessor_id,
        authority_generation: auth_str.parse()?,
        intent_digest: digest_str.parse()?,
        state: AuthorizationEvaluationState::parse(&state_str)?,
        outcome,
        backoff_until_ms: backoff_until_ms.map(TimestampMs::new),
        revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
        created_at_ms: TimestampMs::new(created_at_ms),
    })
}

fn read_recovery_report_conn(
    conn: &Connection,
    recovery_id: &str,
) -> Result<RecoveryReportRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT recovery_id, authority_generation, daemon_epoch, restore_id, state,
                    inventory_coverage, unresolved_count, items_json, frozen_scopes_json,
                    ready_scopes_json, capsule_ref, content_hash, revision, started_at_ms,
                    completed_at_ms, updated_at_ms
             FROM recovery_reports
             WHERE recovery_id = ?1",
            [recovery_id],
            parse_recovery_report_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "rapport de reprise introuvable : '{recovery_id}'"
        ))),
    }
}

fn parse_recovery_report_row(
    row: &Row<'_>,
) -> Result<Result<RecoveryReportRecord, StoreError>, rusqlite::Error> {
    let recovery_id: String = row.get(0)?;
    let auth_str: String = row.get(1)?;
    let epoch_i64: i64 = row.get(2)?;
    let restore_str: Option<String> = row.get(3)?;
    let state_str: String = row.get(4)?;
    let coverage_str: String = row.get(5)?;
    let unresolved_count: i64 = row.get(6)?;
    let items_json: String = row.get(7)?;
    let frozen_json: String = row.get(8)?;
    let ready_json: String = row.get(9)?;
    let capsule_ref: Option<String> = row.get(10)?;
    let content_hash: Option<String> = row.get(11)?;
    let rev_i64: i64 = row.get(12)?;
    let started_at_ms: i64 = row.get(13)?;
    let completed_at_ms: Option<i64> = row.get(14)?;
    let updated_at_ms: i64 = row.get(15)?;

    let parsed = (|| -> Result<RecoveryReportRecord, StoreError> {
        Ok(RecoveryReportRecord {
            recovery_id,
            authority_generation: auth_str.parse()?,
            daemon_epoch: DaemonEpoch::new(u64::try_from(epoch_i64).unwrap_or(0)),
            restore_id: restore_str.map(|s| s.parse()).transpose()?,
            state: RecoveryReportState::parse(&state_str)?,
            inventory_coverage: RecoveryInventoryCoverage::parse(&coverage_str)?,
            unresolved_count: u64::try_from(unresolved_count).unwrap_or(0),
            items: serde_json::from_str(&items_json)?,
            frozen_scopes: serde_json::from_str(&frozen_json)?,
            ready_scopes: serde_json::from_str(&ready_json)?,
            capsule_ref,
            content_hash: content_hash.map(|s| s.parse()).transpose()?,
            revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
            started_at_ms: TimestampMs::new(started_at_ms),
            completed_at_ms: completed_at_ms.map(TimestampMs::new),
            updated_at_ms: TimestampMs::new(updated_at_ms),
        })
    })();
    Ok(parsed)
}

fn read_context_manifest_conn(
    conn: &Connection,
    manifest_id: ManifestId,
) -> Result<ContextManifestRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT m.manifest_id, m.session_id, m.parent_manifest_id, m.base_session_revision,
                    m.content_hash, m.schema_version, o.byte_length, m.created_at_ms
             FROM context_manifests m
             LEFT JOIN object_records o ON o.object_hash = m.content_hash
             WHERE m.manifest_id = ?1",
            [manifest_id.to_string()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((id_str, sess_str, parent_str, base_rev, hash_str, schema_ver, byte_len, created)) =
        row
    else {
        return Err(StoreError::NotFound(format!(
            "manifeste de contexte introuvable : {manifest_id}"
        )));
    };
    Ok(ContextManifestRecord {
        manifest_id: id_str.parse()?,
        session_id: sess_str.parse()?,
        parent_manifest_id: parent_str.map(|s| s.parse()).transpose()?,
        base_session_revision: Revision::new(u64::try_from(base_rev).unwrap_or(0)),
        content_hash: hash_str.parse()?,
        schema_version: u32::try_from(schema_ver).unwrap_or(1),
        byte_length: byte_len.map(|v| u64::try_from(v).unwrap_or(0)),
        created_at_ms: TimestampMs::new(created),
    })
}

fn collect_manifest_ancestors(
    conn: &Connection,
    start: ManifestId,
) -> Result<Vec<ManifestId>, StoreError> {
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cursor = Some(start);
    while let Some(current) = cursor {
        if !seen.insert(current) {
            break;
        }
        chain.push(current);
        let parent_str: Option<String> = conn
            .query_row(
                "SELECT parent_manifest_id FROM context_manifests WHERE manifest_id = ?1",
                [current.to_string()],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        cursor = parent_str.map(|s| s.parse()).transpose()?;
    }
    Ok(chain)
}

fn compare_contexts_conn(
    conn: &Connection,
    left_id: ManifestId,
    right_id: ManifestId,
) -> Result<ContextComparisonReport, StoreError> {
    let left = read_context_manifest_conn(conn, left_id)?;
    let right = read_context_manifest_conn(conn, right_id)?;
    let same_session = left.session_id == right.session_id;
    let same_content = left.content_hash == right.content_hash;
    let byte_length_delta = match (left.byte_length, right.byte_length) {
        (Some(l), Some(r)) => i64::try_from(r)
            .ok()
            .zip(i64::try_from(l).ok())
            .map(|(ri, li)| ri.saturating_sub(li)),
        _ => None,
    };

    if left.manifest_id == right.manifest_id {
        return Ok(ContextComparisonReport {
            left,
            right,
            same_session: true,
            left_is_ancestor_of_right: false,
            same_content: true,
            ancestry: ContextAncestryRelation::Identical,
            common_ancestor_id: Some(left_id),
            byte_length_delta: Some(0),
        });
    }
    if !same_session {
        return Ok(ContextComparisonReport {
            left,
            right,
            same_session: false,
            left_is_ancestor_of_right: false,
            same_content,
            ancestry: ContextAncestryRelation::DifferentSessions,
            common_ancestor_id: None,
            byte_length_delta,
        });
    }

    let left_chain = collect_manifest_ancestors(conn, left_id)?;
    let right_chain = collect_manifest_ancestors(conn, right_id)?;
    let left_set: BTreeSet<ManifestId> = left_chain.iter().copied().collect();
    let left_is_ancestor_of_right = right_chain.contains(&left_id);
    let right_is_ancestor_of_left = left_chain.contains(&right_id);
    let common_ancestor_id = right_chain.iter().copied().find(|id| left_set.contains(id));
    let ancestry = if left_is_ancestor_of_right {
        ContextAncestryRelation::LeftAncestorOfRight
    } else if right_is_ancestor_of_left {
        ContextAncestryRelation::RightAncestorOfLeft
    } else {
        ContextAncestryRelation::Divergent
    };

    Ok(ContextComparisonReport {
        left,
        right,
        same_session,
        left_is_ancestor_of_right,
        same_content,
        ancestry,
        common_ancestor_id,
        byte_length_delta,
    })
}

fn read_invocation_manifest_conn(
    conn: &Connection,
    invocation_id: InvocationId,
) -> Result<InvocationManifestRecord, StoreError> {
    let inv_str = invocation_id.to_string();
    let row = conn
        .query_row(
            "SELECT i.agent_id, i.session_id, i.state, i.effective_bundle_hash,
                    i.context_manifest_id, b.role_version_id, b.workflow_version_id,
                    b.requested_model_profile_version_id, b.allowed_model_policy_hash,
                    b.scope_id, b.scope_revision
             FROM invocations i
             JOIN effective_bundles b ON b.bundle_hash = i.effective_bundle_hash
             WHERE i.invocation_id = ?1",
            [&inv_str],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, i64>(10)?,
                ))
            },
        )
        .optional()?;
    let Some((
        agent_str,
        session_str,
        state,
        bundle_hash_str,
        manifest_str,
        role_version_id,
        workflow_version_id,
        requested_model_profile_version_id,
        allowed_policy_hash_str,
        scope_id,
        scope_rev_i64,
    )) = row
    else {
        return Err(StoreError::NotFound(format!(
            "invocation introuvable : {invocation_id}"
        )));
    };
    let manifest_id: ManifestId = manifest_str.parse()?;
    let context_manifest = read_context_manifest_conn(conn, manifest_id)?;
    let model_call_manifest_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM model_call_manifests mcm
         JOIN model_calls mc ON mc.model_call_id = mcm.model_call_id
         WHERE mc.invocation_id = ?1",
        [&inv_str],
        |r| r.get(0),
    )?;
    Ok(InvocationManifestRecord {
        invocation_id,
        agent_id: agent_str.parse()?,
        session_id: session_str.parse()?,
        state,
        effective_bundle_hash: bundle_hash_str.parse()?,
        role_version_id,
        workflow_version_id,
        requested_model_profile_version_id,
        allowed_model_policy_hash: allowed_policy_hash_str.parse()?,
        scope_id,
        scope_revision: Revision::new(u64::try_from(scope_rev_i64).unwrap_or(0)),
        context_manifest,
        model_call_manifest_count: u64::try_from(model_call_manifest_count).unwrap_or(0),
    })
}

fn list_invocations_conn(
    conn: &Connection,
    query: &ListInvocationsQuery,
    limit: i64,
) -> Result<Vec<InvocationSummaryRecord>, StoreError> {
    let proj_str = query.project_id.map(|id| id.to_string());
    let agent_str = query.agent_id.map(|id| id.to_string());
    let run_str = query.run_id.map(|id| id.to_string());
    let mut stmt = conn.prepare(
        "SELECT i.invocation_id, i.agent_id, i.session_id, a.project_id, i.run_id,
                i.state, i.wait_reason, i.admission_class, i.revision, i.created_at_ms
         FROM invocations i
         JOIN agents a ON a.agent_id = i.agent_id
         WHERE (?1 IS NULL OR a.project_id = ?1)
           AND (?2 IS NULL OR i.agent_id = ?2)
           AND (?3 IS NULL OR i.run_id = ?3)
           AND (?4 IS NULL OR i.state = ?4)
         ORDER BY i.created_at_ms DESC, i.invocation_id ASC
         LIMIT ?5",
    )?;
    let rows = stmt.query_map(
        params![proj_str, agent_str, run_str, query.state, limit],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
            ))
        },
    )?;
    let mut out = Vec::new();
    for item in rows {
        let (
            inv_id,
            agent_id,
            session_id,
            project_id,
            run_id,
            state,
            wait_reason,
            admission_class,
            rev_i64,
            created_at_ms,
        ) = item?;
        out.push(InvocationSummaryRecord {
            invocation_id: inv_id.parse()?,
            agent_id: agent_id.parse()?,
            session_id: session_id.parse()?,
            project_id: project_id.map(|s| s.parse()).transpose()?,
            run_id: run_id.map(|s| s.parse()).transpose()?,
            state,
            wait_reason,
            admission_class,
            revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
            created_at_ms: TimestampMs::new(created_at_ms),
        });
    }
    Ok(out)
}

fn read_operation_conn(
    conn: &Connection,
    query: &GetOperationQuery,
) -> Result<OperationStatusRecord, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    let row = match &query.lookup {
        OperationLookupKey::ReceiptId { receipt_id } => conn
            .query_row(
                "SELECT receipt_id, command_id, request_id, actor_id, authority_generation,
                        command_type, aggregate_id, state, response_state, response_json,
                        first_event_seq, last_event_seq, committed_at_ms
                 FROM command_receipts
                 WHERE receipt_id = ?1",
                [receipt_id.to_string()],
                parse_operation_row,
            )
            .optional()?,
        OperationLookupKey::ActorCommand {
            actor_id,
            command_id,
        } => conn
            .query_row(
                "SELECT receipt_id, command_id, request_id, actor_id, authority_generation,
                        command_type, aggregate_id, state, response_state, response_json,
                        first_event_seq, last_event_seq, committed_at_ms
                 FROM command_receipts
                 WHERE actor_id = ?1 AND command_id = ?2",
                params![actor_id.as_str(), command_id.to_string()],
                parse_operation_row,
            )
            .optional()?,
        OperationLookupKey::RequestId { request_id } => conn
            .query_row(
                "SELECT receipt_id, command_id, request_id, actor_id, authority_generation,
                        command_type, aggregate_id, state, response_state, response_json,
                        first_event_seq, last_event_seq, committed_at_ms
                 FROM command_receipts
                 WHERE request_id = ?1
                 ORDER BY committed_at_ms DESC
                 LIMIT 1",
                [request_id.to_string()],
                parse_operation_row,
            )
            .optional()?,
    };
    let Some(parsed) = row else {
        return Err(StoreError::NotFound(
            "opération introuvable dans command_receipts".to_owned(),
        ));
    };
    let mut record = parsed?;
    record.lineage_status = if record.authority_generation == daemon.authority_generation {
        OperationLineageStatus::Current
    } else {
        OperationLineageStatus::Historical
    };
    Ok(record)
}

fn parse_operation_row(
    row: &Row<'_>,
) -> Result<Result<OperationStatusRecord, StoreError>, rusqlite::Error> {
    let receipt_str: String = row.get(0)?;
    let cmd_str: String = row.get(1)?;
    let req_str: String = row.get(2)?;
    let actor_str: String = row.get(3)?;
    let auth_str: String = row.get(4)?;
    let command_type: String = row.get(5)?;
    let aggregate_id: String = row.get(6)?;
    let state: String = row.get(7)?;
    let response_state: String = row.get(8)?;
    let response_json: Option<String> = row.get(9)?;
    let first_seq: Option<i64> = row.get(10)?;
    let last_seq: Option<i64> = row.get(11)?;
    let committed_at_ms: i64 = row.get(12)?;

    let parsed = (|| -> Result<OperationStatusRecord, StoreError> {
        let receipt = if response_state == "full" {
            response_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
        } else {
            None
        };
        Ok(OperationStatusRecord {
            receipt_id: receipt_str.parse()?,
            command_id: cmd_str.parse()?,
            request_id: req_str.parse()?,
            actor_id: ActorId::new(actor_str)?,
            authority_generation: auth_str.parse()?,
            lineage_status: OperationLineageStatus::Current,
            command_type,
            aggregate_id,
            state,
            response_state,
            first_event_seq: first_seq.map(|v| u64::try_from(v).unwrap_or(0)),
            last_event_seq: last_seq.map(|v| u64::try_from(v).unwrap_or(0)),
            committed_at_ms: TimestampMs::new(committed_at_ms),
            receipt,
        })
    })();
    Ok(parsed)
}

fn read_overview_conn(
    conn: &Connection,
    project_id: Option<ProjectId>,
) -> Result<OverviewRecord, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    let proj_str = project_id.map(|id| id.to_string());

    let (projects_total, projects_active): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN state = 'active' THEN 1 ELSE 0 END), 0)
         FROM projects WHERE (?1 IS NULL OR project_id = ?1)",
        [&proj_str],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (missions_total, missions_active, missions_blocked): (i64, i64, i64) = conn.query_row(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN state = 'active' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN state = 'blocked' THEN 1 ELSE 0 END), 0)
         FROM missions WHERE (?1 IS NULL OR project_id = ?1)",
        [&proj_str],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let (runs_total, runs_running, runs_paused, runs_blocked): (i64, i64, i64, i64) = conn
        .query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN r.state = 'running' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN r.state = 'paused' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN r.state = 'blocked' THEN 1 ELSE 0 END), 0)
             FROM workflow_runs r
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE (?1 IS NULL OR m.project_id = ?1)",
            [&proj_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let (alerts_active, alerts_blocking): (i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN state = 'active' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN state = 'active' AND blocking = 1 THEN 1 ELSE 0 END), 0)
         FROM alerts WHERE (?1 IS NULL OR project_id = ?1)",
        [&proj_str],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    let execution_pool = read_execution_pool_overview(conn)?;
    let recovery = read_recovery_overview(conn, proj_str.as_deref())?;

    Ok(OverviewRecord {
        project_id,
        daemon_mode: daemon.mode,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        projects_total: u64::try_from(projects_total).unwrap_or(0),
        projects_active: u64::try_from(projects_active).unwrap_or(0),
        missions_total: u64::try_from(missions_total).unwrap_or(0),
        missions_active: u64::try_from(missions_active).unwrap_or(0),
        missions_blocked: u64::try_from(missions_blocked).unwrap_or(0),
        runs_total: u64::try_from(runs_total).unwrap_or(0),
        runs_running: u64::try_from(runs_running).unwrap_or(0),
        runs_paused: u64::try_from(runs_paused).unwrap_or(0),
        runs_blocked: u64::try_from(runs_blocked).unwrap_or(0),
        alerts_active: u64::try_from(alerts_active).unwrap_or(0),
        alerts_blocking: u64::try_from(alerts_blocking).unwrap_or(0),
        execution_pool,
        recovery,
    })
}

fn read_execution_pool_overview(
    conn: &Connection,
) -> Result<Option<OverviewExecutionPoolSummary>, StoreError> {
    let row: Option<(String, i64, i64, i64, i64)> = conn
        .query_row(
            "SELECT pool_id, requested_limit, effective_limit, hard_limit, admissions_frozen
             FROM capacity_pools
             WHERE pool_kind = 'execution'
             LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((pool_id, requested, effective, hard, frozen)) = row else {
        return Ok(None);
    };
    let active_res: i64 = conn.query_row(
        "SELECT COALESCE(SUM(amount), 0) FROM capacity_reservations
         WHERE pool_id = ?1 AND state IN ('held', 'reconciling')",
        [&pool_id],
        |r| r.get(0),
    )?;
    Ok(Some(OverviewExecutionPoolSummary {
        requested_limit: u32::try_from(requested).unwrap_or(0),
        effective_limit: u32::try_from(effective).unwrap_or(0),
        hard_limit: u32::try_from(hard).unwrap_or(50),
        admissions_frozen: frozen != 0,
        active_reservations_count: u64::try_from(active_res).unwrap_or(0),
    }))
}

fn read_recovery_overview(
    conn: &Connection,
    proj_str: Option<&str>,
) -> Result<OverviewRecoverySummary, StoreError> {
    let (frozen_scopes_count, global_freeze_cnt): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN global_freeze = 1 THEN 1 ELSE 0 END), 0)
         FROM recovery_scope_freezes
         WHERE state = 'frozen'
           AND (
               ?1 IS NULL
               OR global_freeze = 1
               OR scope_id = ?1
               OR scope_id IN (
                   SELECT r.run_id
                   FROM workflow_runs r
                   JOIN missions m ON m.mission_id = r.mission_id
                   WHERE m.project_id = ?1
               )
           )",
        [proj_str],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let unresolved_actions_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM actions
         WHERE state = 'outcome_unknown' AND (?1 IS NULL OR project_id = ?1)",
        [proj_str],
        |r| r.get(0),
    )?;
    let latest: Option<(String, String)> = conn
        .query_row(
            "SELECT recovery_id, state FROM recovery_reports
             ORDER BY updated_at_ms DESC, recovery_id DESC
             LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (latest_recovery_id, latest_recovery_state) = match latest {
        Some((id, st)) => (Some(id), Some(RecoveryReportState::parse(&st)?)),
        None => (None, None),
    };
    Ok(OverviewRecoverySummary {
        frozen_scopes_count: u64::try_from(frozen_scopes_count).unwrap_or(0),
        global_freeze_active: global_freeze_cnt > 0,
        unresolved_actions_count: u64::try_from(unresolved_actions_count).unwrap_or(0),
        latest_recovery_id,
        latest_recovery_state,
    })
}

fn discover_terminals_conn(
    conn: &Connection,
    query: &DiscoverTerminalsQuery,
    limit: i64,
) -> Result<Vec<TerminalDiscoveryRecord>, StoreError> {
    let proj_str = query.project_id.map(|id| id.to_string());
    let mission_str = query.mission_id.map(|id| id.to_string());
    let reusable_flag = i64::from(query.reusable_only);
    let mut stmt = conn.prepare(
        "SELECT t.terminal_id, t.process_id, p.process_run_uuid, m.project_id, t.mission_id,
                t.purpose_key, t.state, p.state, t.lease_id, l.state, t.control_revision,
                t.rows, t.cols
         FROM terminal_sessions t
         JOIN processes p ON p.process_id = t.process_id
         JOIN missions m ON m.mission_id = t.mission_id
         JOIN resource_leases l ON l.lease_id = t.lease_id
         WHERE (?1 IS NULL OR m.project_id = ?1)
           AND (?2 IS NULL OR t.mission_id = ?2)
           AND (?3 IS NULL OR t.purpose_key = ?3)
           AND (?4 = 0 OR t.state IN ('preparing', 'ready', 'busy', 'detached'))
         ORDER BY t.terminal_id ASC
         LIMIT ?5",
    )?;
    let rows = stmt.query_map(
        params![
            proj_str,
            mission_str,
            query.purpose_key,
            reusable_flag,
            limit
        ],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, i64>(11)?,
                r.get::<_, i64>(12)?,
            ))
        },
    )?;
    let mut out = Vec::new();
    for item in rows {
        let (
            term_id,
            process_str,
            proc_run_uuid,
            project_str,
            miss_id,
            purpose_key,
            terminal_state,
            process_state,
            lease_id,
            lease_state,
            ctrl_rev,
            rows_i64,
            cols_i64,
        ) = item?;
        out.push(TerminalDiscoveryRecord {
            terminal_id: term_id.parse()?,
            process_id: process_str.parse()?,
            process_run_uuid: proc_run_uuid.parse()?,
            project_id: project_str.parse()?,
            mission_id: miss_id.parse()?,
            purpose_key,
            terminal_state,
            process_state,
            lease_id,
            lease_state,
            control_revision: Revision::new(u64::try_from(ctrl_rev).unwrap_or(0)),
            rows: u16::try_from(rows_i64).unwrap_or(0),
            cols: u16::try_from(cols_i64).unwrap_or(0),
        });
    }
    Ok(out)
}

fn read_process_conn(
    conn: &Connection,
    process_id: ProcessId,
) -> Result<ProcessRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT p.process_id, p.action_id, a.revision, p.process_run_uuid,
                    p.authority_generation, p.host_id, p.pid, p.pgid, p.boot_identity,
                    p.start_identity, p.identity_backend, p.owner_uid, p.cwd_ref, p.worktree_id,
                    p.state, p.last_observed_at_ms, p.exit_code, p.exit_signal
             FROM processes p
             JOIN actions a ON a.action_id = p.action_id
             WHERE p.process_id = ?1",
            [process_id.to_string()],
            parse_process_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "processus introuvable : {process_id}"
        ))),
    }
}

fn list_processes_conn(
    conn: &Connection,
    query: &ListProcessesQuery,
    limit: i64,
) -> Result<Vec<ProcessRecord>, StoreError> {
    let auth_str = query.authority_generation.map(|id| id.to_string());
    let wt_str = query.worktree_id.map(|id| id.to_string());
    let act_str = query.action_id.map(|id| id.to_string());
    let mut stmt = conn.prepare(
        "SELECT p.process_id, p.action_id, a.revision, p.process_run_uuid,
                p.authority_generation, p.host_id, p.pid, p.pgid, p.boot_identity,
                p.start_identity, p.identity_backend, p.owner_uid, p.cwd_ref, p.worktree_id,
                p.state, p.last_observed_at_ms, p.exit_code, p.exit_signal
         FROM processes p
         JOIN actions a ON a.action_id = p.action_id
         WHERE (?1 IS NULL OR p.state = ?1)
           AND (?2 IS NULL OR p.authority_generation = ?2)
           AND (?3 IS NULL OR p.worktree_id = ?3)
           AND (?4 IS NULL OR p.action_id = ?4)
         ORDER BY p.last_observed_at_ms DESC, p.process_id ASC
         LIMIT ?5",
    )?;
    let rows = stmt.query_map(
        params![query.state, auth_str, wt_str, act_str, limit],
        parse_process_row,
    )?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item??);
    }
    Ok(out)
}

fn parse_process_row(row: &Row<'_>) -> Result<Result<ProcessRecord, StoreError>, rusqlite::Error> {
    let proc_str: String = row.get(0)?;
    let act_str: String = row.get(1)?;
    let act_rev_i64: i64 = row.get(2)?;
    let run_uuid_str: String = row.get(3)?;
    let auth_str: String = row.get(4)?;
    let host_id: Option<String> = row.get(5)?;
    let pid: Option<i64> = row.get(6)?;
    let process_group_id: Option<i64> = row.get(7)?;
    let boot_identity: Option<String> = row.get(8)?;
    let start_identity: Option<String> = row.get(9)?;
    let identity_backend: String = row.get(10)?;
    let owner_uid: i64 = row.get(11)?;
    let cwd_ref: String = row.get(12)?;
    let worktree_str: Option<String> = row.get(13)?;
    let state: String = row.get(14)?;
    let last_observed_at_ms: i64 = row.get(15)?;
    let exit_code: Option<i64> = row.get(16)?;
    let exit_signal: Option<i64> = row.get(17)?;

    let parsed = (|| -> Result<ProcessRecord, StoreError> {
        Ok(ProcessRecord {
            process_id: proc_str.parse()?,
            action_id: act_str.parse()?,
            action_revision: Revision::new(u64::try_from(act_rev_i64).unwrap_or(0)),
            process_run_uuid: run_uuid_str.parse()?,
            authority_generation: auth_str.parse()?,
            host_id,
            pid: pid.and_then(|v| u32::try_from(v).ok()),
            pgid: process_group_id.and_then(|v| u32::try_from(v).ok()),
            boot_identity,
            start_identity,
            identity_backend,
            owner_uid: u32::try_from(owner_uid).unwrap_or(0),
            cwd_ref,
            worktree_id: worktree_str.map(|s| s.parse()).transpose()?,
            state,
            last_observed_at_ms: TimestampMs::new(last_observed_at_ms),
            exit_code: exit_code.and_then(|v| i32::try_from(v).ok()),
            exit_signal: exit_signal.and_then(|v| i32::try_from(v).ok()),
        })
    })();
    Ok(parsed)
}

// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle F019 : automatisations réutilisables, révisions de données
//! immuables adressées par contenu et points de contrôle de supervision bornée.
//!
//! Fournit également les helpers `pub(crate)` partagés d'idempotence, de contrôle de lignée
//! d'autorité (`REQ-REC-005`/`007`) et d'écriture d'événements/reçus pour les modules Wave 2F.

mod data_validation;
pub use data_validation::AutomationDataRevisionValidationRecord;

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, InvocationId, ProjectId, ReceiptId, RequestId,
    Revision, RunId, Sequence, Sha256Digest, StepId, TimestampMs,
};
use unleash_protocol::{CommandReceipt, EventCursor, ReasonCode, ReceiptState, canonical_sha256};
use uuid::Uuid;

use crate::commands::{
    AggregateKind, DaemonStateRow, ensure_command_write_mode, ensure_scope_not_frozen_tx,
    read_daemon_state_tx,
};
use crate::config::{StoreConfig, WriteCriticality};
use crate::error::StoreError;
use crate::objects::{
    PrepareObjectRequest, PreparedObjectHandle, PublishObjectReferenceRequest,
    tx_publish_object_reference, tx_release_pin, verify_object_file_before_publish,
};
use crate::store::{SnapshotProjection, UnleashStore};

const MAX_AUTOMATION_DATA_BYTES: usize = 10 * 1024 * 1024;
const DEFAULT_SEARCH_LIMIT: u32 = 50;
const MAX_SEARCH_LIMIT: u32 = 200;

/// Origine de création d'un brouillon d'automatisation (`automation_drafts.origin_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationOriginKind {
    /// Création manuelle explicite.
    Manual,
    /// Création issue d'un apprentissage (`LearnAutomation`).
    Learn,
    /// Création issue d'une réparation (`RepairAutomation`).
    Repair,
    /// Brouillon dérivé d'un artefact existant.
    Derived,
}

impl AutomationOriginKind {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Learn => "learn",
            Self::Repair => "repair",
            Self::Derived => "derived",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "manual" => Ok(Self::Manual),
            "learn" => Ok(Self::Learn),
            "repair" => Ok(Self::Repair),
            "derived" => Ok(Self::Derived),
            other => Err(StoreError::InvariantViolation(format!(
                "origin_kind d'automatisation inconnu : '{other}'"
            ))),
        }
    }
}

/// État d'un brouillon d'automatisation (`automation_drafts.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationDraftState {
    /// Brouillon en cours d'édition.
    Draft,
    /// Brouillon validé avec rapport durable.
    Validated,
    /// Brouillon publié (figé).
    Published,
    /// Brouillon archivé (figé).
    Archived,
}

impl AutomationDraftState {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Validated => "validated",
            Self::Published => "published",
            Self::Archived => "archived",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "draft" => Ok(Self::Draft),
            "validated" => Ok(Self::Validated),
            "published" => Ok(Self::Published),
            "archived" => Ok(Self::Archived),
            other => Err(StoreError::InvariantViolation(format!(
                "état automation_drafts inconnu : '{other}'"
            ))),
        }
    }
}

/// Mode d'exécution publiable d'une automatisation (`replay` ou `supervised`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationMode {
    /// Exécution mécanique sans modèle (`model_policy = forbidden`).
    Replay,
    /// Exécution supervisée par blocs (`model_policy = allowed_bounded`).
    Supervised,
}

impl AutomationMode {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Replay => "replay",
            Self::Supervised => "supervised",
        }
    }

    fn parse_publishable(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "replay" => Ok(Self::Replay),
            "supervised" => Ok(Self::Supervised),
            other => Err(contract_err(
                ReasonCode::AutomationModePolicyMismatch,
                format!("mode d'automatisation non publiable : '{other}'"),
            )),
        }
    }
}

/// Politique modèle d'une automatisation (`forbidden` ou `allowed_bounded`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationModelPolicy {
    /// Aucun appel modèle autorisé (obligatoire pour `replay`).
    Forbidden,
    /// Appels modèle bornés aux checkpoints de supervision (obligatoire pour `supervised`).
    AllowedBounded,
}

impl AutomationModelPolicy {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::AllowedBounded => "allowed_bounded",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "forbidden" => Ok(Self::Forbidden),
            "allowed_bounded" => Ok(Self::AllowedBounded),
            other => Err(contract_err(
                ReasonCode::AutomationModePolicyMismatch,
                format!("politique modèle d'automatisation invalide : '{other}'"),
            )),
        }
    }
}

/// Catégorie de cible évaluée (`automation_evaluations.target_category`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationTargetCategory {
    /// Simulation pure sans effet externe.
    Simulation,
    /// Jeu de fixtures locales.
    Fixture,
    /// Service de test isolé.
    TestService,
    /// Cible réelle soumise au broker et au mandat.
    Live,
}

impl AutomationTargetCategory {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Simulation => "simulation",
            Self::Fixture => "fixture",
            Self::TestService => "test_service",
            Self::Live => "live",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "simulation" => Ok(Self::Simulation),
            "fixture" => Ok(Self::Fixture),
            "test_service" => Ok(Self::TestService),
            "live" => Ok(Self::Live),
            other => Err(StoreError::InvariantViolation(format!(
                "target_category inconnu : '{other}'"
            ))),
        }
    }
}

/// État d'une évaluation d'automatisation (`automation_evaluations.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationEvaluationState {
    /// Préparée.
    Prepared,
    /// En cours d'exécution.
    Running,
    /// Qualification réussie.
    Passed,
    /// Qualification échouée.
    Failed,
    /// Résultat non concluant.
    Inconclusive,
    /// Évaluation annulée.
    Cancelled,
}

impl AutomationEvaluationState {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Inconclusive => "inconclusive",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "prepared" => Ok(Self::Prepared),
            "running" => Ok(Self::Running),
            "passed" => Ok(Self::Passed),
            "failed" => Ok(Self::Failed),
            "inconclusive" => Ok(Self::Inconclusive),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(StoreError::InvariantViolation(format!(
                "état automation_evaluations inconnu : '{other}'"
            ))),
        }
    }
}

/// Statut d'observation sur un point de contrôle de supervision (`supervision_checkpoints`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisionObservationStatus {
    /// Effet observé durablement.
    Observed,
    /// Issue inconnue (impose `safe_to_continue = false`).
    Unknown,
    /// Échec attendu documenté par l'oracle.
    ExpectedFailure,
}

impl SupervisionObservationStatus {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Unknown => "unknown",
            Self::ExpectedFailure => "expected_failure",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "observed" => Ok(Self::Observed),
            "unknown" => Ok(Self::Unknown),
            "expected_failure" => Ok(Self::ExpectedFailure),
            other => Err(StoreError::InvariantViolation(format!(
                "observation_status inconnu : '{other}'"
            ))),
        }
    }
}

/// Décision prise sur un point de contrôle de supervision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisionDecision {
    /// Poursuivre l'exécution (uniquement si `safe_to_continue = true`).
    Continue,
    /// Lancer une réconciliation explicite.
    Reconcile,
    /// Demander une correction.
    Correct,
    /// Escalader vers un opérateur humain ou arbitre.
    Escalate,
}

impl SupervisionDecision {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Reconcile => "reconcile",
            Self::Correct => "correct",
            Self::Escalate => "escalate",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "continue" => Ok(Self::Continue),
            "reconcile" => Ok(Self::Reconcile),
            "correct" => Ok(Self::Correct),
            "escalate" => Ok(Self::Escalate),
            other => Err(StoreError::InvariantViolation(format!(
                "décision supervision inconnue : '{other}'"
            ))),
        }
    }
}

/// État d'un point de contrôle de supervision (`supervision_checkpoints.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisionCheckpointState {
    /// Point ouvert.
    Open,
    /// En attente d'une décision de supervision.
    AwaitingSupervision,
    /// Décision rendue.
    Decided,
    /// Bloqué (escalade ou incertitude non levée).
    Blocked,
    /// Clôturé.
    Closed,
}

impl SupervisionCheckpointState {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::AwaitingSupervision => "awaiting_supervision",
            Self::Decided => "decided",
            Self::Blocked => "blocked",
            Self::Closed => "closed",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "open" => Ok(Self::Open),
            "awaiting_supervision" => Ok(Self::AwaitingSupervision),
            "decided" => Ok(Self::Decided),
            "blocked" => Ok(Self::Blocked),
            "closed" => Ok(Self::Closed),
            other => Err(StoreError::InvariantViolation(format!(
                "état supervision_checkpoints inconnu : '{other}'"
            ))),
        }
    }
}

/// Source de contenu adressé par contenu (`object_records`) pour `ImportAutomationData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationDataContent {
    /// Référence un objet déjà `live` dans `object_records`.
    ExistingLiveObject {
        /// Empreinte SHA-256 de l'objet `live`.
        content_hash: Sha256Digest,
    },
    /// Octets bruts bornés (<= 10 Mio) préparés hors transaction et publiés atomiquement dans le CAS.
    RawBytes {
        /// Contenu brut importé.
        bytes: Vec<u8>,
        /// Type média (`text/csv`, `application/json`, etc.).
        media_type: String,
    },
}

/// Spécification d'un mode lors de `PublishAutomationVersion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationModePublicationSpec {
    /// Nom du mode demandé (`replay` ou `supervised` uniquement).
    pub automation_mode: String,
    /// Version de workflow associée au mode.
    pub workflow_version_id: String,
    /// Politique modèle associée (`forbidden` pour `replay`, `allowed_bounded` pour `supervised`).
    pub model_policy: String,
    /// Empreinte du manifeste driver dans `object_records`.
    pub driver_manifest_hash: Sha256Digest,
    /// Empreinte du manifeste contrat dans `object_records`.
    pub contract_manifest_hash: Sha256Digest,
}

/// Requête `CreateAutomationDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAutomationDraftRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée par la commande (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Identifiant du nouveau brouillon.
    pub draft_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant logique de l'entrée d'automatisation.
    pub entry_id: String,
    /// Origine du brouillon (`manual` ou `derived`).
    pub origin_kind: AutomationOriginKind,
    /// Version source éventuelle.
    pub source_automation_version_id: Option<String>,
    /// Run source éventuel.
    pub source_run_id: Option<RunId>,
    /// Reçu de découverte préalable éventuel.
    pub discovery_receipt_id: Option<String>,
    /// Invocation de conception éventuelle.
    pub design_invocation_id: Option<InvocationId>,
    /// Empreinte SHA-256 du contenu `live` dans `object_records`.
    pub content_hash: Sha256Digest,
    /// Liste des modes envisagés pour le brouillon.
    pub supported_modes: Vec<String>,
    /// Principal créateur actif.
    pub created_by_principal_id: String,
}

/// Requête `SaveAutomationDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveAutomationDraftRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Brouillon ciblé.
    pub draft_id: String,
    /// Révision attendue pour concurrence optimiste.
    pub expected_revision: Revision,
    /// Nouvelle empreinte SHA-256 `live`.
    pub content_hash: Sha256Digest,
    /// Modes supportés mis à jour.
    pub supported_modes: Vec<String>,
}

/// Requête `LearnAutomation` (produit un nouveau brouillon `origin_kind = 'learn'`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearnAutomationRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Identifiant du nouveau brouillon issu de l'apprentissage.
    pub draft_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant logique de l'automatisation.
    pub entry_id: String,
    /// Run source éventuel.
    pub source_run_id: Option<RunId>,
    /// Reçu de découverte éventuel.
    pub discovery_receipt_id: Option<String>,
    /// Invocation de conception associée.
    pub design_invocation_id: Option<InvocationId>,
    /// Empreinte SHA-256 `live` du brouillon appris.
    pub content_hash: Sha256Digest,
    /// Modes candidats proposés.
    pub supported_modes: Vec<String>,
    /// Principal créateur actif.
    pub created_by_principal_id: String,
}

/// Requête `RepairAutomation` (crée un brouillon `origin_kind = 'repair'` sans muter la version publiée).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairAutomationRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Identifiant du nouveau brouillon de réparation.
    pub draft_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant logique de l'automatisation.
    pub entry_id: String,
    /// Version publiée source à réparer (conservée intacte).
    pub source_automation_version_id: String,
    /// Run incident éventuel.
    pub source_run_id: Option<RunId>,
    /// Invocation de conception éventuelle.
    pub design_invocation_id: Option<InvocationId>,
    /// Empreinte SHA-256 `live` du brouillon de réparation.
    pub content_hash: Sha256Digest,
    /// Modes supportés proposés.
    pub supported_modes: Vec<String>,
    /// Principal créateur actif.
    pub created_by_principal_id: String,
}

/// Requête `ValidateAutomationDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateAutomationDraftRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Brouillon validé.
    pub draft_id: String,
    /// Révision attendue du brouillon.
    pub expected_draft_revision: Revision,
    /// Identifiant attribué au rapport dans `evaluation_reports`.
    pub evaluation_report_id: String,
    /// Contrôles exigés (JSON sérialisé dans `evaluation_reports.required_checks`).
    pub required_checks: Value,
    /// Politique de juge déterministe appliquée.
    pub judge_policy: String,
    /// Résultat synthétique (`passed`/`valid` si `passed = true`, autre sinon).
    pub result: String,
    /// Indique si le brouillon passe à l'état `validated`.
    pub passed: bool,
    /// Empreinte SHA-256 du rapport d'évaluation.
    pub report_content_hash: Sha256Digest,
}

/// Requête `EvaluateAutomationDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluateAutomationDraftRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Identifiant unique de l'évaluation.
    pub evaluation_id: String,
    /// Brouillon évalué.
    pub draft_id: String,
    /// Révision exacte du brouillon.
    pub draft_revision: Revision,
    /// Empreinte du candidat exact évalué.
    pub candidate_content_hash: Sha256Digest,
    /// Version de workflow de qualification utilisée.
    pub qualification_workflow_version_id: String,
    /// Run d'évaluation (`workflow_runs.purpose = 'evaluation'`).
    pub evaluation_run_id: RunId,
    /// Révision de données utilisée éventuellement.
    pub data_revision_id: Option<String>,
    /// Mode évalué (`replay` ou `supervised`).
    pub automation_mode: AutomationMode,
    /// Politique modèle associée.
    pub model_policy: AutomationModelPolicy,
    /// Catégorie de cible évaluée.
    pub target_category: AutomationTargetCategory,
    /// Référence exacte de la cible.
    pub target_ref: String,
    /// Rapport d'évaluation optionnel existant dans `evaluation_reports`.
    pub evaluation_report_id: Option<String>,
    /// Nombre de dispatchs modèle observés (doit valoir `0` en `replay`).
    pub model_dispatch_count: u64,
    /// Nombre de tentatives d'appel modèle refusées.
    pub model_denied_attempt_count: u64,
    /// État de l'évaluation.
    pub state: AutomationEvaluationState,
    /// Limitations explicites de l'évaluation.
    pub limitations: Vec<String>,
    /// Horodatage de fin éventuel.
    pub completed_at_ms: Option<TimestampMs>,
}

/// Requête `PublishAutomationVersion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishAutomationVersionRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Brouillon validé et évalué à publier.
    pub draft_id: String,
    /// Révision exacte attendue du brouillon.
    pub expected_draft_revision: Revision,
    /// Identifiant de la nouvelle `automation_versions`.
    pub automation_version_id: String,
    /// Identifiant de la nouvelle `registry_versions`.
    pub registry_version_id: String,
    /// Portée de registre (`global`, `project`, `repository`).
    pub scope_kind: String,
    /// Clé de propriétaire de portée (`global` ou identifiant projet/dépôt).
    pub scope_owner_key: String,
    /// Dernière version précédemment publiée attendue (`0` pour une première publication).
    pub expected_previous_version: u32,
    /// Empreinte du schéma de paramètres.
    pub parameter_schema_hash: Sha256Digest,
    /// Principal auteur actif.
    pub author_principal_id: String,
    /// Reçu de découverte préalable.
    pub discovery_receipt_id: String,
    /// Modes publiables (`replay` et/ou `supervised` uniquement).
    pub modes: Vec<AutomationModePublicationSpec>,
}

/// Requête `ImportAutomationData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportAutomationDataRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Identifiant unique de la révision de données immuable.
    pub data_revision_id: String,
    /// Liaison source dans `source_bindings`.
    pub source_binding_id: String,
    /// Révision parente en cas de correction de données.
    pub parent_data_revision_id: Option<String>,
    /// Provenance de correction éventuelle.
    pub correction_provenance_ref: Option<String>,
    /// Empreinte du schéma de données.
    pub schema_hash: Sha256Digest,
    /// Empreinte du profil de parsing.
    pub parser_profile_hash: Sha256Digest,
    /// Contenu stocké dans le CAS `object_records`.
    pub content: AutomationDataContent,
    /// Nombre de lignes importées.
    pub row_count: u64,
}

/// Requête `ValidateAutomationData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateAutomationDataRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Révision de données immuable cible (`validation_report_id` doit être `NULL`).
    pub data_revision_id: String,
    /// Identifiant attribué au rapport dans `evaluation_reports`.
    pub evaluation_report_id: String,
    /// Contrôles exigés.
    pub required_checks: Value,
    /// Politique de juge déterministe.
    pub judge_policy: String,
    /// Résultat synthétique.
    pub result: String,
    /// Empreinte SHA-256 du rapport.
    pub report_content_hash: Sha256Digest,
}

/// Requête `DeprecateAutomationVersion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeprecateAutomationVersionRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Version d'automatisation ciblée.
    pub automation_version_id: String,
    /// Révision attendue de `registry_entries`.
    pub expected_registry_revision: Revision,
    /// Motif de dépréciation.
    pub reason: String,
}

/// Requête `RevokeAutomationVersion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeAutomationVersionRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Version d'automatisation ciblée.
    pub automation_version_id: String,
    /// Révision attendue de `registry_entries`.
    pub expected_registry_revision: Revision,
    /// Motif de révocation.
    pub reason: String,
}

/// Requête d'enregistrement d'un point de contrôle de supervision (`supervision_checkpoints`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordSupervisionCheckpointRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Identifiant unique du checkpoint.
    pub checkpoint_id: String,
    /// Run parent (`operational` ou `evaluation`).
    pub run_id: RunId,
    /// Étape parente dans ce run.
    pub step_id: StepId,
    /// Nom fonctionnel du checkpoint.
    pub checkpoint_name: String,
    /// Ordinal strictement positif dans `(run_id, step_id)`.
    pub ordinal: u64,
    /// Statut d'observation (`unknown` impose `safe_to_continue = false`).
    pub observation_status: SupervisionObservationStatus,
    /// Indique s'il est sûr de poursuivre.
    pub safe_to_continue: bool,
    /// État d'effet observé.
    pub effect_state: String,
    /// Preuve d'observation éventuelle dans `evidence`.
    pub observation_evidence_id: Option<String>,
    /// Invocation de supervision associée éventuellement (interdite en mode `replay`).
    pub supervisor_invocation_id: Option<InvocationId>,
}

/// Requête de décision sur un point de contrôle de supervision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecideSupervisionCheckpointRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Lignée d'autorité épinglée.
    pub authority_generation: AuthorityGeneration,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Identifiant du checkpoint ciblé.
    pub checkpoint_id: String,
    /// Révision attendue pour concurrence optimiste.
    pub expected_revision: Revision,
    /// Décision prise (`continue` interdit si `safe_to_continue = false`).
    pub decision: SupervisionDecision,
    /// Justification explicite non vide.
    pub decision_reason: String,
    /// Référence éventuelle de bundle de preuves.
    pub decision_evidence_bundle_id: Option<String>,
    /// Invocation de supervision éventuelle.
    pub supervisor_invocation_id: Option<InvocationId>,
}

/// Critères de recherche `SearchAutomations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchAutomationsQuery {
    /// Filtre optionnel sur `scope_kind` (`global`, `project`, `repository`).
    pub scope_kind: Option<String>,
    /// Filtre optionnel sur `scope_owner_key`.
    pub scope_owner_key: Option<String>,
    /// Filtre optionnel sur un mode publié (`replay` ou `supervised`).
    pub mode: Option<AutomationMode>,
    /// Filtre optionnel sur `publication_state` (`published`, `deprecated`, `revoked`).
    pub publication_state: Option<String>,
    /// Sous-chaîne optionnelle sur `entry_id` ou `automation_version_id` (métacaractères échappés).
    pub text_query: Option<String>,
    /// Borne maximale de résultats (`1..=200`, défaut `50`).
    pub limit: Option<u32>,
}

/// Projection d'un brouillon d'automatisation (`automation_drafts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationDraftRecord {
    /// Identifiant du brouillon.
    pub draft_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Identifiant logique de l'automatisation.
    pub entry_id: String,
    /// Origine du brouillon.
    pub origin_kind: AutomationOriginKind,
    /// Version publiée source éventuelle.
    pub source_automation_version_id: Option<String>,
    /// Run source éventuel.
    pub source_run_id: Option<RunId>,
    /// Reçu de découverte éventuel.
    pub discovery_receipt_id: Option<String>,
    /// Invocation de conception éventuelle.
    pub design_invocation_id: Option<InvocationId>,
    /// Empreinte SHA-256 du contenu.
    pub content_hash: Sha256Digest,
    /// Modes déclarés sur le brouillon.
    pub supported_modes: Vec<String>,
    /// Rapport de validation attaché éventuellement.
    pub validation_report_id: Option<String>,
    /// État courant du brouillon.
    pub state: AutomationDraftState,
    /// Révision courante.
    pub revision: Revision,
    /// Principal créateur.
    pub created_by_principal_id: String,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière mise à jour.
    pub updated_at_ms: TimestampMs,
}

/// Résultat d'une mutation de brouillon d'automatisation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationDraftCommit {
    /// Brouillon persisté.
    pub draft: AutomationDraftRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si ce résultat provient d'un rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'un rapport d'évaluation (`evaluation_reports`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationReportRecord {
    /// Identifiant du rapport.
    pub evaluation_report_id: String,
    /// Type de sujet évalué.
    pub subject_kind: String,
    /// Identifiant du sujet évalué.
    pub subject_id: String,
    /// Contrôles requis sérialisés.
    pub required_checks: String,
    /// Politique de juge.
    pub judge_policy: String,
    /// Résultat synthétique.
    pub result: String,
    /// Empreinte SHA-256 du rapport.
    pub content_hash: Sha256Digest,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

/// Résultat de `ValidateAutomationDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationValidationCommit {
    /// Brouillon mis à jour.
    pub draft: AutomationDraftRecord,
    /// Rapport durable créé dans `evaluation_reports`.
    pub report: EvaluationReportRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'une évaluation d'automatisation (`automation_evaluations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationEvaluationRecord {
    /// Identifiant de l'évaluation.
    pub evaluation_id: String,
    /// Brouillon évalué.
    pub draft_id: String,
    /// Révision exacte du brouillon.
    pub draft_revision: Revision,
    /// Empreinte du candidat.
    pub candidate_content_hash: Sha256Digest,
    /// Version du workflow de qualification.
    pub qualification_workflow_version_id: String,
    /// Run d'évaluation (`purpose = 'evaluation'`).
    pub evaluation_run_id: RunId,
    /// Révision de données utilisée éventuellement.
    pub data_revision_id: Option<String>,
    /// Mode évalué.
    pub automation_mode: AutomationMode,
    /// Politique modèle appliquée.
    pub model_policy: AutomationModelPolicy,
    /// Catégorie de cible.
    pub target_category: AutomationTargetCategory,
    /// Référence exacte de la cible.
    pub target_ref: String,
    /// Rapport d'évaluation lié éventuellement.
    pub evaluation_report_id: Option<String>,
    /// Nombre de dispatchs modèle effectués.
    pub model_dispatch_count: u64,
    /// Nombre de tentatives d'appel modèle refusées.
    pub model_denied_attempt_count: u64,
    /// État de l'évaluation.
    pub state: AutomationEvaluationState,
    /// Limites déclarées.
    pub limitations: Vec<String>,
    /// Reçu de commande causal.
    pub command_receipt_id: ReceiptId,
    /// Révision de l'enregistrement.
    pub revision: Revision,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
    /// Horodatage de fin éventuel.
    pub completed_at_ms: Option<TimestampMs>,
}

/// Résultat de `EvaluateAutomationDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationEvaluationCommit {
    /// Évaluation persistée.
    pub evaluation: AutomationEvaluationRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'un mode publié (`automation_version_modes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationVersionModeRecord {
    /// Identifiant de la version d'automatisation.
    pub automation_version_id: String,
    /// Mode publié (`replay` ou `supervised`).
    pub automation_mode: AutomationMode,
    /// Version de workflow associée.
    pub workflow_version_id: String,
    /// Politique modèle dérivée du mode.
    pub model_policy: AutomationModelPolicy,
    /// Empreinte du manifeste driver.
    pub driver_manifest_hash: Sha256Digest,
    /// Empreinte du manifeste contrat.
    pub contract_manifest_hash: Sha256Digest,
}

/// Projection d'une version d'automatisation publiée (`automation_versions` + `registry_versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationVersionRecord {
    /// Identifiant de la version d'automatisation.
    pub automation_version_id: String,
    /// Identifiant de la version de registre liée.
    pub registry_version_id: String,
    /// Portée de registre.
    pub scope_kind: String,
    /// Clé de propriétaire de portée.
    pub scope_owner_key: String,
    /// Identifiant logique de l'automatisation.
    pub entry_id: String,
    /// Numéro de version monotone (>= 1).
    pub version: u32,
    /// État de publication (`published`, `deprecated`, `revoked`).
    pub publication_state: String,
    /// Empreinte du schéma de paramètres.
    pub parameter_schema_hash: Sha256Digest,
    /// Empreinte du contenu immuable.
    pub content_hash: Sha256Digest,
    /// Modes publiés pour cette version.
    pub modes: Vec<AutomationVersionModeRecord>,
    /// Horodatage de publication.
    pub published_at_ms: TimestampMs,
}

/// Résultat de `PublishAutomationVersion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationVersionCommit {
    /// Version publiée complète avec ses modes.
    pub version: AutomationVersionRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Résultat de `DeprecateAutomationVersion` ou `RevokeAutomationVersion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationVersionLifecycleCommit {
    /// Identifiant de la version d'automatisation.
    pub automation_version_id: String,
    /// Identifiant de la version de registre.
    pub registry_version_id: String,
    /// Nouvel état de publication (`deprecated` ou `revoked`).
    pub publication_state: String,
    /// Nouvelle révision de l'entrée de registre.
    pub registry_revision: Revision,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'une révision de données immuable (`automation_data_revisions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationDataRevisionRecord {
    /// Identifiant unique de la révision.
    pub data_revision_id: String,
    /// Liaison source dans `source_bindings`.
    pub source_binding_id: String,
    /// Révision parente éventuelle.
    pub parent_data_revision_id: Option<String>,
    /// Provenance de correction éventuelle.
    pub correction_provenance_ref: Option<String>,
    /// Empreinte du schéma.
    pub schema_hash: Sha256Digest,
    /// Empreinte du profil de parsing.
    pub parser_profile_hash: Sha256Digest,
    /// Empreinte CAS dans `object_records`.
    pub content_hash: Sha256Digest,
    /// Nombre de lignes importées.
    pub row_count: u64,
    /// Reçu de commande d'import.
    pub validation_receipt_id: ReceiptId,
    /// Rapport de validation attaché une unique fois (ou `None`).
    pub validation_report_id: Option<String>,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

/// Résultat de `ImportAutomationData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationDataRevisionCommit {
    /// Révision de données persistée.
    pub revision: AutomationDataRevisionRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Résultat de `ValidateAutomationData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationDataValidationCommit {
    /// Révision de données avec `validation_report_id` attaché.
    pub revision: AutomationDataRevisionRecord,
    /// Rapport durable créé dans `evaluation_reports`.
    pub report: EvaluationReportRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'un point de contrôle de supervision (`supervision_checkpoints`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisionCheckpointRecord {
    /// Identifiant du checkpoint.
    pub checkpoint_id: String,
    /// Run parent (`operational` ou `evaluation`).
    pub run_id: RunId,
    /// Étape parente.
    pub step_id: StepId,
    /// Nom du checkpoint.
    pub checkpoint_name: String,
    /// Ordinal dans `(run_id, step_id)`.
    pub ordinal: u64,
    /// Statut d'observation.
    pub observation_status: SupervisionObservationStatus,
    /// Sûreté de continuation.
    pub safe_to_continue: bool,
    /// État d'effet.
    pub effect_state: String,
    /// Preuve d'observation éventuelle.
    pub observation_evidence_id: Option<String>,
    /// Invocation de supervision éventuelle.
    pub supervisor_invocation_id: Option<InvocationId>,
    /// Décision prise éventuellement.
    pub decision: Option<SupervisionDecision>,
    /// Motif de décision éventuel.
    pub decision_reason: Option<String>,
    /// Bundle de preuves de décision éventuel.
    pub decision_evidence_bundle_id: Option<String>,
    /// État du checkpoint.
    pub state: SupervisionCheckpointState,
    /// Révision courante.
    pub revision: Revision,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
    /// Horodatage de décision éventuel.
    pub decided_at_ms: Option<TimestampMs>,
    /// Identifiant UUID optionnel du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<String>,
}

/// Résultat d'une mutation sur `supervision_checkpoints`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisionCheckpointCommit {
    /// Point de contrôle persisté.
    pub checkpoint: SupervisionCheckpointRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Entrée synthétique renvoyée par `SearchAutomations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationSummary {
    /// Identifiant de la version d'automatisation.
    pub automation_version_id: String,
    /// Identifiant logique de l'automatisation.
    pub entry_id: String,
    /// Portée de registre.
    pub scope_kind: String,
    /// Clé de propriétaire de portée.
    pub scope_owner_key: String,
    /// Numéro de version.
    pub version: u32,
    /// Statut de publication.
    pub publication_state: String,
    /// Modes publiés disponibles.
    pub modes: Vec<AutomationMode>,
    /// Empreinte du contenu immuable.
    pub content_hash: Sha256Digest,
    /// Horodatage de publication.
    pub published_at_ms: TimestampMs,
}

impl UnleashStore {
    /// Crée un nouveau brouillon d'automatisation (`CreateAutomationDraft`).
    ///
    /// # Errors
    /// Refuse les champs vides, une lignée obsolète (`StaleAuthorityGeneration`), un principal
    /// inactif, un objet `content_hash` non `live`, un conflit d'idempotence ou `read_only_recovery`.
    pub fn create_automation_draft(
        &self,
        req: CreateAutomationDraftRequest,
    ) -> Result<AutomationDraftCommit, StoreError> {
        require_non_empty(&req.draft_id, "draft_id")?;
        require_non_empty(&req.entry_id, "entry_id")?;
        require_non_empty(&req.created_by_principal_id, "created_by_principal_id")?;
        let digest = compute_idempotent_command_digest(
            "CreateAutomationDraft",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            create_draft_tx(
                tx,
                &cfg,
                now,
                &req,
                digest,
                "CreateAutomationDraft",
                "AutomationDraftCreated",
                false,
            )
        })
    }

    /// Sauvegarde une nouvelle révision d'un brouillon d'automatisation (`SaveAutomationDraft`).
    ///
    /// Ne modifie jamais un brouillon publié/archivé ni une version publiée.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleAuthorityGeneration`], [`StoreError::RevisionConflict`],
    /// [`StoreError::ContractViolation`] si le brouillon est figé, ou [`StoreError::NotFound`].
    pub fn save_automation_draft(
        &self,
        req: SaveAutomationDraftRequest,
    ) -> Result<AutomationDraftCommit, StoreError> {
        require_non_empty(&req.draft_id, "draft_id")?;
        let digest = compute_idempotent_command_digest(
            "SaveAutomationDraft",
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
                let draft = read_automation_draft_conn(tx, &req.draft_id)?;
                return Ok(AutomationDraftCommit {
                    draft,
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            let current = read_automation_draft_conn(tx, &req.draft_id)?;
            ensure_scope_not_frozen_tx(tx, Some(current.project_id), None, None)?;
            if current.revision != req.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: current.revision,
                    expected_revision: req.expected_revision,
                    command_id: Some(req.command_id),
                });
            }
            if matches!(
                current.state,
                AutomationDraftState::Published | AutomationDraftState::Archived
            ) {
                return Err(contract_err(
                    ReasonCode::TerminalImmutable,
                    format!(
                        "le brouillon '{}' est figé ({})",
                        req.draft_id,
                        current.state.as_str()
                    ),
                ));
            }
            require_live_object_tx(tx, req.content_hash)?;
            let modes_json = serde_json::to_string(&req.supported_modes)?;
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
                    command_type: "SaveAutomationDraft",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::AutomationDraft,
                    aggregate_id: &req.draft_id,
                    new_revision: new_rev,
                    project_id: Some(current.project_id),
                    event_type: "AutomationDraftSaved",
                    payload: json!({
                        "draft_id": req.draft_id,
                        "revision": new_rev.as_u64(),
                        "content_hash": req.content_hash.as_prefixed_str(),
                    }),
                    result_ref: Some(format!("automation-draft:{}", req.draft_id)),
                },
            )?;
            tx.execute(
                "UPDATE automation_drafts
                 SET content_hash = ?1, supported_modes_json = ?2, validation_report_id = NULL,
                     state = 'draft', revision = ?3, updated_at_ms = ?4
                 WHERE draft_id = ?5",
                params![
                    req.content_hash.as_prefixed_str(),
                    modes_json,
                    rev_to_i64(new_rev)?,
                    now.as_i64(),
                    req.draft_id
                ],
            )?;
            let draft = read_automation_draft_conn(tx, &req.draft_id)?;
            Ok(AutomationDraftCommit {
                draft,
                receipt,
                replayed: false,
            })
        })
    }

    /// Crée un brouillon d'automatisation issu d'un apprentissage (`LearnAutomation`, `origin_kind = 'learn'`).
    ///
    /// # Errors
    /// Refuse les champs vides, une lignée obsolète, un principal inactif, un objet non `live`
    /// ou un conflit d'idempotence.
    pub fn learn_automation(
        &self,
        req: LearnAutomationRequest,
    ) -> Result<AutomationDraftCommit, StoreError> {
        let create_req = CreateAutomationDraftRequest {
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            actor_id: req.actor_id,
            draft_id: req.draft_id,
            project_id: req.project_id,
            entry_id: req.entry_id,
            origin_kind: AutomationOriginKind::Learn,
            source_automation_version_id: None,
            source_run_id: req.source_run_id,
            discovery_receipt_id: req.discovery_receipt_id,
            design_invocation_id: req.design_invocation_id,
            content_hash: req.content_hash,
            supported_modes: req.supported_modes,
            created_by_principal_id: req.created_by_principal_id,
        };
        require_non_empty(&create_req.draft_id, "draft_id")?;
        require_non_empty(&create_req.entry_id, "entry_id")?;
        require_non_empty(
            &create_req.created_by_principal_id,
            "created_by_principal_id",
        )?;
        let digest = compute_idempotent_command_digest(
            "LearnAutomation",
            create_req.authority_generation,
            &create_req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            create_draft_tx(
                tx,
                &cfg,
                now,
                &create_req,
                digest,
                "LearnAutomation",
                "AutomationLearningStarted",
                false,
            )
        })
    }

    /// Crée un nouveau brouillon de réparation (`RepairAutomation`, `origin_kind = 'repair'`)
    /// sans jamais muter la version publiée source.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleAuthorityGeneration`], [`StoreError::NotFound`] si
    /// `source_automation_version_id` est absente, ou [`StoreError::ContractViolation`] en cas
    /// de divergence de projet/`entry_id` avec la version source.
    pub fn repair_automation(
        &self,
        req: RepairAutomationRequest,
    ) -> Result<AutomationDraftCommit, StoreError> {
        require_non_empty(
            &req.source_automation_version_id,
            "source_automation_version_id",
        )?;
        let create_req = CreateAutomationDraftRequest {
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            actor_id: req.actor_id,
            draft_id: req.draft_id,
            project_id: req.project_id,
            entry_id: req.entry_id,
            origin_kind: AutomationOriginKind::Repair,
            source_automation_version_id: Some(req.source_automation_version_id),
            source_run_id: req.source_run_id,
            discovery_receipt_id: None,
            design_invocation_id: req.design_invocation_id,
            content_hash: req.content_hash,
            supported_modes: req.supported_modes,
            created_by_principal_id: req.created_by_principal_id,
        };
        require_non_empty(&create_req.draft_id, "draft_id")?;
        require_non_empty(&create_req.entry_id, "entry_id")?;
        require_non_empty(
            &create_req.created_by_principal_id,
            "created_by_principal_id",
        )?;
        let digest = compute_idempotent_command_digest(
            "RepairAutomation",
            create_req.authority_generation,
            &create_req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            create_draft_tx(
                tx,
                &cfg,
                now,
                &create_req,
                digest,
                "RepairAutomation",
                "AutomationRepairRequested",
                true,
            )
        })
    }

    /// Valide mécaniquement un brouillon d'automatisation (`ValidateAutomationDraft`),
    /// enregistre un rapport dans `evaluation_reports` et lie `validation_report_id`.
    ///
    /// # Errors
    /// Refuse une incohérence `passed`/`result`, une lignée obsolète, une révision divergente
    /// (`RevisionConflict`), un brouillon figé ou absent.
    pub fn validate_automation_draft(
        &self,
        req: ValidateAutomationDraftRequest,
    ) -> Result<AutomationValidationCommit, StoreError> {
        require_non_empty(&req.draft_id, "draft_id")?;
        require_non_empty(&req.evaluation_report_id, "evaluation_report_id")?;
        require_non_empty(&req.judge_policy, "judge_policy")?;
        require_non_empty(&req.result, "result")?;
        validate_passed_result_coherence(req.passed, &req.result)?;
        let digest = compute_idempotent_command_digest(
            "ValidateAutomationDraft",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            validate_automation_draft_tx(tx, &cfg, now, &req, digest)
        })
    }

    /// Enregistre une évaluation de qualification d'automatisation (`EvaluateAutomationDraft`).
    ///
    /// Impose `replay => model_policy = forbidden && model_dispatch_count == 0`,
    /// `supervised => model_policy = allowed_bounded` et un run `purpose = 'evaluation'`.
    ///
    /// # Errors
    /// Refuse toute incohérence mode/politique ou appel modèle en `replay`, une lignée obsolète,
    /// un run non `evaluation`, une révision divergente ou un objet non `live`.
    pub fn evaluate_automation_draft(
        &self,
        req: EvaluateAutomationDraftRequest,
    ) -> Result<AutomationEvaluationCommit, StoreError> {
        require_non_empty(&req.evaluation_id, "evaluation_id")?;
        require_non_empty(&req.draft_id, "draft_id")?;
        require_non_empty(
            &req.qualification_workflow_version_id,
            "qualification_workflow_version_id",
        )?;
        require_non_empty(&req.target_ref, "target_ref")?;
        validate_mode_policy_pair(req.automation_mode, req.model_policy)?;
        if req.automation_mode == AutomationMode::Replay && req.model_dispatch_count > 0 {
            return Err(contract_err(
                ReasonCode::ModelCallsForbidden,
                "une évaluation en mode replay interdit tout dispatch modèle (model_dispatch_count > 0)",
            ));
        }
        let digest = compute_idempotent_command_digest(
            "EvaluateAutomationDraft",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            evaluate_automation_draft_tx(tx, &cfg, now, &req, digest)
        })
    }

    /// Publie une version immuable d'automatisation (`PublishAutomationVersion`) avec
    /// uniquement des modes publiables (`replay` et/ou `supervised`), après vérification
    /// d'un rapport de validation réussi, d'une évaluation `passed` par mode publié et
    /// d'une visibilité opérationnelle des `workflow_versions` référencées (`E3`).
    ///
    /// # Errors
    /// Refuse un brouillon non validé, l'absence d'évaluation `passed` correspondante,
    /// tout mode non publiable, une `workflow_version` `revoked`/`qualification_only`,
    /// une lignée obsolète ou un conflit de version/révision.
    pub fn publish_automation_version(
        &self,
        req: PublishAutomationVersionRequest,
    ) -> Result<AutomationVersionCommit, StoreError> {
        require_non_empty(&req.draft_id, "draft_id")?;
        require_non_empty(&req.automation_version_id, "automation_version_id")?;
        require_non_empty(&req.registry_version_id, "registry_version_id")?;
        require_non_empty(&req.scope_kind, "scope_kind")?;
        require_non_empty(&req.scope_owner_key, "scope_owner_key")?;
        require_non_empty(&req.author_principal_id, "author_principal_id")?;
        require_non_empty(&req.discovery_receipt_id, "discovery_receipt_id")?;
        if req.modes.is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message: "au moins un mode publiable (replay ou supervised) est requis".to_owned(),
            });
        }
        let validated_modes = validate_publication_modes(&req.modes)?;
        let digest = compute_idempotent_command_digest(
            "PublishAutomationVersion",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            publish_automation_version_tx(tx, &cfg, now, &req, &validated_modes, digest)
        })
    }

    /// Importe une révision immuable de données (`ImportAutomationData`) dans
    /// `automation_data_revisions` avec publication atomique de l'objet CAS `object_records`
    /// dans la même transaction writer (`B3`/`E4`).
    ///
    /// # Errors
    /// Refuse un dépassement de 10 Mio, une lignée obsolète, un parent auto-référentiel ou absent,
    /// une liaison `source_bindings` absente, un gel de scope ou un conflit d'idempotence.
    pub fn import_automation_data(
        &self,
        req: ImportAutomationDataRequest,
    ) -> Result<AutomationDataRevisionCommit, StoreError> {
        self.import_automation_data_with_schema(req, None)
    }

    /// Publie le schéma CSV en ligne dans la même transaction que sa révision.
    ///
    /// # Errors
    /// Refuse aussi des octets divergents de l’empreinte déclarée à l’import.
    pub fn import_automation_data_with_schema(
        &self,
        req: ImportAutomationDataRequest,
        schema: Option<Vec<u8>>,
    ) -> Result<AutomationDataRevisionCommit, StoreError> {
        require_non_empty(&req.data_revision_id, "data_revision_id")?;
        require_non_empty(&req.source_binding_id, "source_binding_id")?;
        if req.parent_data_revision_id.as_deref() == Some(req.data_revision_id.as_str()) {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "parent_data_revision_id ne peut pas référencer la même révision"
                    .to_owned(),
            });
        }
        let mut staged = Vec::new();
        let outcome = (|| {
            let content_hash = prepare_automation_data_content(
                self,
                &req,
                &req.content,
                "content_hash",
                &mut staged,
            )?;
            let inline_schema = schema.is_some();
            if let Some(bytes) = schema {
                if Sha256Digest::from_bytes(&bytes) != req.schema_hash {
                    return Err(StoreError::InvalidArgument {
                        reason: Some(ReasonCode::AutomationInputInvalid),
                        message: "empreinte du schéma CSV divergente".into(),
                    });
                }
                prepare_automation_data_content(
                    self,
                    &req,
                    &AutomationDataContent::RawBytes {
                        bytes,
                        media_type: "application/json".into(),
                    },
                    "schema_hash",
                    &mut staged,
                )?;
            }
            let digest = compute_idempotent_command_digest(
                "ImportAutomationData",
                req.authority_generation,
                &json!({
                    "command_id": req.command_id,
                    "authority_generation": req.authority_generation,
                    "actor_id": req.actor_id,
                    "data_revision_id": req.data_revision_id,
                    "source_binding_id": req.source_binding_id,
                    "parent_data_revision_id": req.parent_data_revision_id,
                    "correction_provenance_ref": req.correction_provenance_ref,
                    "schema_hash": req.schema_hash,
                    "inline_schema": inline_schema,
                    "parser_profile_hash": req.parser_profile_hash,
                    "content_hash": content_hash,
                    "row_count": req.row_count,
                }),
            )?;
            let cfg = self.config().clone();
            let handles = staged.clone();
            self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                import_automation_data_tx(tx, &cfg, now, &req, content_hash, &handles, digest)
            })
        })();
        if outcome.is_err() {
            for (_, handle) in staged {
                let _ = self.release_pin(&handle.pin_id);
            }
        }
        outcome
    }

    /// Attache une unique fois `validation_report_id` (depuis `NULL`) sur une révision de données
    /// immuable (`ValidateAutomationData`).
    ///
    /// # Errors
    /// Refuse toute seconde attache (`ContractViolation/TerminalImmutable`), une lignée obsolète,
    /// un scope gelé ou une révision absente.
    pub fn validate_automation_data(
        &self,
        req: ValidateAutomationDataRequest,
    ) -> Result<AutomationDataValidationCommit, StoreError> {
        require_non_empty(&req.data_revision_id, "data_revision_id")?;
        require_non_empty(&req.evaluation_report_id, "evaluation_report_id")?;
        require_non_empty(&req.judge_policy, "judge_policy")?;
        require_non_empty(&req.result, "result")?;
        let digest = compute_idempotent_command_digest(
            "ValidateAutomationData",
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
                let revision = read_automation_data_revision_conn(tx, &req.data_revision_id)?;
                let report = read_evaluation_report_conn(tx, &req.evaluation_report_id)?;
                return Ok(AutomationDataValidationCommit {
                    revision,
                    report,
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            let current = read_automation_data_revision_conn(tx, &req.data_revision_id)?;
            let project_id = load_source_binding_project_tx(tx, &current.source_binding_id)?;
            ensure_scope_not_frozen_tx(tx, project_id, None, None)?;
            if current.validation_report_id.is_some() {
                return Err(contract_err(
                    ReasonCode::TerminalImmutable,
                    format!(
                        "la révision de données '{}' possède déjà un validation_report_id immuable",
                        req.data_revision_id
                    ),
                ));
            }
            let checks_json = serde_json::to_string(&req.required_checks)?;
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "ValidateAutomationData",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::AutomationDataRevision,
                    aggregate_id: &req.data_revision_id,
                    new_revision: Revision::new(2),
                    project_id,
                    event_type: "AutomationDataValidated",
                    payload: json!({
                        "data_revision_id": req.data_revision_id,
                        "evaluation_report_id": req.evaluation_report_id,
                        "result": req.result,
                    }),
                    result_ref: Some(format!("evaluation-report:{}", req.evaluation_report_id)),
                },
            )?;
            insert_evaluation_report_tx(
                tx,
                &req.evaluation_report_id,
                "automation_data_revision",
                &req.data_revision_id,
                &checks_json,
                &req.judge_policy,
                &req.result,
                req.report_content_hash,
                now,
            )?;
            tx.execute(
                "UPDATE automation_data_revisions
                 SET validation_report_id = ?1
                 WHERE data_revision_id = ?2 AND validation_report_id IS NULL",
                params![req.evaluation_report_id, req.data_revision_id],
            )?;
            let revision = read_automation_data_revision_conn(tx, &req.data_revision_id)?;
            let report = read_evaluation_report_conn(tx, &req.evaluation_report_id)?;
            Ok(AutomationDataValidationCommit {
                revision,
                report,
                receipt,
                replayed: false,
            })
        })
    }

    /// Déprécie une version d'automatisation publiée (`DeprecateAutomationVersion`).
    ///
    /// # Errors
    /// Refuse une version déjà `revoked`, une lignée obsolète, un scope gelé, une révision de
    /// registre obsolète ou une version absente.
    pub fn deprecate_automation_version(
        &self,
        req: DeprecateAutomationVersionRequest,
    ) -> Result<AutomationVersionLifecycleCommit, StoreError> {
        require_non_empty(&req.automation_version_id, "automation_version_id")?;
        require_non_empty(&req.reason, "reason")?;
        let digest = compute_idempotent_command_digest(
            "DeprecateAutomationVersion",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            transition_version_publication_state_tx(
                tx,
                &cfg,
                now,
                &VersionLifecycleParams {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    authority_generation: req.authority_generation,
                    automation_version_id: &req.automation_version_id,
                    expected_registry_revision: req.expected_registry_revision,
                    reason: &req.reason,
                    target_state: "deprecated",
                    command_type: "DeprecateAutomationVersion",
                    event_type: "AutomationVersionDeprecated",
                    digest,
                },
            )
        })
    }

    /// Révoque une version d'automatisation (`RevokeAutomationVersion`) sans effacer son historique.
    ///
    /// # Errors
    /// Refuse une lignée obsolète, un scope gelé, une révision de registre obsolète ou une version absente.
    pub fn revoke_automation_version(
        &self,
        req: RevokeAutomationVersionRequest,
    ) -> Result<AutomationVersionLifecycleCommit, StoreError> {
        require_non_empty(&req.automation_version_id, "automation_version_id")?;
        require_non_empty(&req.reason, "reason")?;
        let digest = compute_idempotent_command_digest(
            "RevokeAutomationVersion",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            transition_version_publication_state_tx(
                tx,
                &cfg,
                now,
                &VersionLifecycleParams {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    authority_generation: req.authority_generation,
                    automation_version_id: &req.automation_version_id,
                    expected_registry_revision: req.expected_registry_revision,
                    reason: &req.reason,
                    target_state: "revoked",
                    command_type: "RevokeAutomationVersion",
                    event_type: "AutomationVersionRevoked",
                    digest,
                },
            )
        })
    }

    /// Enregistre un point de contrôle de supervision (`supervision_checkpoints`), compatible
    /// avec les runs `operational` et `evaluation`, en imposant `unknown => safe_to_continue = false`,
    /// en refusant les runs/étapes terminaux et toute invocation de supervision en mode `replay`.
    ///
    /// # Errors
    /// Refuse `observation_status = unknown` avec `safe_to_continue = true`, un ordinal nul,
    /// une lignée obsolète, un scope gelé, un run/étape terminal ou `supervisor_invocation_id`
    /// en mode `replay`.
    pub fn record_supervision_checkpoint(
        &self,
        req: RecordSupervisionCheckpointRequest,
    ) -> Result<SupervisionCheckpointCommit, StoreError> {
        validate_record_supervision_checkpoint_req(&req)?;
        let digest = compute_idempotent_command_digest(
            "RecordSupervisionCheckpoint",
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
                let checkpoint = read_supervision_checkpoint_conn(tx, &req.checkpoint_id)?;
                return Ok(SupervisionCheckpointCommit {
                    checkpoint,
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            let project_id = verify_checkpoint_run_step_tx(
                tx,
                req.run_id,
                req.step_id,
                req.supervisor_invocation_id.is_some(),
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
                    command_type: "RecordSupervisionCheckpoint",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::SupervisionCheckpoint,
                    aggregate_id: &req.checkpoint_id,
                    new_revision: Revision::new(1),
                    project_id,
                    event_type: "SupervisionCheckpointRecorded",
                    payload: json!({
                        "checkpoint_id": req.checkpoint_id,
                        "run_id": req.run_id.to_string(),
                        "step_id": req.step_id.to_string(),
                        "observation_status": req.observation_status.as_str(),
                        "safe_to_continue": req.safe_to_continue,
                    }),
                    result_ref: Some(format!("supervision-checkpoint:{}", req.checkpoint_id)),
                },
            )?;
            let run_workspace_id = resolve_run_data_workspace_id_tx(
                tx,
                req.run_id,
                cfg.data_workspace_id.as_deref(),
            )?;
            tx.execute(
                "INSERT INTO supervision_checkpoints
                 (checkpoint_id, run_id, step_id, checkpoint_name, ordinal, observation_status,
                  safe_to_continue, effect_state, observation_evidence_id, supervisor_invocation_id,
                  decision, decision_reason, decision_evidence_bundle_id, state, revision,
                  created_at_ms, decided_at_ms, data_workspace_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, NULL, NULL, 'open', 1, ?11, NULL, ?12)",
                params![
                    req.checkpoint_id,
                    req.run_id.to_string(),
                    req.step_id.to_string(),
                    req.checkpoint_name,
                    u64_to_i64(req.ordinal, "ordinal")?,
                    req.observation_status.as_str(),
                    i64::from(req.safe_to_continue),
                    req.effect_state,
                    req.observation_evidence_id,
                    req.supervisor_invocation_id.map(|id| id.to_string()),
                    now.as_i64(),
                    run_workspace_id,
                ],
            )?;
            let checkpoint = read_supervision_checkpoint_conn(tx, &req.checkpoint_id)?;
            Ok(SupervisionCheckpointCommit {
                checkpoint,
                receipt,
                replayed: false,
            })
        })
    }

    /// Enregistre la décision de supervision sur un point de contrôle ouvert.
    ///
    /// # Errors
    /// Refuse `decision = continue` si `safe_to_continue = false` ou `observation_status = unknown`,
    /// d'écraser une décision existante (y compris `Escalate`/`blocked`), une lignée obsolète,
    /// un scope gelé ou une révision obsolète.
    pub fn decide_supervision_checkpoint(
        &self,
        req: DecideSupervisionCheckpointRequest,
    ) -> Result<SupervisionCheckpointCommit, StoreError> {
        require_non_empty(&req.checkpoint_id, "checkpoint_id")?;
        require_non_empty(&req.decision_reason, "decision_reason")?;
        let digest = compute_idempotent_command_digest(
            "DecideSupervisionCheckpoint",
            req.authority_generation,
            &req,
        )?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            decide_supervision_checkpoint_tx(tx, &cfg, now, &req, digest)
        })
    }

    /// Vérifie fail-closed qu'un point de contrôle persisté appartient exactement au
    /// `data_workspace_id` attendu avant toute reprise (zéro reprise croisée entre workspaces, Mandat 55).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le checkpoint est absent, ou
    /// [`StoreError::ContractViolation`] si `expected_data_workspace_id` est nul ou diverge
    /// du `data_workspace_id` scellé sur le checkpoint.
    pub fn verify_checkpoint_workspace_identity(
        &self,
        checkpoint_id: &str,
        expected_data_workspace_id: Uuid,
    ) -> Result<SupervisionCheckpointRecord, StoreError> {
        if expected_data_workspace_id.is_nil() {
            return Err(StoreError::ContractViolation {
                reason: None,
                message: String::from("expected_data_workspace_id nul interdit"),
            });
        }
        let expected_str = expected_data_workspace_id.hyphenated().to_string();
        let checkpoint_id_owned = checkpoint_id.to_owned();
        self.read_snapshot(move |conn, _| {
            let ckpt = read_supervision_checkpoint_conn(conn, &checkpoint_id_owned)?;
            match ckpt.data_workspace_id.as_deref() {
                Some(actual) if actual == expected_str => Ok(ckpt),
                Some(actual) => Err(StoreError::ContractViolation {
                    reason: None,
                    message: format!(
                        "reprise checkpoint croisée interdite : checkpoint '{}' appartient au workspace '{actual}', refusé pour '{expected_str}'",
                        ckpt.checkpoint_id
                    ),
                }),
                None => Err(StoreError::ContractViolation {
                    reason: None,
                    message: format!(
                        "reprise checkpoint refusée : checkpoint '{}' sans data_workspace_id scellé",
                        ckpt.checkpoint_id
                    ),
                }),
            }
        })
    }

    /// Lit un brouillon d'automatisation dans un snapshot transactionnel (`GetAutomationDraft`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le brouillon est absent.
    pub fn get_automation_draft(
        &self,
        draft_id: &str,
    ) -> Result<SnapshotProjection<AutomationDraftRecord>, StoreError> {
        let id = draft_id.to_owned();
        self.project_snapshot(move |conn| read_automation_draft_conn(conn, &id))
    }

    /// Lit une évaluation d'automatisation dans un snapshot transactionnel (`GetAutomationEvaluation`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'évaluation est absente.
    pub fn get_automation_evaluation(
        &self,
        evaluation_id: &str,
    ) -> Result<SnapshotProjection<AutomationEvaluationRecord>, StoreError> {
        let id = evaluation_id.to_owned();
        self.project_snapshot(move |conn| read_automation_evaluation_conn(conn, &id))
    }

    /// Lit une version d'automatisation publiée et ses modes (`GetAutomationVersion`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la version est absente.
    pub fn get_automation_version(
        &self,
        automation_version_id: &str,
    ) -> Result<SnapshotProjection<AutomationVersionRecord>, StoreError> {
        let id = automation_version_id.to_owned();
        self.project_snapshot(move |conn| read_automation_version_conn(conn, &id))
    }

    /// Relit le schéma publié avec la révision CSV, si fourni en ligne.
    ///
    /// # Errors
    /// Refuse une référence retirée ou un contenu divergent de son empreinte.
    pub fn automation_schema_bytes(&self, id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        self.read_snapshot(|conn, _| {
            let sql = "SELECT r.object_hash,r.state FROM automation_data_revisions d
                     JOIN object_references r ON r.owner_kind='automation_data_revision'
                       AND r.owner_id=d.data_revision_id AND r.source_field='schema_hash'
                       AND r.object_hash=d.schema_hash WHERE d.data_revision_id=?1";
            let retained: Option<(String, String)> = conn
                .query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?;
            let Some((hash, state)) = retained else {
                return Ok(None);
            };
            if state != "live" {
                return Err(StoreError::EvidenceUnavailable("schéma CSV retiré".into()));
            }
            crate::objects::read_verified_object_bytes_conn(conn, self.config(), hash.parse()?)
                .map(Some)
        })
    }

    /// Lit une révision de données immuable (`GetAutomationDataRevision`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la révision est absente.
    pub fn get_automation_data_revision(
        &self,
        data_revision_id: &str,
    ) -> Result<SnapshotProjection<AutomationDataRevisionRecord>, StoreError> {
        let id = data_revision_id.to_owned();
        self.project_snapshot(move |conn| read_automation_data_revision_conn(conn, &id))
    }

    /// Lit un point de contrôle de supervision (`supervision_checkpoints`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le checkpoint est absent.
    pub fn get_supervision_checkpoint(
        &self,
        checkpoint_id: &str,
    ) -> Result<SnapshotProjection<SupervisionCheckpointRecord>, StoreError> {
        let id = checkpoint_id.to_owned();
        self.project_snapshot(move |conn| read_supervision_checkpoint_conn(conn, &id))
    }

    /// Recherche des versions d'automatisations publiées (`SearchAutomations`).
    ///
    /// # Errors
    /// Retourne [`StoreError::InvalidArgument`] si `limit` est hors borne `1..=200`.
    pub fn search_automations(
        &self,
        query: SearchAutomationsQuery,
    ) -> Result<SnapshotProjection<Vec<AutomationSummary>>, StoreError> {
        let limit = query.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
        if limit == 0 || limit > MAX_SEARCH_LIMIT {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("limit doit être dans 1..={MAX_SEARCH_LIMIT}"),
            });
        }
        self.project_snapshot(move |conn| search_automations_conn(conn, &query, i64::from(limit)))
    }
}

/// Métadonnées partagées pour l'écriture atomique d'un événement et d'un `CommandReceipt`.
pub(crate) struct ReceiptCommandMeta<'a> {
    pub(crate) actor_id: &'a ActorId,
    pub(crate) command_id: CommandId,
    pub(crate) request_id: RequestId,
    pub(crate) command_type: &'a str,
    pub(crate) command_digest: Sha256Digest,
    pub(crate) aggregate_kind: AggregateKind,
    pub(crate) aggregate_id: &'a str,
    pub(crate) new_revision: Revision,
    pub(crate) project_id: Option<ProjectId>,
    pub(crate) event_type: &'a str,
    pub(crate) payload: Value,
    pub(crate) result_ref: Option<String>,
}

struct VersionLifecycleParams<'a> {
    actor_id: &'a ActorId,
    command_id: CommandId,
    request_id: RequestId,
    authority_generation: AuthorityGeneration,
    automation_version_id: &'a str,
    expected_registry_revision: Revision,
    reason: &'a str,
    target_state: &'a str,
    command_type: &'a str,
    event_type: &'a str,
    digest: Sha256Digest,
}

fn validate_passed_result_coherence(passed: bool, result: &str) -> Result<(), StoreError> {
    let is_success_label = matches!(result, "passed" | "valid");
    if passed && !is_success_label {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("passed=true exige result in ('passed', 'valid'), reçu '{result}'"),
        });
    }
    if !passed && is_success_label {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("passed=false est incohérent avec result='{result}'"),
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Création unifiée de brouillon (manual/learn/repair) sous la même transaction writer"
)]
fn create_draft_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &CreateAutomationDraftRequest,
    digest: Sha256Digest,
    command_type: &str,
    event_type: &str,
    verify_repair_source: bool,
) -> Result<AutomationDraftCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        let draft = read_automation_draft_conn(tx, &req.draft_id)?;
        return Ok(AutomationDraftCommit {
            draft,
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    ensure_scope_not_frozen_tx(tx, Some(req.project_id), None, None)?;
    if verify_repair_source && let Some(ref src_ver) = req.source_automation_version_id {
        verify_repair_source_version_tx(tx, src_ver, req.project_id, &req.entry_id)?;
    }
    require_active_principal_tx(tx, &req.created_by_principal_id)?;
    require_live_object_tx(tx, req.content_hash)?;
    let modes_json = serde_json::to_string(&req.supported_modes)?;
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            command_type,
            command_digest: digest,
            aggregate_kind: AggregateKind::AutomationDraft,
            aggregate_id: &req.draft_id,
            new_revision: Revision::new(1),
            project_id: Some(req.project_id),
            event_type,
            payload: json!({
                "draft_id": req.draft_id,
                "entry_id": req.entry_id,
                "origin_kind": req.origin_kind.as_str(),
                "content_hash": req.content_hash.as_prefixed_str(),
            }),
            result_ref: Some(format!("automation-draft:{}", req.draft_id)),
        },
    )?;
    tx.execute(
        "INSERT INTO automation_drafts
         (draft_id, project_id, entry_id, origin_kind, source_automation_version_id, source_run_id,
          discovery_receipt_id, design_invocation_id, content_hash, supported_modes_json,
          validation_report_id, state, revision, created_by_principal_id, created_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, 'draft', 1, ?11, ?12, ?12)",
        params![
            req.draft_id,
            req.project_id.to_string(),
            req.entry_id,
            req.origin_kind.as_str(),
            req.source_automation_version_id,
            req.source_run_id.map(|id| id.to_string()),
            req.discovery_receipt_id,
            req.design_invocation_id.map(|id| id.to_string()),
            req.content_hash.as_prefixed_str(),
            modes_json,
            req.created_by_principal_id,
            now.as_i64(),
        ],
    )?;
    let draft = read_automation_draft_conn(tx, &req.draft_id)?;
    Ok(AutomationDraftCommit {
        draft,
        receipt,
        replayed: false,
    })
}

fn verify_repair_source_version_tx(
    tx: &Transaction<'_>,
    source_automation_version_id: &str,
    project_id: ProjectId,
    entry_id: &str,
) -> Result<(), StoreError> {
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT rv.entry_id, rv.scope_kind, rv.scope_owner_key
             FROM automation_versions av
             JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
             WHERE av.automation_version_id = ?1",
            [source_automation_version_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((src_entry, src_scope_kind, src_scope_owner)) = row else {
        return Err(StoreError::NotFound(format!(
            "version d'automatisation source introuvable : '{source_automation_version_id}'"
        )));
    };
    if src_entry != entry_id {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            format!(
                "entry_id '{entry_id}' diffère de la version source '{source_automation_version_id}' ('{src_entry}')"
            ),
        ));
    }
    if src_scope_kind == "project" && src_scope_owner != project_id.to_string() {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: format!(
                "version source '{source_automation_version_id}' appartient à un autre projet"
            ),
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Colonnes exactes de la table evaluation_reports"
)]
fn insert_evaluation_report_tx(
    tx: &Transaction<'_>,
    evaluation_report_id: &str,
    subject_kind: &str,
    subject_id: &str,
    checks_json: &str,
    judge_policy: &str,
    result: &str,
    content_hash: Sha256Digest,
    now: TimestampMs,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO evaluation_reports
         (evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy,
          result, content_hash, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            evaluation_report_id,
            subject_kind,
            subject_id,
            checks_json,
            judge_policy,
            result,
            content_hash.as_prefixed_str(),
            now.as_i64(),
        ],
    )?;
    Ok(())
}

fn validate_automation_draft_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &ValidateAutomationDraftRequest,
    digest: Sha256Digest,
) -> Result<AutomationValidationCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        let draft = read_automation_draft_conn(tx, &req.draft_id)?;
        let report = read_evaluation_report_conn(tx, &req.evaluation_report_id)?;
        return Ok(AutomationValidationCommit {
            draft,
            report,
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    let current = read_automation_draft_conn(tx, &req.draft_id)?;
    ensure_scope_not_frozen_tx(tx, Some(current.project_id), None, None)?;
    if current.revision != req.expected_draft_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_draft_revision,
            command_id: Some(req.command_id),
        });
    }
    if matches!(
        current.state,
        AutomationDraftState::Published | AutomationDraftState::Archived
    ) {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!("le brouillon '{}' ne peut plus être validé", req.draft_id),
        ));
    }
    let checks_json = serde_json::to_string(&req.required_checks)?;
    let new_rev = current.revision.next();
    let next_state = if req.passed { "validated" } else { "draft" };
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            command_type: "ValidateAutomationDraft",
            command_digest: digest,
            aggregate_kind: AggregateKind::AutomationDraft,
            aggregate_id: &req.draft_id,
            new_revision: new_rev,
            project_id: Some(current.project_id),
            event_type: "AutomationValidationCompleted",
            payload: json!({
                "draft_id": req.draft_id,
                "evaluation_report_id": req.evaluation_report_id,
                "passed": req.passed,
                "result": req.result,
            }),
            result_ref: Some(format!("evaluation-report:{}", req.evaluation_report_id)),
        },
    )?;
    insert_evaluation_report_tx(
        tx,
        &req.evaluation_report_id,
        "automation_draft",
        &req.draft_id,
        &checks_json,
        &req.judge_policy,
        &req.result,
        req.report_content_hash,
        now,
    )?;
    tx.execute(
        "UPDATE automation_drafts
         SET validation_report_id = ?1, state = ?2, revision = ?3, updated_at_ms = ?4
         WHERE draft_id = ?5",
        params![
            req.evaluation_report_id,
            next_state,
            rev_to_i64(new_rev)?,
            now.as_i64(),
            req.draft_id
        ],
    )?;
    let draft = read_automation_draft_conn(tx, &req.draft_id)?;
    let report = read_evaluation_report_conn(tx, &req.evaluation_report_id)?;
    Ok(AutomationValidationCommit {
        draft,
        report,
        receipt,
        replayed: false,
    })
}

fn evaluate_automation_draft_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &EvaluateAutomationDraftRequest,
    digest: Sha256Digest,
) -> Result<AutomationEvaluationCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        let evaluation = read_automation_evaluation_conn(tx, &req.evaluation_id)?;
        return Ok(AutomationEvaluationCommit {
            evaluation,
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    let draft = verify_evaluation_preconditions_tx(tx, now, req)?;
    let limitations_json = serde_json::to_string(&req.limitations)?;
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            command_type: "EvaluateAutomationDraft",
            command_digest: digest,
            aggregate_kind: AggregateKind::AutomationEvaluation,
            aggregate_id: &req.evaluation_id,
            new_revision: Revision::new(1),
            project_id: Some(draft.project_id),
            event_type: "AutomationEvaluationCompleted",
            payload: json!({
                "evaluation_id": req.evaluation_id,
                "draft_id": req.draft_id,
                "automation_mode": req.automation_mode.as_str(),
                "model_dispatch_count": req.model_dispatch_count,
                "model_denied_attempt_count": req.model_denied_attempt_count,
                "state": req.state.as_str(),
            }),
            result_ref: Some(format!("automation-evaluation:{}", req.evaluation_id)),
        },
    )?;
    tx.execute(
        "INSERT INTO automation_evaluations
         (evaluation_id, draft_id, draft_revision, candidate_content_hash,
          qualification_workflow_version_id, evaluation_run_id, data_revision_id,
          automation_mode, model_policy, target_category, target_ref, evaluation_report_id,
          model_dispatch_count, model_denied_attempt_count, state, limitations_json,
          command_receipt_id, revision, created_at_ms, completed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 1, ?18, ?19)",
        params![
            req.evaluation_id,
            req.draft_id,
            rev_to_i64(req.draft_revision)?,
            req.candidate_content_hash.as_prefixed_str(),
            req.qualification_workflow_version_id,
            req.evaluation_run_id.to_string(),
            req.data_revision_id,
            req.automation_mode.as_str(),
            req.model_policy.as_str(),
            req.target_category.as_str(),
            req.target_ref,
            req.evaluation_report_id,
            u64_to_i64(req.model_dispatch_count, "model_dispatch_count")?,
            u64_to_i64(req.model_denied_attempt_count, "model_denied_attempt_count")?,
            req.state.as_str(),
            limitations_json,
            receipt.receipt_id.to_string(),
            now.as_i64(),
            req.completed_at_ms.map(|ts| ts.as_i64()),
        ],
    )?;
    let evaluation = read_automation_evaluation_conn(tx, &req.evaluation_id)?;
    Ok(AutomationEvaluationCommit {
        evaluation,
        receipt,
        replayed: false,
    })
}

fn verify_checkpoint_decidable(
    current: &SupervisionCheckpointRecord,
    req: &DecideSupervisionCheckpointRequest,
) -> Result<SupervisionCheckpointState, StoreError> {
    if current.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }
    if current.decision.is_some()
        || matches!(
            current.state,
            SupervisionCheckpointState::Decided
                | SupervisionCheckpointState::Blocked
                | SupervisionCheckpointState::Closed
        )
    {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!(
                "le checkpoint '{}' est déjà tranché ou bloqué ({})",
                req.checkpoint_id,
                current.state.as_str()
            ),
        ));
    }
    if req.decision == SupervisionDecision::Continue
        && (!current.safe_to_continue
            || current.observation_status == SupervisionObservationStatus::Unknown)
    {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            "décision 'continue' interdite lorsque safe_to_continue=false ou observation_status='unknown'",
        ));
    }
    Ok(match req.decision {
        SupervisionDecision::Escalate => SupervisionCheckpointState::Blocked,
        SupervisionDecision::Continue
        | SupervisionDecision::Reconcile
        | SupervisionDecision::Correct => SupervisionCheckpointState::Decided,
    })
}

fn decide_supervision_checkpoint_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &DecideSupervisionCheckpointRequest,
    digest: Sha256Digest,
) -> Result<SupervisionCheckpointCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        let checkpoint = read_supervision_checkpoint_conn(tx, &req.checkpoint_id)?;
        return Ok(SupervisionCheckpointCommit {
            checkpoint,
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    let current = read_supervision_checkpoint_conn(tx, &req.checkpoint_id)?;
    ensure_scope_not_frozen_tx(tx, None, None, Some(current.run_id))?;
    let next_state = verify_checkpoint_decidable(&current, req)?;
    let new_rev = current.revision.next();
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            command_type: "DecideSupervisionCheckpoint",
            command_digest: digest,
            aggregate_kind: AggregateKind::SupervisionCheckpoint,
            aggregate_id: &req.checkpoint_id,
            new_revision: new_rev,
            project_id: None,
            event_type: "SupervisionCheckpointDecided",
            payload: json!({
                "checkpoint_id": req.checkpoint_id,
                "decision": req.decision.as_str(),
                "state": next_state.as_str(),
            }),
            result_ref: Some(format!("supervision-checkpoint:{}", req.checkpoint_id)),
        },
    )?;
    tx.execute(
        "UPDATE supervision_checkpoints
         SET decision = ?1, decision_reason = ?2, decision_evidence_bundle_id = ?3,
             supervisor_invocation_id = COALESCE(?4, supervisor_invocation_id),
             state = ?5, revision = ?6, decided_at_ms = ?7
         WHERE checkpoint_id = ?8",
        params![
            req.decision.as_str(),
            req.decision_reason,
            req.decision_evidence_bundle_id,
            req.supervisor_invocation_id.map(|id| id.to_string()),
            next_state.as_str(),
            rev_to_i64(new_rev)?,
            now.as_i64(),
            req.checkpoint_id,
        ],
    )?;
    let checkpoint = read_supervision_checkpoint_conn(tx, &req.checkpoint_id)?;
    Ok(SupervisionCheckpointCommit {
        checkpoint,
        receipt,
        replayed: false,
    })
}

fn verify_evaluation_preconditions_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    req: &EvaluateAutomationDraftRequest,
) -> Result<AutomationDraftRecord, StoreError> {
    let draft = read_automation_draft_conn(tx, &req.draft_id)?;
    ensure_scope_not_frozen_tx(
        tx,
        Some(draft.project_id),
        None,
        Some(req.evaluation_run_id),
    )?;
    if draft.revision != req.draft_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: req.draft_revision,
            command_id: Some(req.command_id),
        });
    }
    if draft.content_hash != req.candidate_content_hash {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            "candidate_content_hash diffère du contenu courant du brouillon",
        ));
    }
    require_live_object_tx(tx, req.candidate_content_hash)?;
    let run_purpose: Option<String> = tx
        .query_row(
            "SELECT purpose FROM workflow_runs WHERE run_id = ?1",
            [req.evaluation_run_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    match run_purpose.as_deref() {
        Some("evaluation") => {}
        Some(other) => {
            return Err(contract_err(
                ReasonCode::ContractRejected,
                format!("evaluation_run_id doit porter purpose='evaluation' (trouvé '{other}')"),
            ));
        }
        None => {
            return Err(StoreError::NotFound(format!(
                "run d'évaluation introuvable : {}",
                req.evaluation_run_id
            )));
        }
    }
    if let Some(completed) = req.completed_at_ms
        && completed.as_i64() < now.as_i64()
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "completed_at_ms ne peut précéder created_at_ms".to_owned(),
        });
    }
    Ok(draft)
}

fn verify_publication_prerequisites_tx(
    tx: &Transaction<'_>,
    req: &PublishAutomationVersionRequest,
    draft: &AutomationDraftRecord,
    validated_modes: &[(
        AutomationMode,
        AutomationModelPolicy,
        AutomationModePublicationSpec,
    )],
) -> Result<String, StoreError> {
    if draft.revision != req.expected_draft_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: req.expected_draft_revision,
            command_id: Some(req.command_id),
        });
    }
    if draft.state != AutomationDraftState::Validated {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            format!(
                "le brouillon '{}' doit être dans l'état 'validated' avant publication (actuel: '{}')",
                req.draft_id,
                draft.state.as_str()
            ),
        ));
    }
    let Some(eval_report_id) = draft.validation_report_id.clone() else {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            "validation_report_id manquant sur le brouillon",
        ));
    };
    let report = read_evaluation_report_conn(tx, &eval_report_id)?;
    if report.subject_kind != "automation_draft"
        || report.subject_id != draft.draft_id
        || !matches!(report.result.as_str(), "passed" | "valid")
    {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            format!("le rapport de validation '{eval_report_id}' n'est pas réussi"),
        ));
    }
    require_active_principal_tx(tx, &req.author_principal_id)?;
    require_live_object_tx(tx, draft.content_hash)?;
    for (mode, _, spec) in validated_modes {
        require_live_object_tx(tx, spec.driver_manifest_hash)?;
        require_live_object_tx(tx, spec.contract_manifest_hash)?;
        verify_publishable_workflow_version_tx(tx, &spec.workflow_version_id, *mode)?;
        verify_passed_evaluation_for_mode_tx(tx, &draft.draft_id, draft.content_hash, *mode)?;
    }
    Ok(eval_report_id)
}

fn verify_publishable_workflow_version_tx(
    tx: &Transaction<'_>,
    workflow_version_id: &str,
    mode: AutomationMode,
) -> Result<(), StoreError> {
    let visibility: Option<String> = tx
        .query_row(
            "SELECT visibility FROM workflow_versions WHERE workflow_version_id = ?1",
            [workflow_version_id],
            |r| r.get(0),
        )
        .optional()?;
    match visibility.as_deref() {
        Some("published" | "deprecated") => Ok(()),
        Some("revoked") => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: format!(
                "workflow_version '{workflow_version_id}' révoquée pour le mode '{}'",
                mode.as_str()
            ),
        }),
        Some("qualification_only") => Err(contract_err(
            ReasonCode::ContractRejected,
            format!(
                "workflow_version '{workflow_version_id}' est qualification_only et non publiable"
            ),
        )),
        Some(other) => Err(StoreError::InvariantViolation(format!(
            "visibilité workflow_versions inconnue : '{other}'"
        ))),
        None => Err(StoreError::NotFound(format!(
            "workflow_version '{workflow_version_id}' introuvable pour le mode '{}'",
            mode.as_str()
        ))),
    }
}

fn verify_passed_evaluation_for_mode_tx(
    tx: &Transaction<'_>,
    draft_id: &str,
    candidate_content_hash: Sha256Digest,
    mode: AutomationMode,
) -> Result<(), StoreError> {
    let mut stmt = tx.prepare(
        "SELECT er.required_checks
         FROM automation_evaluations e
         LEFT JOIN evaluation_reports er ON er.evaluation_report_id = e.evaluation_report_id
         WHERE e.draft_id = ?1
           AND e.candidate_content_hash = ?2
           AND e.automation_mode = ?3
           AND e.state = 'passed'
           AND (?3 != 'replay' OR e.model_dispatch_count = 0)",
    )?;
    let rows = stmt.query_map(
        params![
            draft_id,
            candidate_content_hash.as_prefixed_str(),
            mode.as_str()
        ],
        |r| r.get::<_, Option<String>>(0),
    )?;
    let mut passed = false;
    for row in rows {
        let checks_opt = row?;
        let ok = match checks_opt
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        {
            // F019 IPC structured evaluation objects carry `checks` or `report`.
            // Direct store fixtures using `validate_automation_draft` store a bare array `["schema", ...]`.
            Some(ref obj) if obj.is_object() => {
                if let Some(report) = obj.get("report") {
                    obj.get("overall_verdict")
                        .and_then(serde_json::Value::as_str)
                        == Some("pass")
                        && report
                            .get("overall_verdict")
                            .and_then(serde_json::Value::as_str)
                            == Some("pass")
                        && report
                            .get("publish_eligible")
                            .and_then(serde_json::Value::as_bool)
                            == Some(true)
                } else if let Some(checks) = obj.get("checks").and_then(serde_json::Value::as_array)
                {
                    let has_status = |id: &str, status: &str| {
                        checks.iter().any(|c| {
                            c.get("check_id").and_then(serde_json::Value::as_str) == Some(id)
                                && c.get("status").and_then(serde_json::Value::as_str)
                                    == Some(status)
                        })
                    };
                    obj.get("overall_verdict")
                        .and_then(serde_json::Value::as_str)
                        == Some("pass")
                        && has_status("static_bounds", "pass")
                        && !has_status("static_ast_fail", "fail")
                        && (mode != AutomationMode::Replay
                            || has_status("replay_dry_run", "pass")
                            || has_status("for_each_dry_run", "pass"))
                } else {
                    false
                }
            }
            Some(_) => true,
            None => false,
        };
        if ok {
            passed = true;
            break;
        }
    }
    if !passed {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!(
                "aucune évaluation 'passed' pour le brouillon '{draft_id}', digest {} et mode '{}'",
                candidate_content_hash.as_prefixed_str(),
                mode.as_str()
            ),
        ));
    }
    Ok(())
}

fn publish_automation_version_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &PublishAutomationVersionRequest,
    validated_modes: &[(
        AutomationMode,
        AutomationModelPolicy,
        AutomationModePublicationSpec,
    )],
    digest: Sha256Digest,
) -> Result<AutomationVersionCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        let version = read_automation_version_conn(tx, &req.automation_version_id)?;
        return Ok(AutomationVersionCommit {
            version,
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    let draft = read_automation_draft_conn(tx, &req.draft_id)?;
    ensure_scope_not_frozen_tx(tx, Some(draft.project_id), Some(&req.scope_owner_key), None)?;
    let eval_report_id = verify_publication_prerequisites_tx(tx, req, &draft, validated_modes)?;

    let max_ver: i64 = tx.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM registry_versions
         WHERE entry_kind = 'automation' AND scope_kind = ?1
           AND scope_owner_key = ?2 AND entry_id = ?3",
        params![req.scope_kind, req.scope_owner_key, draft.entry_id],
        |r| r.get(0),
    )?;
    let expected_prev = i64::from(req.expected_previous_version);
    if max_ver != expected_prev {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(u64::try_from(max_ver).unwrap_or(0)),
            expected_revision: Revision::new(u64::from(req.expected_previous_version)),
            command_id: Some(req.command_id),
        });
    }
    let next_version = expected_prev + 1;
    let entry_rev: Option<i64> = tx
        .query_row(
            "SELECT revision FROM registry_entries
             WHERE entry_kind = 'automation' AND scope_kind = ?1
               AND scope_owner_key = ?2 AND entry_id = ?3",
            params![req.scope_kind, req.scope_owner_key, draft.entry_id],
            |r| r.get(0),
        )
        .optional()?;
    let new_entry_rev = entry_rev.map_or(1, |r| r + 1);
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            command_type: "PublishAutomationVersion",
            command_digest: digest,
            aggregate_kind: AggregateKind::AutomationVersion,
            aggregate_id: &req.automation_version_id,
            new_revision: Revision::new(u64::try_from(next_version).unwrap_or(1)),
            project_id: Some(draft.project_id),
            event_type: "AutomationVersionPublished",
            payload: json!({
                "automation_version_id": req.automation_version_id,
                "registry_version_id": req.registry_version_id,
                "draft_id": req.draft_id,
                "version": next_version,
            }),
            result_ref: Some(format!("automation-version:{}", req.automation_version_id)),
        },
    )?;

    insert_published_automation_rows_tx(
        tx,
        now,
        req,
        &draft,
        &eval_report_id,
        validated_modes,
        entry_rev.is_some(),
        new_entry_rev,
        next_version,
    )?;

    let version = read_automation_version_conn(tx, &req.automation_version_id)?;
    Ok(AutomationVersionCommit {
        version,
        receipt,
        replayed: false,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique groupée dans registry_entries, registry_versions, automation_versions, automation_version_modes et automation_drafts"
)]
fn insert_published_automation_rows_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    req: &PublishAutomationVersionRequest,
    draft: &AutomationDraftRecord,
    eval_report_id: &str,
    validated_modes: &[(
        AutomationMode,
        AutomationModelPolicy,
        AutomationModePublicationSpec,
    )],
    entry_exists: bool,
    new_entry_rev: i64,
    next_version: i64,
) -> Result<(), StoreError> {
    if entry_exists {
        tx.execute(
            "UPDATE registry_entries SET state = 'active', revision = ?1
             WHERE entry_kind = 'automation' AND scope_kind = ?2
               AND scope_owner_key = ?3 AND entry_id = ?4",
            params![
                new_entry_rev,
                req.scope_kind,
                req.scope_owner_key,
                draft.entry_id
            ],
        )?;
    } else {
        tx.execute(
            "INSERT INTO registry_entries
             (entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
             VALUES ('automation', ?1, ?2, ?3, 'active', 1)",
            params![req.scope_kind, req.scope_owner_key, draft.entry_id],
        )?;
    }
    tx.execute(
        "INSERT INTO registry_versions
         (registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version,
          schema_version, content_hash, publication_state, author_principal_id,
          discovery_receipt_id, evaluation_report_id, published_at_ms)
         VALUES (?1, 'automation', ?2, ?3, ?4, ?5, 1, ?6, 'published', ?7, ?8, ?9, ?10)",
        params![
            req.registry_version_id,
            req.scope_kind,
            req.scope_owner_key,
            draft.entry_id,
            next_version,
            draft.content_hash.as_prefixed_str(),
            req.author_principal_id,
            req.discovery_receipt_id,
            eval_report_id,
            now.as_i64(),
        ],
    )?;
    tx.execute(
        "INSERT INTO automation_versions
         (automation_version_id, registry_version_id, parameter_schema_hash, content_hash)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            req.automation_version_id,
            req.registry_version_id,
            req.parameter_schema_hash.as_prefixed_str(),
            draft.content_hash.as_prefixed_str(),
        ],
    )?;
    for (mode, policy, spec) in validated_modes {
        tx.execute(
            "INSERT INTO automation_version_modes
             (automation_version_id, automation_mode, workflow_version_id, model_policy,
              driver_manifest_hash, contract_manifest_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                req.automation_version_id,
                mode.as_str(),
                spec.workflow_version_id,
                policy.as_str(),
                spec.driver_manifest_hash.as_prefixed_str(),
                spec.contract_manifest_hash.as_prefixed_str(),
            ],
        )?;
    }
    let new_draft_rev = draft.revision.next();
    tx.execute(
        "UPDATE automation_drafts SET state = 'published', revision = ?1, updated_at_ms = ?2
         WHERE draft_id = ?3",
        params![rev_to_i64(new_draft_rev)?, now.as_i64(), req.draft_id],
    )?;
    Ok(())
}

fn prepare_automation_data_content(
    store: &UnleashStore,
    req: &ImportAutomationDataRequest,
    content: &AutomationDataContent,
    field: &'static str,
    staged: &mut Vec<(&'static str, PreparedObjectHandle)>,
) -> Result<Sha256Digest, StoreError> {
    match content {
        AutomationDataContent::ExistingLiveObject { content_hash } => Ok(*content_hash),
        AutomationDataContent::RawBytes { bytes, media_type } => {
            require_non_empty(media_type, "media_type")?;
            if bytes.len() > MAX_AUTOMATION_DATA_BYTES {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: format!(
                        "données d'automatisation trop volumineuses ({} > {MAX_AUTOMATION_DATA_BYTES} octets)",
                        bytes.len()
                    ),
                });
            }
            let daemon = store.daemon_state()?;
            if req.authority_generation != daemon.authority_generation {
                return Err(StoreError::StaleAuthorityGeneration {
                    expected: daemon.authority_generation,
                    actual: req.authority_generation,
                    command_id: Some(req.command_id),
                });
            }
            ensure_command_write_mode(&daemon)?;
            let hash = Sha256Digest::from_bytes(bytes);
            let handle = store.prepare_object(PrepareObjectRequest {
                object_hash: hash,
                byte_length: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                media_type: media_type.clone(),
                owner_kind: "automation_data_revision".to_owned(),
                owner_id: req.data_revision_id.clone(),
            })?;
            staged.push((field, handle.clone()));
            if !handle.already_live && handle.is_physical_writer {
                store.write_prepared_object_bytes(&handle, bytes)?;
            }
            verify_object_file_before_publish(store.config(), &handle.relative_path, hash)?;
            Ok(hash)
        }
    }
}

fn import_automation_data_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &ImportAutomationDataRequest,
    content_hash: Sha256Digest,
    staged: &[(&str, PreparedObjectHandle)],
    digest: Sha256Digest,
) -> Result<AutomationDataRevisionCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        for (_, handle) in staged {
            tx_release_pin(tx, now, &handle.pin_id)?;
        }
        let revision = read_automation_data_revision_conn(tx, &req.data_revision_id)?;
        return Ok(AutomationDataRevisionCommit {
            revision,
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    let project_id = load_source_binding_project_tx(tx, &req.source_binding_id)?;
    ensure_scope_not_frozen_tx(tx, project_id, None, None)?;
    if let Some(ref parent_id) = req.parent_data_revision_id {
        let parent_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_data_revisions WHERE data_revision_id = ?1)",
            [parent_id],
            |r| r.get(0),
        )?;
        if !parent_exists {
            return Err(StoreError::NotFound(format!(
                "révision de données parente introuvable : '{parent_id}'"
            )));
        }
    }
    for (field, handle) in staged {
        tx_publish_object_reference(
            tx,
            cfg.id_generator.as_ref(),
            now,
            &PublishObjectReferenceRequest {
                pin_id: handle.pin_id.clone(),
                object_hash: handle.object_hash,
                object_generation: handle.object_generation,
                owner_kind: "automation_data_revision".to_owned(),
                owner_id: req.data_revision_id.clone(),
                source_field: (*field).to_owned(),
            },
        )?;
    }
    require_live_object_tx(tx, content_hash)?;
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            command_type: "ImportAutomationData",
            command_digest: digest,
            aggregate_kind: AggregateKind::AutomationDataRevision,
            aggregate_id: &req.data_revision_id,
            new_revision: Revision::new(1),
            project_id,
            event_type: "AutomationDataImported",
            payload: json!({
                "data_revision_id": req.data_revision_id,
                "source_binding_id": req.source_binding_id,
                "content_hash": content_hash.as_prefixed_str(),
                "row_count": req.row_count,
            }),
            result_ref: Some(format!("automation-data:{}", req.data_revision_id)),
        },
    )?;
    tx.execute(
        "INSERT INTO automation_data_revisions
         (data_revision_id, source_binding_id, parent_data_revision_id,
          correction_provenance_ref, schema_hash, parser_profile_hash, content_hash,
          row_count, validation_receipt_id, validation_report_id, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10)",
        params![
            req.data_revision_id,
            req.source_binding_id,
            req.parent_data_revision_id,
            req.correction_provenance_ref,
            req.schema_hash.as_prefixed_str(),
            req.parser_profile_hash.as_prefixed_str(),
            content_hash.as_prefixed_str(),
            u64_to_i64(req.row_count, "row_count")?,
            receipt.receipt_id.to_string(),
            now.as_i64(),
        ],
    )?;
    let revision = read_automation_data_revision_conn(tx, &req.data_revision_id)?;
    Ok(AutomationDataRevisionCommit {
        revision,
        receipt,
        replayed: false,
    })
}

fn load_source_binding_project_tx(
    tx: &Transaction<'_>,
    source_binding_id: &str,
) -> Result<Option<ProjectId>, StoreError> {
    let binding_project: Option<String> = tx
        .query_row(
            "SELECT project_id FROM source_bindings WHERE source_binding_id = ?1",
            [source_binding_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(proj_str) = binding_project else {
        return Err(StoreError::NotFound(format!(
            "source_binding introuvable : '{source_binding_id}'"
        )));
    };
    Ok(proj_str.parse().ok())
}

fn verify_checkpoint_run_step_tx(
    tx: &Transaction<'_>,
    run_id: RunId,
    step_id: StepId,
    has_supervisor_invocation: bool,
) -> Result<Option<ProjectId>, StoreError> {
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT r.state, s.state, m.project_id
             FROM step_instances s
             JOIN workflow_runs r ON r.run_id = s.run_id
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE s.step_id = ?1 AND s.run_id = ?2",
            params![step_id.to_string(), run_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((run_state, step_state, proj_str)) = row else {
        return Err(StoreError::NotFound(format!(
            "step {step_id} introuvable sur le run {run_id}"
        )));
    };
    let project_id: Option<ProjectId> = proj_str.parse().ok();
    ensure_scope_not_frozen_tx(tx, project_id, None, Some(run_id))?;
    if matches!(run_state.as_str(), "succeeded" | "failed" | "cancelled") {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!("le run {run_id} est terminal ('{run_state}')"),
        ));
    }
    if matches!(step_state.as_str(), "succeeded" | "failed" | "cancelled") {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!("l'étape {step_id} est terminale ('{step_state}')"),
        ));
    }
    if has_supervisor_invocation {
        let is_replay_run: bool = tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM automation_runs WHERE run_id = ?1 AND automation_mode = 'replay'
             ) OR EXISTS(
                 SELECT 1 FROM automation_evaluations WHERE evaluation_run_id = ?1 AND automation_mode = 'replay'
             )",
            [run_id.to_string()],
            |r| r.get(0),
        )?;
        if is_replay_run {
            return Err(contract_err(
                ReasonCode::ModelCallsForbidden,
                "supervisor_invocation_id interdit sur un run d'automatisation en mode replay",
            ));
        }
    }
    Ok(project_id)
}

struct VersionRegistryTarget {
    reg_ver_id: String,
    current_state: String,
    scope_kind: String,
    scope_owner_key: String,
    entry_id: String,
    current_rev: Revision,
}

fn load_version_registry_target_tx(
    tx: &Transaction<'_>,
    automation_version_id: &str,
) -> Result<VersionRegistryTarget, StoreError> {
    let row: Option<(String, String, String, String, String, i64)> = tx
        .query_row(
            "SELECT rv.registry_version_id, rv.publication_state, rv.scope_kind,
                    rv.scope_owner_key, rv.entry_id, re.revision
             FROM automation_versions av
             JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
             JOIN registry_entries re ON re.entry_kind = rv.entry_kind
              AND re.scope_kind = rv.scope_kind
              AND re.scope_owner_key = rv.scope_owner_key
              AND re.entry_id = rv.entry_id
             WHERE av.automation_version_id = ?1",
            [automation_version_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((reg_ver_id, current_state, scope_kind, scope_owner_key, entry_id, entry_rev_i64)) =
        row
    else {
        return Err(StoreError::NotFound(format!(
            "version d'automatisation introuvable : '{automation_version_id}'"
        )));
    };
    Ok(VersionRegistryTarget {
        reg_ver_id,
        current_state,
        scope_kind,
        scope_owner_key,
        entry_id,
        current_rev: Revision::new(u64::try_from(entry_rev_i64).unwrap_or(0)),
    })
}

fn transition_version_publication_state_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    params_in: &VersionLifecycleParams<'_>,
) -> Result<AutomationVersionLifecycleCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        params_in.actor_id,
        params_in.command_id,
        params_in.authority_generation,
        params_in.digest,
    )? {
        let (reg_ver_id, pub_state, reg_rev) =
            read_version_lifecycle_state(tx, params_in.automation_version_id)?;
        return Ok(AutomationVersionLifecycleCommit {
            automation_version_id: params_in.automation_version_id.to_owned(),
            registry_version_id: reg_ver_id,
            publication_state: pub_state,
            registry_revision: reg_rev,
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    let target = load_version_registry_target_tx(tx, params_in.automation_version_id)?;
    let scope_project = if target.scope_kind == "project" {
        target.scope_owner_key.parse().ok()
    } else {
        None
    };
    ensure_scope_not_frozen_tx(tx, scope_project, Some(&target.scope_owner_key), None)?;
    if target.current_rev != params_in.expected_registry_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: target.current_rev,
            expected_revision: params_in.expected_registry_revision,
            command_id: Some(params_in.command_id),
        });
    }
    if target.current_state == "revoked" && params_in.target_state != "revoked" {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!(
                "la version '{}' est déjà révoquée et ne peut pas devenir '{}'",
                params_in.automation_version_id, params_in.target_state
            ),
        ));
    }
    let new_rev = target.current_rev.next();
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: params_in.actor_id,
            command_id: params_in.command_id,
            request_id: params_in.request_id,
            command_type: params_in.command_type,
            command_digest: params_in.digest,
            aggregate_kind: AggregateKind::AutomationVersion,
            aggregate_id: params_in.automation_version_id,
            new_revision: new_rev,
            project_id: scope_project,
            event_type: params_in.event_type,
            payload: json!({
                "automation_version_id": params_in.automation_version_id,
                "registry_version_id": target.reg_ver_id,
                "publication_state": params_in.target_state,
                "reason": params_in.reason,
            }),
            result_ref: Some(format!(
                "automation-version:{}",
                params_in.automation_version_id
            )),
        },
    )?;
    tx.execute(
        "UPDATE registry_versions SET publication_state = ?1 WHERE registry_version_id = ?2",
        params![params_in.target_state, target.reg_ver_id],
    )?;
    tx.execute(
        "UPDATE registry_entries SET revision = ?1
         WHERE entry_kind = 'automation' AND scope_kind = ?2
           AND scope_owner_key = ?3 AND entry_id = ?4",
        params![
            rev_to_i64(new_rev)?,
            target.scope_kind,
            target.scope_owner_key,
            target.entry_id
        ],
    )?;
    Ok(AutomationVersionLifecycleCommit {
        automation_version_id: params_in.automation_version_id.to_owned(),
        registry_version_id: target.reg_ver_id,
        publication_state: params_in.target_state.to_owned(),
        registry_revision: new_rev,
        receipt,
        replayed: false,
    })
}

fn read_version_lifecycle_state(
    conn: &Connection,
    automation_version_id: &str,
) -> Result<(String, String, Revision), StoreError> {
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT rv.registry_version_id, rv.publication_state, re.revision
             FROM automation_versions av
             JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
             JOIN registry_entries re ON re.entry_kind = rv.entry_kind
              AND re.scope_kind = rv.scope_kind
              AND re.scope_owner_key = rv.scope_owner_key
              AND re.entry_id = rv.entry_id
             WHERE av.automation_version_id = ?1",
            [automation_version_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((reg_ver_id, pub_state, rev_i64)) = row else {
        return Err(StoreError::NotFound(format!(
            "version d'automatisation introuvable : '{automation_version_id}'"
        )));
    };
    Ok((
        reg_ver_id,
        pub_state,
        Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
    ))
}

fn validate_mode_policy_pair(
    mode: AutomationMode,
    policy: AutomationModelPolicy,
) -> Result<(), StoreError> {
    let ok = matches!(
        (mode, policy),
        (AutomationMode::Replay, AutomationModelPolicy::Forbidden)
            | (
                AutomationMode::Supervised,
                AutomationModelPolicy::AllowedBounded
            )
    );
    if !ok {
        return Err(contract_err(
            ReasonCode::AutomationModePolicyMismatch,
            format!(
                "combinaison mode='{}' / model_policy='{}' invalide",
                mode.as_str(),
                policy.as_str()
            ),
        ));
    }
    Ok(())
}

fn validate_publication_modes(
    specs: &[AutomationModePublicationSpec],
) -> Result<
    Vec<(
        AutomationMode,
        AutomationModelPolicy,
        AutomationModePublicationSpec,
    )>,
    StoreError,
> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let mode = AutomationMode::parse_publishable(&spec.automation_mode)?;
        let policy = AutomationModelPolicy::parse(&spec.model_policy)?;
        validate_mode_policy_pair(mode, policy)?;
        require_non_empty(&spec.workflow_version_id, "workflow_version_id")?;
        if !seen.insert(mode.as_str()) {
            return Err(StoreError::InvalidArgument {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message: format!("mode publié en double : '{}'", mode.as_str()),
            });
        }
        out.push((mode, policy, spec.clone()));
    }
    Ok(out)
}

fn read_automation_draft_conn(
    conn: &Connection,
    draft_id: &str,
) -> Result<AutomationDraftRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT draft_id, project_id, entry_id, origin_kind, source_automation_version_id,
                    source_run_id, discovery_receipt_id, design_invocation_id, content_hash,
                    supported_modes_json, validation_report_id, state, revision,
                    created_by_principal_id, created_at_ms, updated_at_ms
             FROM automation_drafts
             WHERE draft_id = ?1",
            [draft_id],
            parse_draft_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "brouillon d'automatisation introuvable : '{draft_id}'"
        ))),
    }
}

fn parse_draft_row(
    row: &Row<'_>,
) -> Result<Result<AutomationDraftRecord, StoreError>, rusqlite::Error> {
    let draft_id: String = row.get(0)?;
    let project_str: String = row.get(1)?;
    let entry_id: String = row.get(2)?;
    let origin_str: String = row.get(3)?;
    let source_ver: Option<String> = row.get(4)?;
    let source_run_str: Option<String> = row.get(5)?;
    let discovery_receipt_id: Option<String> = row.get(6)?;
    let design_inv_str: Option<String> = row.get(7)?;
    let content_hash_str: String = row.get(8)?;
    let modes_json: String = row.get(9)?;
    let validation_report_id: Option<String> = row.get(10)?;
    let state_str: String = row.get(11)?;
    let revision_i64: i64 = row.get(12)?;
    let created_by_principal_id: String = row.get(13)?;
    let created_at_ms: i64 = row.get(14)?;
    let updated_at_ms: i64 = row.get(15)?;

    let parsed = (|| -> Result<AutomationDraftRecord, StoreError> {
        Ok(AutomationDraftRecord {
            draft_id,
            project_id: project_str.parse()?,
            entry_id,
            origin_kind: AutomationOriginKind::parse(&origin_str)?,
            source_automation_version_id: source_ver,
            source_run_id: source_run_str.map(|s| s.parse()).transpose()?,
            discovery_receipt_id,
            design_invocation_id: design_inv_str.map(|s| s.parse()).transpose()?,
            content_hash: content_hash_str.parse()?,
            supported_modes: serde_json::from_str(&modes_json)?,
            validation_report_id,
            state: AutomationDraftState::parse(&state_str)?,
            revision: Revision::new(u64::try_from(revision_i64).unwrap_or(0)),
            created_by_principal_id,
            created_at_ms: TimestampMs::new(created_at_ms),
            updated_at_ms: TimestampMs::new(updated_at_ms),
        })
    })();
    Ok(parsed)
}

fn read_evaluation_report_conn(
    conn: &Connection,
    evaluation_report_id: &str,
) -> Result<EvaluationReportRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT evaluation_report_id, subject_kind, subject_id, required_checks,
                    judge_policy, result, content_hash, created_at_ms
             FROM evaluation_reports
             WHERE evaluation_report_id = ?1",
            [evaluation_report_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((id, subject_kind, subject_id, required_checks, judge_policy, result, hash_str, ts)) =
        row
    else {
        return Err(StoreError::NotFound(format!(
            "rapport d'évaluation introuvable : '{evaluation_report_id}'"
        )));
    };
    Ok(EvaluationReportRecord {
        evaluation_report_id: id,
        subject_kind,
        subject_id,
        required_checks,
        judge_policy,
        result,
        content_hash: hash_str.parse()?,
        created_at_ms: TimestampMs::new(ts),
    })
}

fn read_automation_evaluation_conn(
    conn: &Connection,
    evaluation_id: &str,
) -> Result<AutomationEvaluationRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT evaluation_id, draft_id, draft_revision, candidate_content_hash,
                    qualification_workflow_version_id, evaluation_run_id, data_revision_id,
                    automation_mode, model_policy, target_category, target_ref, evaluation_report_id,
                    model_dispatch_count, model_denied_attempt_count, state, limitations_json,
                    command_receipt_id, revision, created_at_ms, completed_at_ms
             FROM automation_evaluations
             WHERE evaluation_id = ?1",
            [evaluation_id],
            parse_evaluation_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "évaluation d'automatisation introuvable : '{evaluation_id}'"
        ))),
    }
}

fn parse_evaluation_row(
    row: &Row<'_>,
) -> Result<Result<AutomationEvaluationRecord, StoreError>, rusqlite::Error> {
    let evaluation_id: String = row.get(0)?;
    let draft_id: String = row.get(1)?;
    let draft_rev_i64: i64 = row.get(2)?;
    let candidate_hash: String = row.get(3)?;
    let qual_wf_ver: String = row.get(4)?;
    let eval_run_str: String = row.get(5)?;
    let data_revision_id: Option<String> = row.get(6)?;
    let mode_str: String = row.get(7)?;
    let policy_str: String = row.get(8)?;
    let target_cat_str: String = row.get(9)?;
    let target_ref: String = row.get(10)?;
    let evaluation_report_id: Option<String> = row.get(11)?;
    let dispatch_cnt: i64 = row.get(12)?;
    let denied_cnt: i64 = row.get(13)?;
    let state_str: String = row.get(14)?;
    let limitations_json: String = row.get(15)?;
    let receipt_str: String = row.get(16)?;
    let revision_i64: i64 = row.get(17)?;
    let created_at_ms: i64 = row.get(18)?;
    let completed_at_ms: Option<i64> = row.get(19)?;

    let parsed = (|| -> Result<AutomationEvaluationRecord, StoreError> {
        Ok(AutomationEvaluationRecord {
            evaluation_id,
            draft_id,
            draft_revision: Revision::new(u64::try_from(draft_rev_i64).unwrap_or(0)),
            candidate_content_hash: candidate_hash.parse()?,
            qualification_workflow_version_id: qual_wf_ver,
            evaluation_run_id: eval_run_str.parse()?,
            data_revision_id,
            automation_mode: AutomationMode::parse_publishable(&mode_str)?,
            model_policy: AutomationModelPolicy::parse(&policy_str)?,
            target_category: AutomationTargetCategory::parse(&target_cat_str)?,
            target_ref,
            evaluation_report_id,
            model_dispatch_count: u64::try_from(dispatch_cnt).unwrap_or(0),
            model_denied_attempt_count: u64::try_from(denied_cnt).unwrap_or(0),
            state: AutomationEvaluationState::parse(&state_str)?,
            limitations: serde_json::from_str(&limitations_json)?,
            command_receipt_id: receipt_str.parse()?,
            revision: Revision::new(u64::try_from(revision_i64).unwrap_or(0)),
            created_at_ms: TimestampMs::new(created_at_ms),
            completed_at_ms: completed_at_ms.map(TimestampMs::new),
        })
    })();
    Ok(parsed)
}

fn read_automation_version_conn(
    conn: &Connection,
    automation_version_id: &str,
) -> Result<AutomationVersionRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT av.automation_version_id, av.registry_version_id, rv.scope_kind,
                    rv.scope_owner_key, rv.entry_id, rv.version, rv.publication_state,
                    av.parameter_schema_hash, av.content_hash, rv.published_at_ms
             FROM automation_versions av
             JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
             WHERE av.automation_version_id = ?1",
            [automation_version_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, i64>(9)?,
                ))
            },
        )
        .optional()?;
    let Some((
        id,
        registry_version_id,
        scope_kind,
        scope_owner_key,
        entry_id,
        version_i64,
        publication_state,
        param_hash_str,
        content_hash_str,
        published_at_ms,
    )) = row
    else {
        return Err(StoreError::NotFound(format!(
            "version d'automatisation introuvable : '{automation_version_id}'"
        )));
    };
    let modes = read_version_modes_conn(conn, &id)?;
    Ok(AutomationVersionRecord {
        automation_version_id: id,
        registry_version_id,
        scope_kind,
        scope_owner_key,
        entry_id,
        version: u32::try_from(version_i64).unwrap_or(0),
        publication_state,
        parameter_schema_hash: param_hash_str.parse()?,
        content_hash: content_hash_str.parse()?,
        modes,
        published_at_ms: TimestampMs::new(published_at_ms),
    })
}

fn read_version_modes_conn(
    conn: &Connection,
    automation_version_id: &str,
) -> Result<Vec<AutomationVersionModeRecord>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT automation_version_id, automation_mode, workflow_version_id, model_policy,
                driver_manifest_hash, contract_manifest_hash
         FROM automation_version_modes
         WHERE automation_version_id = ?1
         ORDER BY automation_mode ASC",
    )?;
    let rows = stmt.query_map([automation_version_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for item in rows {
        let (ver_id, mode_str, wf_ver, policy_str, driver_hash, contract_hash) = item?;
        out.push(AutomationVersionModeRecord {
            automation_version_id: ver_id,
            automation_mode: AutomationMode::parse_publishable(&mode_str)?,
            workflow_version_id: wf_ver,
            model_policy: AutomationModelPolicy::parse(&policy_str)?,
            driver_manifest_hash: driver_hash.parse()?,
            contract_manifest_hash: contract_hash.parse()?,
        });
    }
    Ok(out)
}

fn read_automation_data_revision_conn(
    conn: &Connection,
    data_revision_id: &str,
) -> Result<AutomationDataRevisionRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT data_revision_id, source_binding_id, parent_data_revision_id,
                    correction_provenance_ref, schema_hash, parser_profile_hash, content_hash,
                    row_count, validation_receipt_id, validation_report_id, created_at_ms
             FROM automation_data_revisions
             WHERE data_revision_id = ?1",
            [data_revision_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, i64>(10)?,
                ))
            },
        )
        .optional()?;
    let Some((
        id,
        source_binding_id,
        parent_data_revision_id,
        correction_provenance_ref,
        schema_hash_str,
        parser_hash_str,
        content_hash_str,
        row_count,
        receipt_str,
        validation_report_id,
        created_at_ms,
    )) = row
    else {
        return Err(StoreError::NotFound(format!(
            "révision de données introuvable : '{data_revision_id}'"
        )));
    };
    Ok(AutomationDataRevisionRecord {
        data_revision_id: id,
        source_binding_id,
        parent_data_revision_id,
        correction_provenance_ref,
        schema_hash: schema_hash_str.parse()?,
        parser_profile_hash: parser_hash_str.parse()?,
        content_hash: content_hash_str.parse()?,
        row_count: u64::try_from(row_count).unwrap_or(0),
        validation_receipt_id: receipt_str.parse()?,
        validation_report_id,
        created_at_ms: TimestampMs::new(created_at_ms),
    })
}

fn read_supervision_checkpoint_conn(
    conn: &Connection,
    checkpoint_id: &str,
) -> Result<SupervisionCheckpointRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT checkpoint_id, run_id, step_id, checkpoint_name, ordinal, observation_status,
                    safe_to_continue, effect_state, observation_evidence_id, supervisor_invocation_id,
                    decision, decision_reason, decision_evidence_bundle_id, state, revision,
                    created_at_ms, decided_at_ms, data_workspace_id
             FROM supervision_checkpoints
             WHERE checkpoint_id = ?1",
            [checkpoint_id],
            parse_checkpoint_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "point de contrôle de supervision introuvable : '{checkpoint_id}'"
        ))),
    }
}

fn parse_checkpoint_row(
    row: &Row<'_>,
) -> Result<Result<SupervisionCheckpointRecord, StoreError>, rusqlite::Error> {
    let checkpoint_id: String = row.get(0)?;
    let run_str: String = row.get(1)?;
    let step_str: String = row.get(2)?;
    let checkpoint_name: String = row.get(3)?;
    let ordinal: i64 = row.get(4)?;
    let obs_str: String = row.get(5)?;
    let safe_int: i64 = row.get(6)?;
    let effect_state: String = row.get(7)?;
    let observation_evidence_id: Option<String> = row.get(8)?;
    let sup_inv_str: Option<String> = row.get(9)?;
    let decision_str: Option<String> = row.get(10)?;
    let decision_reason: Option<String> = row.get(11)?;
    let decision_evidence_bundle_id: Option<String> = row.get(12)?;
    let state_str: String = row.get(13)?;
    let revision_i64: i64 = row.get(14)?;
    let created_at_ms: i64 = row.get(15)?;
    let decided_at_ms: Option<i64> = row.get(16)?;
    let data_workspace_id: Option<String> = row.get(17)?;

    let parsed = (|| -> Result<SupervisionCheckpointRecord, StoreError> {
        Ok(SupervisionCheckpointRecord {
            checkpoint_id,
            run_id: run_str.parse()?,
            step_id: step_str.parse()?,
            checkpoint_name,
            ordinal: u64::try_from(ordinal).unwrap_or(0),
            observation_status: SupervisionObservationStatus::parse(&obs_str)?,
            safe_to_continue: safe_int != 0,
            effect_state,
            observation_evidence_id,
            supervisor_invocation_id: sup_inv_str.map(|s| s.parse()).transpose()?,
            decision: decision_str
                .as_deref()
                .map(SupervisionDecision::parse)
                .transpose()?,
            decision_reason,
            decision_evidence_bundle_id,
            state: SupervisionCheckpointState::parse(&state_str)?,
            revision: Revision::new(u64::try_from(revision_i64).unwrap_or(0)),
            created_at_ms: TimestampMs::new(created_at_ms),
            decided_at_ms: decided_at_ms.map(TimestampMs::new),
            data_workspace_id,
        })
    })();
    Ok(parsed)
}

fn escape_sql_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('%');
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

fn search_automations_conn(
    conn: &Connection,
    query: &SearchAutomationsQuery,
    limit: i64,
) -> Result<Vec<AutomationSummary>, StoreError> {
    let mode_filter = query.mode.map(|m| m.as_str().to_owned());
    let text_like = query.text_query.as_deref().map(escape_sql_like);
    let mut stmt = conn.prepare(
        "SELECT av.automation_version_id, rv.entry_id, rv.scope_kind, rv.scope_owner_key,
                rv.version, rv.publication_state, av.content_hash, rv.published_at_ms
         FROM automation_versions av
         JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
         WHERE (?1 IS NULL OR rv.scope_kind = ?1)
           AND (?2 IS NULL OR rv.scope_owner_key = ?2)
           AND (?3 IS NULL OR rv.publication_state = ?3)
           AND (?4 IS NULL OR rv.entry_id LIKE ?4 ESCAPE '\\' OR av.automation_version_id LIKE ?4 ESCAPE '\\')
           AND (?5 IS NULL OR EXISTS(
               SELECT 1 FROM automation_version_modes m
               WHERE m.automation_version_id = av.automation_version_id
                 AND m.automation_mode = ?5
           ))
         ORDER BY rv.published_at_ms DESC, av.automation_version_id ASC
         LIMIT ?6",
    )?;
    let rows = stmt.query_map(
        params![
            query.scope_kind,
            query.scope_owner_key,
            query.publication_state,
            text_like,
            mode_filter,
            limit,
        ],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
            ))
        },
    )?;
    let mut out = Vec::new();
    for item in rows {
        let (
            automation_version_id,
            entry_id,
            scope_kind,
            scope_owner_key,
            version_i64,
            publication_state,
            content_hash_str,
            published_at_ms,
        ) = item?;
        let mode_records = read_version_modes_conn(conn, &automation_version_id)?;
        out.push(AutomationSummary {
            automation_version_id,
            entry_id,
            scope_kind,
            scope_owner_key,
            version: u32::try_from(version_i64).unwrap_or(0),
            publication_state,
            modes: mode_records
                .into_iter()
                .map(|m| m.automation_mode)
                .collect(),
            content_hash: content_hash_str.parse()?,
            published_at_ms: TimestampMs::new(published_at_ms),
        });
    }
    Ok(out)
}

/// Calcule le digest canonique d'idempotence incluant `command_type` et `authority_generation`
/// tout en excluant rigoureusement `request_id` (`B1`/`E1`/`E2`).
pub(crate) fn compute_idempotent_command_digest<T: Serialize>(
    command_type: &str,
    authority_generation: AuthorityGeneration,
    req: &T,
) -> Result<Sha256Digest, StoreError> {
    let mut payload = serde_json::to_value(req)?;
    if let Some(map) = payload.as_object_mut() {
        map.remove("request_id");
    }
    Ok(canonical_sha256(&json!({
        "command_type": command_type,
        "authority_generation": authority_generation,
        "payload": payload,
    }))?)
}

/// Vérifie d'abord la lignée d'autorité (`REQ-REC-005`/`007`) AVANT tout lookup dans
/// `command_receipts`, puis vérifie la concordance de lignée et de digest canonique.
pub(crate) fn check_lineage_and_idempotency_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    actor_id: &ActorId,
    command_id: CommandId,
    req_authority: AuthorityGeneration,
    digest: Sha256Digest,
) -> Result<Option<CommandReceipt>, StoreError> {
    if req_authority != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: req_authority,
            command_id: Some(command_id),
        });
    }
    let row: Option<(String, String, String, String, Option<String>)> = tx
        .query_row(
            "SELECT receipt_id, authority_generation, command_digest, response_state, response_json
             FROM command_receipts
             WHERE actor_id = ?1 AND command_id = ?2",
            params![actor_id.as_str(), command_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((receipt_id_str, stored_auth, stored_digest, response_state, response_json)) = row
    else {
        return Ok(None);
    };
    if stored_auth != daemon.authority_generation.to_string()
        || stored_digest != digest.as_prefixed_str()
    {
        return Err(StoreError::IdempotencyConflict { command_id });
    }
    if response_state == "tombstone" {
        return Err(StoreError::IdempotencyWindowExpired {
            command_id,
            receipt_id: receipt_id_str.parse()?,
        });
    }
    let json_str = response_json
        .ok_or_else(|| StoreError::InvariantViolation("reçu full sans response_json".to_owned()))?;
    Ok(Some(serde_json::from_str(&json_str)?))
}

/// Insère atomiquement l'événement dans `events` et le reçu dans `command_receipts`.
pub(crate) fn record_event_and_receipt(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    meta: ReceiptCommandMeta<'_>,
) -> Result<CommandReceipt, StoreError> {
    let receipt_id = ReceiptId::from_uuid(cfg.id_generator.new_uuid());
    let event_id = cfg.id_generator.new_uuid();
    let agg_uuid = aggregate_uuid(meta.aggregate_id);
    let agg_uuid_str = agg_uuid.to_string();
    let agg_type = meta.aggregate_kind.as_str();
    let event_rev: i64 = tx.query_row(
        "SELECT COALESCE(MAX(aggregate_revision), 0) + 1 FROM events
         WHERE aggregate_type = ?1 AND aggregate_id = ?2",
        params![agg_type, agg_uuid_str],
        |r| r.get(0),
    )?;
    let payload_json = serde_json::to_string(&meta.payload)?;
    let payload_hash = canonical_sha256(&meta.payload)?;
    let receipt_id_str = receipt_id.to_string();
    let cmd_str = meta.command_id.to_string();
    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
          recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
          command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
          correlation_id)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, 1, ?7, ?8, ?8, ?9, ?9, ?10, 'full', ?11, 'project',
                 ?8, ?12, 'command', ?13, ?13, ?4)",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            agg_type,
            agg_uuid_str,
            event_rev,
            meta.event_type,
            meta.project_id.map(|id| id.to_string()),
            meta.actor_id.as_str(),
            now.as_i64(),
            payload_json,
            payload_hash.as_prefixed_str(),
            cmd_str,
            receipt_id_str,
        ],
    )?;
    let seq = tx.last_insert_rowid();
    let accepted_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now.as_i64())
        .unwrap_or(chrono::DateTime::UNIX_EPOCH);
    let receipt = CommandReceipt {
        receipt_id,
        command_id: meta.command_id,
        accepted_at,
        aggregate_id: agg_uuid,
        new_revision: meta.new_revision,
        operation_id: None,
        state: ReceiptState::Completed,
        event_cursor: EventCursor::new(
            daemon.stream_id,
            Sequence::new(u64::try_from(seq).unwrap_or(0)),
        ),
        result_ref: meta.result_ref,
    };
    let receipt_json = serde_json::to_string(&receipt)?;
    let retained_until_ms = now
        .as_i64()
        .saturating_add(i64::from(cfg.default_receipt_retention_days).saturating_mul(86_400_000));
    tx.execute(
        "INSERT INTO command_receipts
         (actor_id, command_id, authority_generation, receipt_id, request_id, command_type,
          command_digest, aggregate_id, state, response_state, response_json,
          response_retained_until_ms, first_event_seq, last_event_seq, committed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'completed', 'full', ?9, ?10, ?11, ?11, ?12)",
        params![
            meta.actor_id.as_str(),
            cmd_str,
            daemon.authority_generation.to_string(),
            receipt_id_str,
            meta.request_id.to_string(),
            meta.command_type,
            meta.command_digest.as_prefixed_str(),
            meta.aggregate_id,
            receipt_json,
            retained_until_ms,
            seq,
            now.as_i64(),
        ],
    )?;
    Ok(receipt)
}

pub(crate) fn require_active_principal_tx(
    tx: &Transaction<'_>,
    principal_id: &str,
) -> Result<(), StoreError> {
    let active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM principals WHERE principal_id = ?1 AND state = 'active')",
        [principal_id],
        |r| r.get(0),
    )?;
    if !active {
        return Err(StoreError::Unauthorized(format!(
            "principal '{principal_id}' absent ou inactif"
        )));
    }
    Ok(())
}

pub(crate) fn require_live_object_tx(
    tx: &Transaction<'_>,
    hash: Sha256Digest,
) -> Result<(), StoreError> {
    let live: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live')",
        [hash.as_prefixed_str()],
        |r| r.get(0),
    )?;
    if !live {
        return Err(StoreError::EvidenceUnavailable(format!(
            "objet CAS {hash} absent ou non live"
        )));
    }
    Ok(())
}

pub(crate) fn require_non_empty(value: &str, field: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("champ '{field}' vide"),
        });
    }
    Ok(())
}

pub(crate) fn rev_to_i64(rev: Revision) -> Result<i64, StoreError> {
    i64::try_from(rev.as_u64()).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: "révision hors plage SQLite".to_owned(),
    })
}

pub(crate) fn u64_to_i64(value: u64, field: &str) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: format!("valeur '{field}' hors plage SQLite"),
    })
}

pub(crate) fn aggregate_uuid(id: &str) -> Uuid {
    crate::events::deterministic_aggregate_uuid(id)
}

pub(crate) fn contract_err(reason: ReasonCode, message: impl Into<String>) -> StoreError {
    StoreError::ContractViolation {
        reason: Some(reason),
        message: message.into(),
    }
}

fn validate_record_supervision_checkpoint_req(
    req: &RecordSupervisionCheckpointRequest,
) -> Result<(), StoreError> {
    require_non_empty(&req.checkpoint_id, "checkpoint_id")?;
    require_non_empty(&req.checkpoint_name, "checkpoint_name")?;
    require_non_empty(&req.effect_state, "effect_state")?;
    if req.ordinal == 0 {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "ordinal de checkpoint doit être >= 1".to_owned(),
        });
    }
    if req.observation_status == SupervisionObservationStatus::Unknown && req.safe_to_continue {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            "observation_status='unknown' interdit safe_to_continue=true",
        ));
    }
    Ok(())
}

fn resolve_run_data_workspace_id_tx(
    tx: &Transaction<'_>,
    run_id: RunId,
    fallback: Option<&str>,
) -> Result<Option<String>, StoreError> {
    let from_run: Option<String> = tx
        .query_row(
            "SELECT data_workspace_id FROM workflow_runs WHERE run_id = ?1",
            [run_id.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(from_run.or_else(|| fallback.map(str::to_owned)))
}

// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle F005/F006 : décisions d'étapes (`AcceptStep`,
//! `RequestCorrection`), contrôle de run (`PauseRun`, `ResumeRun`, `CancelRun`),
//! brouillons depuis intention, normalisation canonique et simulations de workflows.

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, InvocationId, MissionId, MissionState,
    ProjectId, ReceiptId, RequestId, Revision, RunEvent, RunId, RunState, Sha256Digest, StepId,
    StepState, TimestampMs, transition_run, transition_step,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, EventCausationKind, EventCursor, ReasonCode, Sensitivity,
    canonicalize_to_string,
};

use crate::admission::{AdmissionUnit, append_event};

use crate::automations::{
    ReceiptCommandMeta, check_lineage_and_idempotency_tx, compute_idempotent_command_digest,
    contract_err, record_event_and_receipt, require_active_principal_tx, require_live_object_tx,
    require_non_empty, rev_to_i64, u64_to_i64,
};
use crate::commands::{
    AggregateKind, DaemonStateRow, EventAppendSpec, ensure_command_write_mode,
    ensure_scope_not_frozen_tx, parse_run_state, read_daemon_state_tx,
};
use crate::config::{StoreConfig, WriteCriticality};
use crate::error::StoreError;
use crate::store::{SnapshotProjection, UnleashStore};

const MAX_DRAFT_UTF8_BYTES: usize = 1_048_576;
const DEFAULT_LIST_LIMIT: u32 = 50;
const MAX_LIST_LIMIT: u32 = 200;

/// Cible exclusive (XOR strict) d'une simulation de workflow (`workflow_simulations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowSimulationTarget {
    /// Simulation d'un brouillon de `workflow_drafts`.
    Draft {
        /// Identifiant du brouillon ciblé.
        draft_id: String,
    },
    /// Simulation d'une version publiée de `workflow_versions`.
    PublishedVersion {
        /// Identifiant de la version publiée ciblée.
        workflow_version_id: String,
    },
}

/// Statut résultat d'une simulation (`workflow_simulations.result_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowSimulationStatus {
    /// Exploration complète dans la borne demandée.
    Completed,
    /// Exploration bornée partielle (`unexplored_branches` non vide ou plafond atteint).
    BoundedPartial,
    /// Échec de simulation.
    Failed,
}

impl WorkflowSimulationStatus {
    /// Représentation SQL canonique.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::BoundedPartial => "bounded_partial",
            Self::Failed => "failed",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "completed" => Ok(Self::Completed),
            "bounded_partial" => Ok(Self::BoundedPartial),
            "failed" => Ok(Self::Failed),
            other => Err(StoreError::InvariantViolation(format!(
                "result_status workflow_simulations inconnu : '{other}'"
            ))),
        }
    }
}

/// Requête `AcceptStep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptStepRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Identifiant unique attribué à l'entrée immuable `domain_decisions`.
    pub decision_id: String,
    /// Étape ciblée dans `step_instances`.
    pub step_id: StepId,
    /// Révision attendue de `step_instances`.
    pub expected_step_revision: Revision,
    /// Principal décideur actif.
    pub decided_by_principal_id: String,
    /// Époque de propriétaire éventuelle.
    pub owner_epoch: Option<u64>,
    /// Référence éventuelle au bundle de preuves examiné.
    pub evidence_bundle_id: Option<String>,
    /// Motif explicite non vide.
    pub reason: String,
    /// Détails typés enregistrés dans `domain_decisions.payload_json`.
    pub payload: Value,
    /// État cible optionnel de `step_instances` (validé par `transition_step`, hors états d'échec).
    pub advance_to: Option<StepState>,
}

/// Requête `RequestCorrection`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestCorrectionRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Identifiant unique attribué à l'entrée immuable `domain_decisions`.
    pub decision_id: String,
    /// Étape ciblée dans `step_instances`.
    pub step_id: StepId,
    /// Révision attendue de `step_instances`.
    pub expected_step_revision: Revision,
    /// Principal décideur actif.
    pub decided_by_principal_id: String,
    /// Époque de propriétaire éventuelle.
    pub owner_epoch: Option<u64>,
    /// Référence éventuelle au bundle de preuves examiné.
    pub evidence_bundle_id: Option<String>,
    /// Motif explicite de correction.
    pub reason: String,
    /// Détails structurés enregistrés dans `domain_decisions.payload_json`.
    pub payload: Value,
}

/// Requête `PauseRun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PauseRunRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Run ciblé.
    pub run_id: RunId,
    /// Révision attendue pour concurrence optimiste.
    pub expected_revision: Revision,
    /// Indique si l'appelant demande une pause directe ; forcé à `blocked` tant que des actions
    /// en vol / `outcome_unknown` / `cancel_requested` ou activités actives subsistent.
    pub activities_reconciled: bool,
    /// Motif de mise en pause.
    pub reason: String,
}

/// Requête `ResumeRun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeRunRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Run ciblé.
    pub run_id: RunId,
    /// Révision attendue pour concurrence optimiste.
    pub expected_revision: Revision,
    /// Motif de reprise.
    pub reason: String,
}

/// Requête `CancelRun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRunRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Run ciblé.
    pub run_id: RunId,
    /// Révision attendue pour concurrence optimiste.
    pub expected_revision: Revision,
    /// Si vrai et qu'aucune action en attente ni activité active ne subsiste, clôt en `cancelled`.
    pub reconcile_immediately: bool,
    /// Motif d'annulation.
    pub reason: String,
}

/// Requête `DraftWorkflowFromIntent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftWorkflowFromIntentRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Identifiant du nouveau brouillon dans `workflow_drafts`.
    pub draft_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Intention textuelle source (non vide).
    pub intent_text: String,
    /// Contenu UTF-8 initial du brouillon (<= 1 Mio).
    pub initial_text_utf8: String,
    /// Hypothèses explicites retenues lors de la mise en brouillon.
    pub assumptions: Vec<String>,
    /// Questions non résolues exposées au client.
    pub open_questions: Vec<String>,
}

/// Requête `NormalizeWorkflowDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizeWorkflowDraftRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Brouillon à normaliser.
    pub draft_id: String,
    /// Révision attendue du brouillon.
    pub expected_revision: Revision,
}

/// Requête `SimulateWorkflow` (append-only dans `workflow_simulations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulateWorkflowRequest {
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de requête corrélée (exclu du digest d'idempotence).
    pub request_id: RequestId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Lignée d'autorité attendue (`REQ-REC-005`/`007`).
    pub authority_generation: AuthorityGeneration,
    /// Identifiant unique de la simulation.
    pub simulation_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Cible exclusive : brouillon OU version publiée.
    pub target: WorkflowSimulationTarget,
    /// Rapport de validation (obligatoire et `valid` pour un brouillon).
    pub validation_report_id: Option<String>,
    /// Empreinte exacte du document simulé (vérifiée contre le brouillon ou la version).
    pub source_digest: Sha256Digest,
    /// Nom du scénario simulé.
    pub scenario_name: String,
    /// Graine déterministe de fixtures.
    pub fixture_seed: i64,
    /// Plafond de chemins explorés (>= 1).
    pub max_paths: u64,
    /// Nombre effectivement exploré (`<= max_paths`).
    pub explored_paths_count: u64,
    /// Branches non explorées.
    pub unexplored_branches: Vec<String>,
    /// Hypothèses structurées de la simulation.
    pub assumptions: Value,
    /// Trace déterministe de la simulation.
    pub trace: Value,
    /// Limitations explicites de la simulation.
    pub limitations: Vec<String>,
    /// Statut de la simulation.
    pub result_status: WorkflowSimulationStatus,
    /// Objet CAS optionnel dans `object_records`.
    pub content_hash: Option<Sha256Digest>,
}

/// Filtres pour `ListWorkflows`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListWorkflowsQuery {
    /// Filtre optionnel sur le projet de publication.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel sur `visibility` (`published`, `qualification_only`, `deprecated`, `revoked`).
    pub visibility: Option<String>,
    /// Borne maximale (`1..=200`, défaut `50`).
    pub limit: Option<u32>,
}

/// Projection d'une décision métier immuable (`domain_decisions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainDecisionRecord {
    /// Identifiant de la décision.
    pub decision_id: String,
    /// Nature de décision (`accept_step`, `request_correction`, etc.).
    pub decision_kind: String,
    /// Projet éventuellement associé.
    pub project_id: Option<ProjectId>,
    /// Type de sujet.
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Verdict enregistré.
    pub verdict: String,
    /// Époque de propriétaire éventuelle.
    pub owner_epoch: Option<u64>,
    /// Révision examinée lors de la décision.
    pub reviewed_revision: Revision,
    /// Référence de bundle de preuves éventuelle.
    pub evidence_bundle_id: Option<String>,
    /// Motif de décision.
    pub reason: String,
    /// Payload JSON enregistré.
    pub payload: Value,
    /// Principal décideur.
    pub decided_by_principal_id: String,
    /// Reçu de commande causal.
    pub command_receipt_id: ReceiptId,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

/// Résultat d'une décision d'étape (`AcceptStep` ou `RequestCorrection`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepDecisionCommit {
    /// Décision immuable enregistrée dans `domain_decisions`.
    pub decision: DomainDecisionRecord,
    /// Étape concernée.
    pub step_id: StepId,
    /// Nouvel état de l'étape.
    pub step_state: StepState,
    /// Nouvelle révision de l'étape.
    pub step_revision: Revision,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
    /// Curseurs supplémentaires émis atomiquement dans la même transaction (chaînes de décision, déparking).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_event_cursors: Vec<EventCursor>,
}

/// Résultat de `PauseRun`, `ResumeRun` ou `CancelRun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunControlCommit {
    /// Identifiant du run.
    pub run_id: RunId,
    /// Nouvel état du run.
    pub state: RunState,
    /// Nouvelle révision du run.
    pub revision: Revision,
    /// Horodatage de fin si le run est désormais terminal.
    pub ended_at_ms: Option<TimestampMs>,
    /// Actions encore en vol, en annulation demandée ou en issue inconnue nécessitant réconciliation.
    pub pending_reconciliation_action_ids: Vec<ActionId>,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'un brouillon de workflow (`workflow_drafts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDraftRecord {
    /// Identifiant du brouillon.
    pub draft_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Empreinte SHA-256 du texte UTF-8.
    pub text_hash: Sha256Digest,
    /// Contenu UTF-8 du brouillon.
    pub text_utf8: String,
    /// Révision courante.
    pub revision: Revision,
    /// Acteur créateur.
    pub created_by_actor: String,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
    /// Horodatage de dernière modification.
    pub updated_at_ms: TimestampMs,
}

/// Résultat de `DraftWorkflowFromIntent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDraftCommit {
    /// Brouillon tel qu’il était à la création, y compris au rejeu.
    pub draft: WorkflowDraftRecord,
    /// Hypothèses explicites retenues.
    pub assumptions: Vec<String>,
    /// Questions ouvertes associées.
    pub open_questions: Vec<String>,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Résultat de `NormalizeWorkflowDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizeWorkflowDraftCommit {
    /// Brouillon mis à jour.
    pub draft: WorkflowDraftRecord,
    /// Empreinte avant normalisation.
    pub previous_hash: Sha256Digest,
    /// Empreinte après normalisation canonique RFC 8785.
    pub normalized_hash: Sha256Digest,
    /// Texte normalisé exact.
    pub normalized_text: String,
    /// Vrai si les octets ont changé lors de la normalisation.
    pub changed: bool,
    /// Taille en octets avant normalisation.
    pub previous_byte_length: usize,
    /// Taille en octets après normalisation.
    pub normalized_byte_length: usize,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'une simulation de workflow (`workflow_simulations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSimulationRecord {
    /// Identifiant de la simulation.
    pub simulation_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Brouillon simulé (exclusif avec `workflow_version_id`).
    pub draft_id: Option<String>,
    /// Version publiée simulée (exclusif avec `draft_id`).
    pub workflow_version_id: Option<String>,
    /// Rapport de validation éventuel.
    pub validation_report_id: Option<String>,
    /// Empreinte source simulée.
    pub source_digest: Sha256Digest,
    /// Nom du scénario.
    pub scenario_name: String,
    /// Graine déterministe.
    pub fixture_seed: i64,
    /// Plafond de chemins configuré.
    pub max_paths: u64,
    /// Nombre de chemins explorés.
    pub explored_paths_count: u64,
    /// Branches non explorées.
    pub unexplored_branches: Vec<String>,
    /// Hypothèses JSON.
    pub assumptions: Value,
    /// Trace JSON.
    pub trace: Value,
    /// Limitations explicites.
    pub limitations: Vec<String>,
    /// Statut de résultat.
    pub result_status: WorkflowSimulationStatus,
    /// Objet CAS éventuel.
    pub content_hash: Option<Sha256Digest>,
    /// Reçu de commande causal.
    pub command_receipt_id: ReceiptId,
    /// Acteur créateur.
    pub created_by_actor: String,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

/// Résultat de `SimulateWorkflow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSimulationCommit {
    /// Simulation immuable persistée.
    pub simulation: WorkflowSimulationRecord,
    /// Reçu canonique de commande.
    pub receipt: CommandReceipt,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Projection d'une liaison de slot (`registry_bindings`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryBindingRecord {
    /// Run auquel appartient le slot.
    pub run_id: RunId,
    /// Identifiant du slot.
    pub slot_id: String,
    /// Empreinte des versions liées.
    pub bound_versions_hash: Sha256Digest,
    /// Événement d'engagement de la liaison.
    pub bound_event_id: String,
    /// État de la liaison.
    pub state: String,
}

/// Projection d'une version de workflow (`workflow_versions` + `workflow_publication_versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowVersionRecord {
    /// Identifiant de la version.
    pub workflow_version_id: String,
    /// Identifiant de version de registre éventuel.
    pub registry_version_id: Option<String>,
    /// Identifiant logique de workflow (si publié via `workflow_publication_versions`).
    pub workflow_id: Option<String>,
    /// Numéro de version logique éventuel.
    pub version: Option<u32>,
    /// Rapport de validation lié à la publication éventuelle.
    pub validation_report_id: Option<String>,
    /// Version de schéma.
    pub schema_version: u32,
    /// Visibilité (`published`, `qualification_only`, `deprecated`, `revoked`).
    pub visibility: String,
    /// Empreinte du contenu immuable.
    pub content_hash: Sha256Digest,
    /// Projet de publication éventuel.
    pub publication_project_id: Option<ProjectId>,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

impl UnleashStore {
    /// Enregistre une décision d'acceptation d'étape (`AcceptStep`) dans `domain_decisions`
    /// et fait avancer `step_instances` conformément à la machine d'état `StepState`.
    ///
    /// # Errors
    /// Refuse une lignée obsolète (`StaleAuthorityGeneration`), un principal inactif, une
    /// révision obsolète (`RevisionConflict`), un run terminal ou en cours d'annulation, une
    /// étape terminale, une cible `advance_to` contradictoire (`Failed`/`Cancelled`/`Blocked`)
    /// ou un effet externe `outcome_unknown` sur l'étape (quel que soit `advance_to`).
    pub fn accept_step(&self, req: AcceptStepRequest) -> Result<StepDecisionCommit, StoreError> {
        self.accept_step_with(req, crate::decisions::active_progress_policy())
    }

    /// Variante de [`Self::accept_step`] appliquant atomiquement dans la même transaction la
    /// progression admissible aux chaînes de décision liées (mission et goal parent).
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::accept_step`].
    pub fn accept_step_with(
        &self,
        req: AcceptStepRequest,
        progress_policy: &'static dyn crate::decisions::DecisionProgressPolicyPort,
    ) -> Result<StepDecisionCommit, StoreError> {
        require_non_empty(&req.decision_id, "decision_id")?;
        require_non_empty(&req.decided_by_principal_id, "decided_by_principal_id")?;
        require_non_empty(&req.reason, "reason")?;
        let digest =
            compute_idempotent_command_digest("AcceptStep", req.authority_generation, &req)?;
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
                let decision = read_domain_decision_conn(tx, &req.decision_id)?;
                let (state, rev) = read_step_state_and_rev(tx, req.step_id)?;
                return Ok(StepDecisionCommit {
                    decision,
                    step_id: req.step_id,
                    step_state: state,
                    step_revision: rev,
                    receipt,
                    replayed: true,
                    extra_event_cursors: Vec::new(),
                });
            }
            ensure_command_write_mode(&daemon)?;
            require_active_principal_tx(tx, &req.decided_by_principal_id)?;
            let step_ctx = load_step_context_tx(tx, req.step_id)?;
            ensure_scope_not_frozen_tx(tx, Some(step_ctx.project_id), None, Some(step_ctx.run_id))?;
            ensure_run_allows_step_decision(step_ctx.run_id, step_ctx.run_state)?;
            if step_ctx.revision != req.expected_step_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: step_ctx.revision,
                    expected_revision: req.expected_step_revision,
                    command_id: Some(req.command_id),
                });
            }
            ensure_no_unknown_actions_for_step_tx(tx, req.step_id)?;
            let target_state = resolve_accept_step_target(step_ctx.state, req.advance_to)?;
            persist_step_decision_tx(
                tx,
                &cfg,
                &daemon,
                now,
                &StepDecisionWrite {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "AcceptStep",
                    event_type: "StepAccepted",
                    decision_kind: "accept_step",
                    verdict: "accepted",
                    decision_id: &req.decision_id,
                    step_id: req.step_id,
                    step_ctx: &step_ctx,
                    target_state,
                    expected_step_revision: req.expected_step_revision,
                    decided_by_principal_id: &req.decided_by_principal_id,
                    owner_epoch: req.owner_epoch,
                    evidence_bundle_id: req.evidence_bundle_id.as_deref(),
                    reason: &req.reason,
                    payload: &req.payload,
                    command_digest: digest,
                },
                progress_policy,
            )
        })
    }

    /// Variante atomique de [`Self::accept_step_with`] pour résoudre une suspension intermédiaire
    /// `NeedEvidence` sur un run mécanique (`ASTRA-034`) dans la même transaction que la décision
    /// `AcceptStep`, en contrôlant l'empreinte de définition et l'époque courante, en publiant
    /// `RunEvidenceResolved` sans muter les entrées épinglées et en remettant le worker en file.
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::accept_step_with`] ou
    /// [`Self::resolve_mechanical_replay_need_evidence`].
    pub fn accept_step_and_resolve_mechanical_need_evidence(
        &self,
        req: AcceptStepRequest,
        expected_definition_hash: Sha256Digest,
        expected_daemon_epoch: unleash_domain::DaemonEpoch,
        admitted_facts: serde_json::Map<String, Value>,
        progress_policy: &'static dyn crate::decisions::DecisionProgressPolicyPort,
    ) -> Result<StepDecisionCommit, StoreError> {
        require_non_empty(&req.decision_id, "decision_id")?;
        require_non_empty(&req.decided_by_principal_id, "decided_by_principal_id")?;
        require_non_empty(&req.reason, "reason")?;
        let digest =
            compute_idempotent_command_digest("AcceptStep", req.authority_generation, &req)?;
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
                let decision = read_domain_decision_conn(tx, &req.decision_id)?;
                let (state, rev) = read_step_state_and_rev(tx, req.step_id)?;
                return Ok(StepDecisionCommit {
                    decision,
                    step_id: req.step_id,
                    step_state: state,
                    step_revision: rev,
                    receipt,
                    replayed: true,
                    extra_event_cursors: Vec::new(),
                });
            }
            ensure_command_write_mode(&daemon)?;
            require_active_principal_tx(tx, &req.decided_by_principal_id)?;
            let step_ctx = load_step_context_tx(tx, req.step_id)?;
            ensure_scope_not_frozen_tx(tx, Some(step_ctx.project_id), None, Some(step_ctx.run_id))?;
            ensure_run_allows_step_decision(step_ctx.run_id, step_ctx.run_state)?;
            if step_ctx.revision != req.expected_step_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: step_ctx.revision,
                    expected_revision: req.expected_step_revision,
                    command_id: Some(req.command_id),
                });
            }
            ensure_no_unknown_actions_for_step_tx(tx, req.step_id)?;
            let resolved_cursor =
                crate::mechanical_replay::tx_resolve_mechanical_replay_need_evidence(
                    tx,
                    &cfg,
                    &daemon,
                    now,
                    step_ctx.run_id,
                    expected_definition_hash,
                    expected_daemon_epoch,
                    admitted_facts,
                )?;
            let mut commit = persist_step_decision_tx(
                tx,
                &cfg,
                &daemon,
                now,
                &StepDecisionWrite {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "AcceptStep",
                    event_type: "StepAccepted",
                    decision_kind: "accept_step",
                    verdict: "accepted",
                    decision_id: &req.decision_id,
                    step_id: req.step_id,
                    step_ctx: &step_ctx,
                    target_state: StepState::Ready,
                    expected_step_revision: req.expected_step_revision,
                    decided_by_principal_id: &req.decided_by_principal_id,
                    owner_epoch: req.owner_epoch,
                    evidence_bundle_id: req.evidence_bundle_id.as_deref(),
                    reason: &req.reason,
                    payload: &req.payload,
                    command_digest: digest,
                },
                progress_policy,
            )?;
            commit.extra_event_cursors.push(resolved_cursor);
            Ok(commit)
        })
    }

    /// Enregistre une demande de correction (`RequestCorrection`) dans `domain_decisions`
    /// et bascule l'étape vers `blocked` (si non déjà bloquée).
    ///
    /// # Errors
    /// Refuse une lignée obsolète (`StaleAuthorityGeneration`), un principal inactif, une
    /// révision obsolète (`RevisionConflict`), un run terminal ou en cours d'annulation, une
    /// étape terminale ou un effet externe `outcome_unknown` sur l'étape.
    pub fn request_correction(
        &self,
        req: RequestCorrectionRequest,
    ) -> Result<StepDecisionCommit, StoreError> {
        self.request_correction_with(req, crate::decisions::active_progress_policy())
    }

    /// Variante de [`Self::request_correction`] appliquant atomiquement dans la même transaction la
    /// progression admissible aux chaînes de décision liées (mission et goal parent).
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::request_correction`].
    pub fn request_correction_with(
        &self,
        req: RequestCorrectionRequest,
        progress_policy: &'static dyn crate::decisions::DecisionProgressPolicyPort,
    ) -> Result<StepDecisionCommit, StoreError> {
        require_non_empty(&req.decision_id, "decision_id")?;
        require_non_empty(&req.decided_by_principal_id, "decided_by_principal_id")?;
        require_non_empty(&req.reason, "reason")?;
        let digest =
            compute_idempotent_command_digest("RequestCorrection", req.authority_generation, &req)?;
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
                let decision = read_domain_decision_conn(tx, &req.decision_id)?;
                let (state, rev) = read_step_state_and_rev(tx, req.step_id)?;
                return Ok(StepDecisionCommit {
                    decision,
                    step_id: req.step_id,
                    step_state: state,
                    step_revision: rev,
                    receipt,
                    replayed: true,
                    extra_event_cursors: Vec::new(),
                });
            }
            ensure_command_write_mode(&daemon)?;
            require_active_principal_tx(tx, &req.decided_by_principal_id)?;
            let step_ctx = load_step_context_tx(tx, req.step_id)?;
            ensure_scope_not_frozen_tx(tx, Some(step_ctx.project_id), None, Some(step_ctx.run_id))?;
            ensure_run_allows_step_decision(step_ctx.run_id, step_ctx.run_state)?;
            if step_ctx.revision != req.expected_step_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: step_ctx.revision,
                    expected_revision: req.expected_step_revision,
                    command_id: Some(req.command_id),
                });
            }
            ensure_no_unknown_actions_for_step_tx(tx, req.step_id)?;
            let target_state = if step_ctx.state == StepState::Blocked {
                StepState::Blocked
            } else {
                transition_step(step_ctx.state, StepState::Blocked)?
            };
            persist_step_decision_tx(
                tx,
                &cfg,
                &daemon,
                now,
                &StepDecisionWrite {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "RequestCorrection",
                    event_type: "CorrectionRequested",
                    decision_kind: "request_correction",
                    verdict: "correction_requested",
                    decision_id: &req.decision_id,
                    step_id: req.step_id,
                    step_ctx: &step_ctx,
                    target_state,
                    expected_step_revision: req.expected_step_revision,
                    decided_by_principal_id: &req.decided_by_principal_id,
                    owner_epoch: req.owner_epoch,
                    evidence_bundle_id: req.evidence_bundle_id.as_deref(),
                    reason: &req.reason,
                    payload: &req.payload,
                    command_digest: digest,
                },
                progress_policy,
            )
        })
    }

    /// Met en pause un run actif (`PauseRun`) avec révision optimiste et reçu idempotent.
    ///
    /// Ne bascule en `paused` que si aucune action en vol / `outcome_unknown` / `cancel_requested`
    /// ni invocation ou worker de replay actif ne subsiste ; bascule sinon en `blocked`.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleAuthorityGeneration`], [`StoreError::RevisionConflict`],
    /// [`StoreError::Domain`] pour transition illégale ou état terminal, ou [`StoreError::NotFound`].
    pub fn pause_run(&self, req: PauseRunRequest) -> Result<RunControlCommit, StoreError> {
        require_non_empty(&req.reason, "reason")?;
        let digest = compute_idempotent_command_digest("PauseRun", req.authority_generation, &req)?;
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
                return read_run_control_replay(tx, req.run_id, receipt);
            }
            ensure_command_write_mode(&daemon)?;
            let ctx = load_run_context_tx(tx, req.run_id)?;
            if ctx.revision != req.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: ctx.revision,
                    expected_revision: req.expected_revision,
                    command_id: Some(req.command_id),
                });
            }
            let applied =
                apply_pause_run_tx(tx, &cfg, req.run_id, &ctx, req.activities_reconciled)?;
            let run_id_str = req.run_id.to_string();
            let event_type = if applied.next_state == RunState::Paused {
                "RunPaused"
            } else {
                "RunBlocked"
            };
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "PauseRun",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::WorkflowRun,
                    aggregate_id: &run_id_str,
                    new_revision: applied.new_rev,
                    project_id: Some(ctx.project_id),
                    event_type,
                    payload: json!({
                        "run_id": run_id_str,
                        "state": applied.next_state.to_string(),
                        "pending_reconciliation_count": applied.pending_actions.len(),
                        "has_active_activities": applied.has_active_activities,
                        "reason": req.reason,
                    }),
                    result_ref: Some(format!("workflow-run:{run_id_str}")),
                },
            )?;
            Ok(RunControlCommit {
                run_id: req.run_id,
                state: applied.next_state,
                revision: applied.new_rev,
                ended_at_ms: ctx.ended_at_ms,
                pending_reconciliation_action_ids: applied.pending_actions,
                receipt,
                replayed: false,
            })
        })
    }

    /// Reprend un run en pause (`ResumeRun`) si aucun gel ni effet `outcome_unknown` ne le bloque.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleAuthorityGeneration`], [`StoreError::RevisionConflict`],
    /// [`StoreError::ActionOutcomeUnknown`], [`StoreError::RecoveryInProgress`] si gelé, ou [`StoreError::Domain`].
    pub fn resume_run(&self, req: ResumeRunRequest) -> Result<RunControlCommit, StoreError> {
        require_non_empty(&req.reason, "reason")?;
        let digest =
            compute_idempotent_command_digest("ResumeRun", req.authority_generation, &req)?;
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
                return read_run_control_replay(tx, req.run_id, receipt);
            }
            ensure_command_write_mode(&daemon)?;
            let ctx = load_run_context_tx(tx, req.run_id)?;
            if ctx.revision != req.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: ctx.revision,
                    expected_revision: req.expected_revision,
                    command_id: Some(req.command_id),
                });
            }
            let applied = apply_resume_run_tx(tx, &cfg, &daemon, now, req.run_id, &ctx)?;
            let run_id_str = req.run_id.to_string();
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "ResumeRun",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::WorkflowRun,
                    aggregate_id: &run_id_str,
                    new_revision: applied.new_rev,
                    project_id: Some(ctx.project_id),
                    event_type: "RunResumed",
                    payload: json!({
                        "run_id": run_id_str,
                        "state": applied.next_state.to_string(),
                        "reason": req.reason,
                    }),
                    result_ref: Some(format!("workflow-run:{run_id_str}")),
                },
            )?;
            Ok(RunControlCommit {
                run_id: req.run_id,
                state: applied.next_state,
                revision: applied.new_rev,
                ended_at_ms: ctx.ended_at_ms,
                pending_reconciliation_action_ids: applied.pending_actions,
                receipt,
                replayed: false,
            })
        })
    }

    /// Vérifie en lecture seule si un run peut engager `CancelRun` à `expected_revision`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture `SQLite` ou le décodage échoue.
    pub fn is_run_cancellable_at_revision(
        &self,
        run_id: RunId,
        expected_revision: Revision,
    ) -> Result<bool, StoreError> {
        self.read_snapshot(move |conn, _| {
            let row: Option<(String, i64)> = conn
                .query_row(
                    "SELECT state, revision FROM workflow_runs WHERE run_id = ?1",
                    [run_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((state_str, rev_i64)) = row else {
                return Ok(false);
            };
            let state = parse_run_state(&state_str)?;
            let rev = Revision::new(u64::try_from(rev_i64).unwrap_or(0));
            Ok(rev == expected_revision && transition_run(state, RunEvent::CancelRun).is_ok())
        })
    }

    /// Demande l'annulation d'un run (`CancelRun`), retourne les actions restant en réconciliation
    /// et clôt `ended_at_ms` uniquement lorsque l'état terminal `cancelled` est atteint sans
    /// aucune action en attente ni activité active.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleAuthorityGeneration`], [`StoreError::RevisionConflict`],
    /// [`StoreError::RecoveryInProgress`] si la portée est gelée, [`StoreError::Domain`] si le
    /// run est déjà terminal ou en `cancelling`, ou [`StoreError::NotFound`].
    pub fn cancel_run(&self, req: CancelRunRequest) -> Result<RunControlCommit, StoreError> {
        require_non_empty(&req.reason, "reason")?;
        let digest =
            compute_idempotent_command_digest("CancelRun", req.authority_generation, &req)?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            execute_cancel_run_tx(tx, &cfg, now, &req, digest)
        })
    }

    /// Crée un brouillon de workflow depuis une intention (`DraftWorkflowFromIntent`).
    ///
    /// # Errors
    /// Refuse une lignée obsolète, une intention vide, un texte > 1 Mio UTF-8, un projet absent,
    /// une portée gelée ou un conflit d'idempotence.
    pub fn draft_workflow_from_intent(
        &self,
        req: DraftWorkflowFromIntentRequest,
    ) -> Result<WorkflowDraftCommit, StoreError> {
        require_non_empty(&req.draft_id, "draft_id")?;
        require_non_empty(&req.intent_text, "intent_text")?;
        if req.initial_text_utf8.len() > MAX_DRAFT_UTF8_BYTES {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "brouillon de workflow trop volumineux ({} > {MAX_DRAFT_UTF8_BYTES} octets)",
                    req.initial_text_utf8.len()
                ),
            });
        }
        let digest = compute_idempotent_command_digest(
            "DraftWorkflowFromIntent",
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
                // REQ-PERSIST-004 : le digest vérifié inclut le texte de la création.
                let draft = WorkflowDraftRecord {
                    text_hash: Sha256Digest::from_bytes(req.initial_text_utf8.as_bytes()),
                    text_utf8: req.initial_text_utf8,
                    revision: receipt.new_revision,
                    updated_at_ms: TimestampMs::new(receipt.accepted_at.timestamp_millis()),
                    ..read_workflow_draft_conn(tx, &req.draft_id)?
                };
                return Ok(WorkflowDraftCommit {
                    draft,
                    assumptions: req.assumptions,
                    open_questions: req.open_questions,
                    receipt,
                    replayed: true,
                });
            }
            ensure_command_write_mode(&daemon)?;
            ensure_scope_not_frozen_tx(tx, Some(req.project_id), None, None)?;
            let text_bytes = req.initial_text_utf8.as_bytes();
            let text_hash = Sha256Digest::from_bytes(text_bytes);
            let receipt = record_event_and_receipt(
                tx,
                &cfg,
                &daemon,
                now,
                ReceiptCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    command_type: "DraftWorkflowFromIntent",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::WorkflowDraft,
                    aggregate_id: &req.draft_id,
                    new_revision: Revision::new(1),
                    project_id: Some(req.project_id),
                    event_type: "WorkflowDraftCreatedFromIntent",
                    payload: json!({
                        "draft_id": req.draft_id,
                        "project_id": req.project_id.to_string(),
                        "text_hash": text_hash.as_prefixed_str(),
                        "assumptions": req.assumptions,
                        "open_questions": req.open_questions,
                    }),
                    result_ref: Some(format!("workflow-draft:{}", req.draft_id)),
                },
            )?;
            tx.execute(
                "INSERT INTO workflow_drafts
                 (draft_id, project_id, source_kind, text_hash, text_utf8, revision,
                  created_by_actor, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, 'text', ?3, ?4, 1, ?5, ?6, ?6)",
                params![
                    req.draft_id,
                    req.project_id.to_string(),
                    text_hash.as_prefixed_str(),
                    text_bytes,
                    req.actor_id.as_str(),
                    now.as_i64(),
                ],
            )?;
            let draft = read_workflow_draft_conn(tx, &req.draft_id)?;
            Ok(WorkflowDraftCommit {
                draft,
                assumptions: req.assumptions,
                open_questions: req.open_questions,
                receipt,
                replayed: false,
            })
        })
    }

    /// Normalise canoniquement (RFC 8785) un brouillon JSON de workflow (`NormalizeWorkflowDraft`).
    ///
    /// Sur rejeu idempotent, restitue les métadonnées exactement engagées lors du commit initial
    /// (`changed`, `previous_hash`, `normalized_hash`, longueurs) depuis le journal d'événements.
    ///
    /// # Errors
    /// Au rejeu, renvoie `EvidenceUnavailable` si le brouillon actuel ne permet plus de
    /// restituer les octets associés à l’empreinte initiale.
    /// Refuse une lignée obsolète, une révision obsolète (`RevisionConflict`), un contenu non JSON
    /// (`InvalidArgument`), une portée gelée ou un brouillon absent (`NotFound`).
    pub fn normalize_workflow_draft(
        &self,
        req: NormalizeWorkflowDraftRequest,
    ) -> Result<NormalizeWorkflowDraftCommit, StoreError> {
        require_non_empty(&req.draft_id, "draft_id")?;
        let digest = compute_idempotent_command_digest(
            "NormalizeWorkflowDraft",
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
                return read_normalize_draft_replay_tx(tx, &req.draft_id, receipt);
            }
            ensure_command_write_mode(&daemon)?;
            let current = read_workflow_draft_conn(tx, &req.draft_id)?;
            ensure_scope_not_frozen_tx(tx, Some(current.project_id), None, None)?;
            if current.revision != req.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: current.revision,
                    expected_revision: req.expected_revision,
                    command_id: Some(req.command_id),
                });
            }
            let (normalized_text, normalized_hash) =
                canonicalize_workflow_draft_text(&current.text_utf8)?;
            let normalized_bytes = normalized_text.as_bytes();
            let changed = normalized_text != current.text_utf8;
            let previous_byte_length = current.text_utf8.len();
            let normalized_byte_length = normalized_text.len();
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
                    command_type: "NormalizeWorkflowDraft",
                    command_digest: digest,
                    aggregate_kind: AggregateKind::WorkflowDraft,
                    aggregate_id: &req.draft_id,
                    new_revision: new_rev,
                    project_id: Some(current.project_id),
                    event_type: "WorkflowDraftNormalized",
                    payload: json!({
                        "draft_id": req.draft_id,
                        "previous_hash": current.text_hash.as_prefixed_str(),
                        "normalized_hash": normalized_hash.as_prefixed_str(),
                        "changed": changed,
                        "previous_byte_length": previous_byte_length,
                        "normalized_byte_length": normalized_byte_length,
                    }),
                    result_ref: Some(format!("workflow-draft:{}", req.draft_id)),
                },
            )?;
            tx.execute(
                "UPDATE workflow_drafts
                 SET text_hash = ?1, text_utf8 = ?2, revision = ?3, updated_at_ms = ?4
                 WHERE draft_id = ?5",
                params![
                    normalized_hash.as_prefixed_str(),
                    normalized_bytes,
                    rev_to_i64(new_rev)?,
                    now.as_i64(),
                    req.draft_id,
                ],
            )?;
            let draft = read_workflow_draft_conn(tx, &req.draft_id)?;
            Ok(NormalizeWorkflowDraftCommit {
                draft,
                previous_hash: current.text_hash,
                normalized_hash,
                previous_byte_length,
                normalized_byte_length,
                normalized_text,
                changed,
                receipt,
                replayed: false,
            })
        })
    }

    /// Enregistre en mode append-only une simulation de workflow (`SimulateWorkflow`),
    /// en imposant le XOR strict `draft_id` vs `workflow_version_id`, `explored_paths_count <= max_paths`,
    /// la concordance d'empreinte `source_digest` et la validité du rapport de validation.
    ///
    /// # Errors
    /// Refuse une lignée obsolète, `max_paths == 0`, `explored_paths_count > max_paths`, un
    /// brouillon sans rapport de validation `"valid"`, une version révoquée ou d'un autre projet,
    /// une empreinte `source_digest` divergente ou un objet CAS non `live`.
    pub fn simulate_workflow(
        &self,
        req: SimulateWorkflowRequest,
    ) -> Result<WorkflowSimulationCommit, StoreError> {
        require_non_empty(&req.simulation_id, "simulation_id")?;
        require_non_empty(&req.scenario_name, "scenario_name")?;
        if req.max_paths == 0 {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "max_paths doit être >= 1".to_owned(),
            });
        }
        if req.explored_paths_count > req.max_paths {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "explored_paths_count ({}) dépasse max_paths ({})",
                    req.explored_paths_count, req.max_paths
                ),
            });
        }
        let (draft_id, workflow_version_id) = match &req.target {
            WorkflowSimulationTarget::Draft { draft_id } => {
                require_non_empty(draft_id, "draft_id")?;
                (Some(draft_id.clone()), None)
            }
            WorkflowSimulationTarget::PublishedVersion {
                workflow_version_id,
            } => {
                require_non_empty(workflow_version_id, "workflow_version_id")?;
                (None, Some(workflow_version_id.clone()))
            }
        };
        let digest =
            compute_idempotent_command_digest("SimulateWorkflow", req.authority_generation, &req)?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            simulate_workflow_tx(
                tx,
                &cfg,
                now,
                &req,
                draft_id.as_deref(),
                workflow_version_id.as_deref(),
                digest,
            )
        })
    }

    /// Lit une liaison de slot (`GetBinding`) dans un snapshot transactionnel.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le couple `(run_id, slot_id)` est absent.
    pub fn get_binding(
        &self,
        run_id: RunId,
        slot_id: &str,
    ) -> Result<SnapshotProjection<RegistryBindingRecord>, StoreError> {
        let slot = slot_id.to_owned();
        self.project_snapshot(move |conn| read_binding_conn(conn, run_id, &slot))
    }

    /// Lit une version de workflow (`GetWorkflowVersion`) dans un snapshot transactionnel.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la version est absente.
    pub fn get_workflow_version(
        &self,
        workflow_version_id: &str,
    ) -> Result<SnapshotProjection<WorkflowVersionRecord>, StoreError> {
        let id = workflow_version_id.to_owned();
        self.project_snapshot(move |conn| read_workflow_version_conn(conn, &id))
    }

    /// Liste les versions de workflows visibles (`ListWorkflows`) dans un snapshot transactionnel.
    ///
    /// # Errors
    /// Retourne [`StoreError::InvalidArgument`] si `limit` est hors borne `1..=200`.
    pub fn list_workflows(
        &self,
        query: ListWorkflowsQuery,
    ) -> Result<SnapshotProjection<Vec<WorkflowVersionRecord>>, StoreError> {
        let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT);
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("limit doit être dans 1..={MAX_LIST_LIMIT}"),
            });
        }
        self.project_snapshot(move |conn| list_workflows_conn(conn, &query, i64::from(limit)))
    }

    /// Lit une simulation de workflow (`GetWorkflowSimulation`) dans un snapshot transactionnel.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la simulation est absente.
    pub fn get_workflow_simulation(
        &self,
        simulation_id: &str,
    ) -> Result<SnapshotProjection<WorkflowSimulationRecord>, StoreError> {
        let id = simulation_id.to_owned();
        self.project_snapshot(move |conn| read_workflow_simulation_conn(conn, &id))
    }
}

struct StepContext {
    run_id: RunId,
    run_state: RunState,
    project_id: ProjectId,
    state: StepState,
    revision: Revision,
}

struct RunContext {
    project_id: ProjectId,
    state: RunState,
    revision: Revision,
    ended_at_ms: Option<TimestampMs>,
}

struct StepDecisionWrite<'a> {
    actor_id: &'a ActorId,
    command_id: CommandId,
    request_id: RequestId,
    command_type: &'a str,
    event_type: &'a str,
    decision_kind: &'a str,
    verdict: &'a str,
    decision_id: &'a str,
    step_id: StepId,
    step_ctx: &'a StepContext,
    target_state: StepState,
    expected_step_revision: Revision,
    decided_by_principal_id: &'a str,
    owner_epoch: Option<u64>,
    evidence_bundle_id: Option<&'a str>,
    reason: &'a str,
    payload: &'a Value,
    command_digest: Sha256Digest,
}

fn ensure_run_allows_step_decision(run_id: RunId, run_state: RunState) -> Result<(), StoreError> {
    if run_state.is_terminal() {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!("le run {run_id} est terminal ('{run_state}') : décision d'étape refusée"),
        ));
    }
    if run_state == RunState::Cancelling {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            format!("le run {run_id} est en cours d'annulation : décision d'étape refusée"),
        ));
    }
    Ok(())
}

fn resolve_accept_step_target(
    current: StepState,
    advance_to: Option<StepState>,
) -> Result<StepState, StoreError> {
    match advance_to {
        Some(StepState::Failed | StepState::Cancelled | StepState::Blocked) => Err(contract_err(
            ReasonCode::ContractRejected,
            "AcceptStep interdit advance_to vers failed, cancelled ou blocked",
        )),
        Some(explicit) => Ok(transition_step(current, explicit)?),
        None => match current {
            StepState::AwaitingDecision | StepState::WaitingEvidence | StepState::Blocked => {
                Ok(transition_step(current, StepState::Running)?)
            }
            StepState::Ready | StepState::Queued | StepState::Running => Ok(current),
            terminal => Err(StoreError::Domain(
                unleash_domain::DomainTransitionError::TerminalImmutable {
                    entity: "Step",
                    state: terminal.to_string(),
                },
            )),
        },
    }
}

fn persist_step_decision_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &crate::commands::DaemonStateRow,
    now: TimestampMs,
    write: &StepDecisionWrite<'_>,
    progress_policy: &dyn crate::decisions::DecisionProgressPolicyPort,
) -> Result<StepDecisionCommit, StoreError> {
    let new_step_rev = write.step_ctx.revision.next();
    let step_id_str = write.step_id.to_string();
    let payload_json = serde_json::to_string(write.payload)?;
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        daemon,
        now,
        ReceiptCommandMeta {
            actor_id: write.actor_id,
            command_id: write.command_id,
            request_id: write.request_id,
            command_type: write.command_type,
            command_digest: write.command_digest,
            aggregate_kind: AggregateKind::DomainDecision,
            aggregate_id: write.decision_id,
            new_revision: new_step_rev,
            project_id: Some(write.step_ctx.project_id),
            event_type: write.event_type,
            payload: json!({
                "decision_id": write.decision_id,
                "step_id": step_id_str,
                "run_id": write.step_ctx.run_id.to_string(),
                "step_state": write.target_state.to_string(),
                "reason": write.reason,
            }),
            result_ref: Some(format!("domain-decision:{}", write.decision_id)),
        },
    )?;
    tx.execute(
        "INSERT INTO domain_decisions
         (decision_id, decision_kind, project_id, subject_kind, subject_id, verdict,
          owner_epoch, reviewed_revision, evidence_bundle_id, reason, payload_json,
          decided_by_principal_id, command_receipt_id, created_at_ms)
         VALUES (?1, ?2, ?3, 'step_instance', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            write.decision_id,
            write.decision_kind,
            write.step_ctx.project_id.to_string(),
            step_id_str,
            write.verdict,
            write
                .owner_epoch
                .map(|e| u64_to_i64(e, "owner_epoch"))
                .transpose()?,
            rev_to_i64(write.expected_step_revision)?,
            write.evidence_bundle_id,
            write.reason,
            payload_json,
            write.decided_by_principal_id,
            receipt.receipt_id.to_string(),
            now.as_i64(),
        ],
    )?;
    tx.execute(
        "UPDATE step_instances SET state = ?1, revision = ?2 WHERE step_id = ?3",
        params![
            write.target_state.to_string(),
            rev_to_i64(new_step_rev)?,
            step_id_str,
        ],
    )?;
    let extra_event_cursors = crate::decisions::record_step_decision_progress_in_tx(
        tx,
        cfg,
        now,
        write.step_ctx.run_id,
        write.step_ctx.project_id,
        receipt.event_cursor,
        write.reason,
        progress_policy,
    )?;
    let decision = read_domain_decision_conn(tx, write.decision_id)?;
    Ok(StepDecisionCommit {
        decision,
        step_id: write.step_id,
        step_state: write.target_state,
        step_revision: new_step_rev,
        receipt,
        replayed: false,
        extra_event_cursors,
    })
}

fn read_normalize_draft_replay_tx(
    tx: &Transaction<'_>,
    draft_id: &str,
    receipt: CommandReceipt,
) -> Result<NormalizeWorkflowDraftCommit, StoreError> {
    let draft = read_workflow_draft_conn(tx, draft_id)?;
    let event_payload_json: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM events WHERE causation_receipt_id = ?1 LIMIT 1",
            [receipt.receipt_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let payload: Value = event_payload_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .ok_or_else(|| {
            StoreError::InvariantViolation(format!(
                "événement WorkflowDraftNormalized introuvable pour le reçu {}",
                receipt.receipt_id
            ))
        })?;
    let previous_hash: Sha256Digest = payload
        .get("previous_hash")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            StoreError::InvariantViolation("previous_hash manquant dans l'événement".to_owned())
        })?
        .parse()?;
    let normalized_hash: Sha256Digest = payload
        .get("normalized_hash")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            StoreError::InvariantViolation("normalized_hash manquant dans l'événement".to_owned())
        })?
        .parse()?;
    let changed = payload
        .get("changed")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            StoreError::InvariantViolation("changed manquant dans l'événement".to_owned())
        })?;
    let previous_byte_length = payload
        .get("previous_byte_length")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(draft.text_utf8.len());
    let normalized_byte_length = payload
        .get("normalized_byte_length")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(draft.text_utf8.len());
    let normalized_text = if Sha256Digest::from_bytes(draft.text_utf8.as_bytes()) == normalized_hash
    {
        draft.text_utf8
    } else {
        canonicalize_workflow_draft_text(&draft.text_utf8)
            .ok()
            .filter(|(_, digest)| *digest == normalized_hash)
            .map(|(text, _)| text)
            .ok_or_else(|| {
                StoreError::EvidenceUnavailable(
                    "Le texte normalisé de cette révision n’est plus disponible".to_owned(),
                )
            })?
    };
    if normalized_text.len() != normalized_byte_length {
        return Err(StoreError::InvariantViolation(
            "Longueur du texte normalisé incohérente avec l’événement".to_owned(),
        ));
    }
    let draft = WorkflowDraftRecord {
        revision: receipt.new_revision,
        updated_at_ms: TimestampMs::new(receipt.accepted_at.timestamp_millis()),
        text_utf8: normalized_text.clone(),
        text_hash: normalized_hash,
        ..draft
    };
    Ok(NormalizeWorkflowDraftCommit {
        draft,
        previous_hash,
        normalized_hash,
        normalized_text,
        changed,
        previous_byte_length,
        normalized_byte_length,
        receipt,
        replayed: true,
    })
}

fn canonicalize_workflow_draft_text(raw: &str) -> Result<(String, Sha256Digest), StoreError> {
    let parsed: Value = serde_json::from_str(raw).map_err(|err| StoreError::InvalidArgument {
        reason: None,
        message: format!("brouillon non JSON pour normalisation : {err}"),
    })?;
    let normalized_text = canonicalize_to_string(&parsed)?;
    if normalized_text.len() > MAX_DRAFT_UTF8_BYTES {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "texte normalisé dépasse la borne de 1 Mio".to_owned(),
        });
    }
    let normalized_hash = Sha256Digest::from_bytes(normalized_text.as_bytes());
    Ok((normalized_text, normalized_hash))
}

fn simulate_workflow_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &SimulateWorkflowRequest,
    draft_id: Option<&str>,
    workflow_version_id: Option<&str>,
    digest: Sha256Digest,
) -> Result<WorkflowSimulationCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        let simulation = read_workflow_simulation_conn(tx, &req.simulation_id)?;
        return Ok(WorkflowSimulationCommit {
            simulation,
            receipt,
            replayed: true,
        });
    }
    ensure_command_write_mode(&daemon)?;
    ensure_scope_not_frozen_tx(tx, Some(req.project_id), None, None)?;
    verify_simulation_refs_tx(tx, req, draft_id, workflow_version_id)?;
    let unexplored_json = serde_json::to_string(&req.unexplored_branches)?;
    let assumptions_json = serde_json::to_string(&req.assumptions)?;
    let trace_json = serde_json::to_string(&req.trace)?;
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
            command_type: "SimulateWorkflow",
            command_digest: digest,
            aggregate_kind: AggregateKind::WorkflowSimulation,
            aggregate_id: &req.simulation_id,
            new_revision: Revision::new(1),
            project_id: Some(req.project_id),
            event_type: "WorkflowSimulated",
            payload: json!({
                "simulation_id": req.simulation_id,
                "draft_id": draft_id,
                "workflow_version_id": workflow_version_id,
                "explored_paths_count": req.explored_paths_count,
                "max_paths": req.max_paths,
                "result_status": req.result_status.as_str(),
            }),
            result_ref: Some(format!("workflow-simulation:{}", req.simulation_id)),
        },
    )?;
    tx.execute(
        "INSERT INTO workflow_simulations
         (simulation_id, project_id, draft_id, workflow_version_id, validation_report_id,
          source_digest, scenario_name, fixture_seed, max_paths, explored_paths_count,
          unexplored_branches_json, assumptions_json, trace_json, limitations_json,
          result_status, content_hash, command_receipt_id, created_by_actor, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            req.simulation_id,
            req.project_id.to_string(),
            draft_id,
            workflow_version_id,
            req.validation_report_id,
            req.source_digest.as_prefixed_str(),
            req.scenario_name,
            req.fixture_seed,
            u64_to_i64(req.max_paths, "max_paths")?,
            u64_to_i64(req.explored_paths_count, "explored_paths_count")?,
            unexplored_json,
            assumptions_json,
            trace_json,
            limitations_json,
            req.result_status.as_str(),
            req.content_hash.map(|h| h.as_prefixed_str()),
            receipt.receipt_id.to_string(),
            req.actor_id.as_str(),
            now.as_i64(),
        ],
    )?;
    let simulation = read_workflow_simulation_conn(tx, &req.simulation_id)?;
    Ok(WorkflowSimulationCommit {
        simulation,
        receipt,
        replayed: false,
    })
}

fn verify_simulation_refs_tx(
    tx: &Transaction<'_>,
    req: &SimulateWorkflowRequest,
    draft_id: Option<&str>,
    workflow_version_id: Option<&str>,
) -> Result<(), StoreError> {
    if let Some(did) = draft_id {
        verify_draft_simulation_target_tx(
            tx,
            req.project_id,
            did,
            req.source_digest,
            req.validation_report_id.as_deref(),
        )?;
    }
    if let Some(wvid) = workflow_version_id {
        verify_version_simulation_target_tx(
            tx,
            req.project_id,
            wvid,
            req.source_digest,
            req.validation_report_id.as_deref(),
        )?;
    }
    if let Some(hash) = req.content_hash {
        require_live_object_tx(tx, hash)?;
    }
    Ok(())
}

fn verify_draft_simulation_target_tx(
    tx: &Transaction<'_>,
    project_id: ProjectId,
    draft_id: &str,
    source_digest: Sha256Digest,
    validation_report_id: Option<&str>,
) -> Result<(), StoreError> {
    let draft_hash_str: Option<String> = tx
        .query_row(
            "SELECT text_hash FROM workflow_drafts WHERE draft_id = ?1 AND project_id = ?2",
            params![draft_id, project_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(actual_hash_str) = draft_hash_str else {
        return Err(StoreError::NotFound(format!(
            "brouillon de workflow introuvable dans ce projet : '{draft_id}'"
        )));
    };
    let actual_hash: Sha256Digest = actual_hash_str.parse()?;
    if source_digest != actual_hash {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!(
                "source_digest ne correspond pas au text_hash du brouillon '{draft_id}' ({actual_hash})"
            ),
        ));
    }
    let Some(report_id) = validation_report_id else {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("validation_report_id obligatoire pour simuler le brouillon '{draft_id}'"),
        ));
    };
    verify_workflow_validation_report_tx(
        tx,
        project_id,
        report_id,
        Some(draft_id),
        Some(actual_hash),
        None,
    )
}

fn verify_version_simulation_target_tx(
    tx: &Transaction<'_>,
    project_id: ProjectId,
    workflow_version_id: &str,
    source_digest: Sha256Digest,
    validation_report_id: Option<&str>,
) -> Result<(), StoreError> {
    let row: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT visibility, content_hash, publication_project_id
             FROM workflow_versions
             WHERE workflow_version_id = ?1",
            [workflow_version_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((visibility, actual_hash_str, pub_proj_str)) = row else {
        return Err(StoreError::NotFound(format!(
            "version de workflow introuvable : '{workflow_version_id}'"
        )));
    };
    if visibility == "revoked" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: format!("version de workflow révoquée : '{workflow_version_id}'"),
        });
    }
    if let Some(pub_proj) = pub_proj_str
        && pub_proj != project_id.to_string()
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: format!(
                "version de workflow '{workflow_version_id}' rattachée à un autre projet"
            ),
        });
    }
    let actual_hash: Sha256Digest = actual_hash_str.parse()?;
    if source_digest != actual_hash {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!(
                "source_digest ne correspond pas au content_hash de '{workflow_version_id}' ({actual_hash})"
            ),
        ));
    }
    if let Some(report_id) = validation_report_id {
        verify_workflow_validation_report_tx(
            tx,
            project_id,
            report_id,
            None,
            None,
            Some(workflow_version_id),
        )?;
    }
    Ok(())
}

fn verify_workflow_validation_report_tx(
    tx: &Transaction<'_>,
    project_id: ProjectId,
    report_id: &str,
    expected_draft_id: Option<&str>,
    expected_draft_digest: Option<Sha256Digest>,
    expected_workflow_version_id: Option<&str>,
) -> Result<(), StoreError> {
    let report_json: Option<String> = tx
        .query_row(
            "SELECT report_json FROM workflow_validation_reports
             WHERE validation_report_id = ?1 AND project_id = ?2",
            params![report_id, project_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw_json) = report_json else {
        return Err(StoreError::NotFound(format!(
            "rapport de validation introuvable dans ce projet : '{report_id}'"
        )));
    };
    let report: Value = serde_json::from_str(&raw_json)?;
    let status = report.get("status").and_then(Value::as_str);
    if status != Some("valid") {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            format!("rapport de validation '{report_id}' non valide (status={status:?})"),
        ));
    }
    if let Some(draft_id) = expected_draft_id
        && let Some(rep_draft_id) = report.get("draft_id").and_then(Value::as_str)
        && rep_draft_id != draft_id
    {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!(
                "rapport de validation '{report_id}' référence le brouillon '{rep_draft_id}' au lieu de '{draft_id}'"
            ),
        ));
    }
    if let Some(expected_digest) = expected_draft_digest {
        let expected_str = expected_digest.as_prefixed_str();
        for key in ["draft_digest", "text_hash", "source_digest"] {
            if let Some(rep_digest) = report.get(key).and_then(Value::as_str)
                && rep_digest != expected_str
            {
                return Err(contract_err(
                    ReasonCode::EvidenceSnapshotMismatch,
                    format!(
                        "rapport de validation '{report_id}' ({key}) ne correspond pas au digest du brouillon"
                    ),
                ));
            }
        }
    }
    if let Some(wvid) = expected_workflow_version_id
        && let Some(rep_wvid) = report.get("workflow_version_id").and_then(Value::as_str)
        && rep_wvid != wvid
    {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!(
                "rapport de validation '{report_id}' référence la version '{rep_wvid}' au lieu de '{wvid}'"
            ),
        ));
    }
    Ok(())
}

fn load_step_context_tx(tx: &Transaction<'_>, step_id: StepId) -> Result<StepContext, StoreError> {
    let row: Option<(String, String, String, String, i64)> = tx
        .query_row(
            "SELECT s.run_id, r.state, m.project_id, s.state, s.revision
             FROM step_instances s
             JOIN workflow_runs r ON r.run_id = s.run_id
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE s.step_id = ?1",
            [step_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((run_str, run_state_str, proj_str, state_str, rev_i64)) = row else {
        return Err(StoreError::NotFound(format!(
            "étape introuvable : {step_id}"
        )));
    };
    Ok(StepContext {
        run_id: run_str.parse()?,
        run_state: parse_run_state(&run_state_str)?,
        project_id: proj_str.parse()?,
        state: parse_step_state(&state_str)?,
        revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
    })
}

fn read_step_state_and_rev(
    conn: &Connection,
    step_id: StepId,
) -> Result<(StepState, Revision), StoreError> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT state, revision FROM step_instances WHERE step_id = ?1",
            [step_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((state_str, rev_i64)) = row else {
        return Err(StoreError::NotFound(format!(
            "étape introuvable : {step_id}"
        )));
    };
    Ok((
        parse_step_state(&state_str)?,
        Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
    ))
}

fn load_run_context_tx(tx: &Transaction<'_>, run_id: RunId) -> Result<RunContext, StoreError> {
    let row: Option<(String, String, i64, Option<i64>)> = tx
        .query_row(
            "SELECT m.project_id, r.state, r.revision, r.ended_at_ms
             FROM workflow_runs r
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE r.run_id = ?1",
            [run_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((proj_str, state_str, rev_i64, ended_at)) = row else {
        return Err(StoreError::NotFound(format!("run introuvable : {run_id}")));
    };
    Ok(RunContext {
        project_id: proj_str.parse()?,
        state: parse_run_state(&state_str)?,
        revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
        ended_at_ms: ended_at.map(TimestampMs::new),
    })
}

struct AppliedPauseRun {
    next_state: RunState,
    new_rev: Revision,
    pending_actions: Vec<ActionId>,
    has_active_activities: bool,
}

struct AppliedResumeRun {
    next_state: RunState,
    new_rev: Revision,
    pending_actions: Vec<ActionId>,
}

struct AppliedCancelRun {
    next_state: RunState,
    new_rev: Revision,
    ended_at_ms: Option<TimestampMs>,
    pending_actions: Vec<ActionId>,
    has_active_activities: bool,
}

fn apply_pause_run_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    run_id: RunId,
    ctx: &RunContext,
    activities_reconciled: bool,
) -> Result<AppliedPauseRun, StoreError> {
    crate::mechanical_replay::ensure_mechanical_scopes_not_frozen_tx(
        tx,
        cfg,
        Some(ctx.project_id),
        run_id,
    )?;
    let pending_actions = list_pending_reconciliation_actions(tx, run_id)?;
    let has_active_activities = has_active_run_activities_tx(tx, run_id)?;
    let effective_reconciled =
        activities_reconciled && pending_actions.is_empty() && !has_active_activities;
    let next_state = transition_run(
        ctx.state,
        RunEvent::PauseRun {
            activities_reconciled: effective_reconciled,
        },
    )?;
    let new_rev = ctx.revision.next();
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
        params![
            next_state.to_string(),
            rev_to_i64(new_rev)?,
            run_id.to_string(),
        ],
    )?;
    Ok(AppliedPauseRun {
        next_state,
        new_rev,
        pending_actions,
        has_active_activities,
    })
}

fn apply_resume_run_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    ctx: &RunContext,
) -> Result<AppliedResumeRun, StoreError> {
    crate::mechanical_replay::ensure_mechanical_scopes_not_frozen_tx(
        tx,
        cfg,
        Some(ctx.project_id),
        run_id,
    )?;
    ensure_no_unknown_actions_for_run_tx(tx, run_id)?;
    let next_state = transition_run(ctx.state, RunEvent::ResumeRun)?;
    let new_rev = ctx.revision.next();
    let pending_actions = list_pending_reconciliation_actions(tx, run_id)?;
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
        params![
            next_state.to_string(),
            rev_to_i64(new_rev)?,
            run_id.to_string(),
        ],
    )?;
    if next_state == RunState::Running {
        let _ = crate::mechanical_replay::requeue_paused_replay_worker_tx(
            tx, cfg, daemon, now, run_id,
        )?;
    }
    Ok(AppliedResumeRun {
        next_state,
        new_rev,
        pending_actions,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Transition transactionnelle partagée entre CancelRun et CancelMission (FIAB-1559)"
)]
fn apply_cancel_run_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    ctx: &RunContext,
    reconcile_immediately: bool,
    reason: &str,
) -> Result<AppliedCancelRun, StoreError> {
    crate::mechanical_replay::ensure_mechanical_scopes_not_frozen_tx(
        tx,
        cfg,
        Some(ctx.project_id),
        run_id,
    )?;
    let mut next_state = transition_run(ctx.state, RunEvent::CancelRun)?;
    let pending_actions = list_pending_reconciliation_actions(tx, run_id)?;
    let has_active_activities = has_active_run_activities_tx(tx, run_id)?;
    if next_state == RunState::Cancelling
        && reconcile_immediately
        && pending_actions.is_empty()
        && !has_active_activities
    {
        next_state = transition_run(next_state, RunEvent::CancellationReconciled)?;
    }
    let ended_at_ms = next_state.is_terminal().then_some(now);
    let new_rev = ctx.revision.next();
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2, ended_at_ms = ?3 WHERE run_id = ?4",
        params![
            next_state.to_string(),
            rev_to_i64(new_rev)?,
            ended_at_ms.map(|ts| ts.as_i64()),
            run_id.to_string(),
        ],
    )?;
    if next_state == RunState::Cancelled {
        cancel_run_children_tx(tx, cfg, daemon, now, run_id, ctx.project_id, reason)?;
    }
    Ok(AppliedCancelRun {
        next_state,
        new_rev,
        ended_at_ms,
        pending_actions,
        has_active_activities,
    })
}

fn mission_run_event_spec(
    run_id: RunId,
    project_id: ProjectId,
    new_rev: Revision,
    correlation_id: uuid::Uuid,
    event_type: &'static str,
    payload: Value,
) -> EventAppendSpec {
    let payload_map = match payload {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    EventAppendSpec {
        event_type: event_type.to_owned(),
        aggregate_type: AggregateKind::WorkflowRun,
        aggregate_id: run_id.as_uuid(),
        aggregate_revision: new_rev,
        project_id: Some(project_id),
        correlation_id,
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload: payload_map,
        sensitivity: Sensitivity::Project,
        outbox_destinations: Vec::new(),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Propagation transactionnelle d'une transition mission vers un workflow_run (FIAB-1559)"
)]
fn propagate_single_run_tx(
    tx: &Transaction<'_>,
    (cfg, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
    mission_str: &str,
    target_state: MissionState,
    reason: &str,
    correlation_id: uuid::Uuid,
    run_id_str: &str,
    generated_events: &mut Vec<EventAppendSpec>,
) -> Result<bool, StoreError> {
    let run_id: RunId = run_id_str.parse()?;
    let ctx = load_run_context_tx(tx, run_id)?;
    if ctx.state.is_terminal() {
        return Ok(false);
    }
    match target_state {
        MissionState::Paused => {
            if ctx.state != RunState::Running {
                return Ok(false);
            }
            let applied = apply_pause_run_tx(tx, cfg, run_id, &ctx, true)?;
            let is_pending_pause = applied.next_state == RunState::Blocked;
            let event_type = if applied.next_state == RunState::Paused {
                "RunPaused"
            } else {
                "RunBlocked"
            };
            generated_events.push(mission_run_event_spec(
                run_id,
                ctx.project_id,
                applied.new_rev,
                correlation_id,
                event_type,
                json!({
                    "run_id": run_id_str,
                    "mission_id": mission_str,
                    "cause": "mission_transition",
                    "pause_origin": "mission",
                    "pause_requested": is_pending_pause,
                    "state": applied.next_state.to_string(),
                    "pending_reconciliation_count": applied.pending_actions.len(),
                    "has_active_activities": applied.has_active_activities,
                    "reason": reason,
                }),
            ));
            Ok(is_pending_pause)
        }
        MissionState::Active => {
            if ctx.state != RunState::Paused {
                return Ok(false);
            }
            let applied = apply_resume_run_tx(tx, cfg, daemon, now, run_id, &ctx)?;
            generated_events.push(mission_run_event_spec(
                run_id,
                ctx.project_id,
                applied.new_rev,
                correlation_id,
                "RunResumed",
                json!({
                    "run_id": run_id_str,
                    "mission_id": mission_str,
                    "cause": "mission_transition",
                    "state": applied.next_state.to_string(),
                    "reason": reason,
                }),
            ));
            Ok(false)
        }
        MissionState::Cancelled => {
            if ctx.state == RunState::Cancelling {
                return Ok(true);
            }
            let applied = apply_cancel_run_tx(tx, cfg, daemon, now, run_id, &ctx, true, reason)?;
            let is_pending_cancel = applied.next_state == RunState::Cancelling;
            let event_type = if applied.next_state == RunState::Cancelled {
                "RunTerminated"
            } else {
                "RunCancelRequested"
            };
            generated_events.push(mission_run_event_spec(
                run_id,
                ctx.project_id,
                applied.new_rev,
                correlation_id,
                event_type,
                json!({
                    "run_id": run_id_str,
                    "mission_id": mission_str,
                    "cause": "mission_transition",
                    "state": applied.next_state.to_string(),
                    "pending_reconciliation_count": applied.pending_actions.len(),
                    "has_active_activities": applied.has_active_activities,
                    "reason": reason,
                }),
            ));
            Ok(is_pending_cancel)
        }
        _ => Ok(false),
    }
}

/// Propage transactionnellement `PauseMission`, `ResumeMission` ou `CancelMission` à tous les
/// `workflow_runs` non terminaux de la mission dans la même transaction `SQLite` (`FIAB-1559`,
/// F004 l. 39), sans jamais réactiver un run terminal et en distinguant arrêt demandé vs atteint.
///
/// Retourne `true` si au moins un run de la mission reste en cours d'arrêt (`cancelling` ou
/// `blocked` avec intention de pause).
///
/// # Errors
/// Propage toute erreur `SQLite`, gel de portée, action `outcome_unknown` ou transition illégale.
pub(crate) fn propagate_mission_transition_to_runs_tx(
    tx: &Transaction<'_>,
    (cfg, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
    envelope: &CommandEnvelope,
    mission_id: MissionId,
    target_state: MissionState,
    generated_events: &mut Vec<EventAppendSpec>,
) -> Result<bool, StoreError> {
    if !matches!(
        target_state,
        MissionState::Paused | MissionState::Active | MissionState::Cancelled
    ) {
        return Ok(false);
    }
    let reason = envelope
        .payload
        .get("reason")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("mission_transition");
    let run_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT run_id FROM workflow_runs
              WHERE mission_id = ?1
              ORDER BY started_at_ms ASC, run_id ASC",
        )?;
        stmt.query_map([mission_id.to_string()], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let correlation_id = envelope.request_id.as_uuid();
    let mission_str = mission_id.to_string();
    let mut has_pending_stop = false;

    for run_id_str in run_ids {
        if propagate_single_run_tx(
            tx,
            (cfg, daemon, now),
            &mission_str,
            target_state,
            reason,
            correlation_id,
            &run_id_str,
            generated_events,
        )? {
            has_pending_stop = true;
        }
    }
    Ok(has_pending_stop)
}

fn execute_cancel_run_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &CancelRunRequest,
    digest: Sha256Digest,
) -> Result<RunControlCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if let Some(receipt) = check_lineage_and_idempotency_tx(
        tx,
        &daemon,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        digest,
    )? {
        return read_run_control_replay(tx, req.run_id, receipt);
    }
    ensure_command_write_mode(&daemon)?;
    let ctx = load_run_context_tx(tx, req.run_id)?;
    if ctx.revision != req.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: ctx.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }
    let applied = apply_cancel_run_tx(
        tx,
        cfg,
        &daemon,
        now,
        req.run_id,
        &ctx,
        req.reconcile_immediately,
        &req.reason,
    )?;
    let run_id_str = req.run_id.to_string();
    let event_type = if applied.next_state == RunState::Cancelled {
        "RunTerminated"
    } else {
        "RunCancelRequested"
    };
    let receipt = record_event_and_receipt(
        tx,
        cfg,
        &daemon,
        now,
        ReceiptCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            command_type: "CancelRun",
            command_digest: digest,
            aggregate_kind: AggregateKind::WorkflowRun,
            aggregate_id: &run_id_str,
            new_revision: applied.new_rev,
            project_id: Some(ctx.project_id),
            event_type,
            payload: json!({
                "run_id": run_id_str,
                "state": applied.next_state.to_string(),
                "pending_reconciliation_count": applied.pending_actions.len(),
                "has_active_activities": applied.has_active_activities,
                "reason": req.reason,
            }),
            result_ref: Some(format!("workflow-run:{run_id_str}")),
        },
    )?;
    Ok(RunControlCommit {
        run_id: req.run_id,
        state: applied.next_state,
        revision: applied.new_rev,
        ended_at_ms: applied.ended_at_ms,
        pending_reconciliation_action_ids: applied.pending_actions,
        receipt,
        replayed: false,
    })
}

pub(crate) fn cancel_run_children_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &crate::commands::DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    project_id: ProjectId,
    reason: &str,
) -> Result<(), StoreError> {
    let run_id_str = run_id.to_string();
    tx.execute(
        "UPDATE replay_workers
         SET state = 'ended', wait_reason = NULL, admission_class = NULL, revision = revision + 1
         WHERE run_id = ?1 AND state IN ('queued', 'waiting_durable')",
        [&run_id_str],
    )?;
    close_unstarted_tasks_tx(
        tx,
        cfg,
        daemon,
        now,
        run_id,
        project_id,
        (StepState::Cancelled, reason),
    )?;
    tx.execute(
        "UPDATE step_instances SET state = 'cancelled', revision = revision + 1
         WHERE run_id = ?1 AND state NOT IN ('succeeded', 'failed', 'cancelled')",
        [&run_id_str],
    )?;
    tx.execute(
        "UPDATE workflow_timers SET state = 'cancelled', revision = revision + 1
         WHERE run_id = ?1 AND state = 'armed'",
        [&run_id_str],
    )?;
    Ok(())
}

/// Close work still waiting for its first admission, preserving any live attempt.
pub(crate) fn close_unstarted_tasks_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &crate::commands::DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    project_id: ProjectId,
    (outcome, reason): (StepState, &str),
) -> Result<(), StoreError> {
    let run_id_str = run_id.to_string();
    tx.execute(
        "UPDATE tasks SET state = ?2, revision = revision + 1
         WHERE run_id = ?1 AND state IN ('ready', 'queued')
           AND NOT EXISTS (SELECT 1 FROM invocations i WHERE i.task_id = tasks.task_id
             AND i.state IN ('admitted', 'running', 'checkpointing', 'reconciling'))",
        params![run_id_str, outcome.to_string()],
    )?;
    let invs: Vec<(String, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT invocation_id, revision FROM invocations
             WHERE run_id = ?1 AND state IN ('queued', 'waiting_durable')
             ORDER BY created_at_ms ASC, invocation_id ASC",
        )?;
        stmt.query_map([&run_id_str], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?
    };
    for (inv_s, rev_i64) in invs {
        let inv_id: InvocationId = inv_s.parse()?;
        let next_rev = Revision::new(u64::try_from(rev_i64).unwrap_or(0).saturating_add(1));
        tx.execute(
            "UPDATE invocations
             SET state = 'cancelled',
                 wait_reason = NULL,
                 terminal_at_ms = COALESCE(terminal_at_ms, ?1),
                 revision = ?2
             WHERE invocation_id = ?3 AND revision = ?4 AND state IN ('queued', 'waiting_durable')",
            params![now.as_i64(), rev_to_i64(next_rev)?, inv_s, rev_i64],
        )?;
        append_event(
            tx,
            cfg,
            daemon,
            now,
            AdmissionUnit::Invocation(inv_id),
            next_rev,
            Some(project_id),
            "InvocationCancelled",
            &json!({
                "run_id": run_id,
                "reason": reason,
            }),
        )?;
    }
    Ok(())
}

fn read_run_control_replay(
    tx: &Transaction<'_>,
    run_id: RunId,
    receipt: CommandReceipt,
) -> Result<RunControlCommit, StoreError> {
    let ctx = load_run_context_tx(tx, run_id)?;
    let pending = list_pending_reconciliation_actions(tx, run_id)?;
    Ok(RunControlCommit {
        run_id,
        state: ctx.state,
        revision: ctx.revision,
        ended_at_ms: ctx.ended_at_ms,
        pending_reconciliation_action_ids: pending,
        receipt,
        replayed: true,
    })
}

fn list_pending_reconciliation_actions(
    tx: &Transaction<'_>,
    run_id: RunId,
) -> Result<Vec<ActionId>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT action_id FROM actions
         WHERE run_id = ?1
           AND state IN ('dispatching', 'in_flight', 'outcome_unknown', 'cancel_requested')
         ORDER BY created_at_ms ASC, action_id ASC",
    )?;
    let rows = stmt.query_map([run_id.to_string()], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for item in rows {
        let id_str = item?;
        out.push(id_str.parse()?);
    }
    Ok(out)
}

fn has_active_run_activities_tx(tx: &Transaction<'_>, run_id: RunId) -> Result<bool, StoreError> {
    let run_str = run_id.to_string();
    let has_inv: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM invocations
            WHERE run_id = ?1
              AND state IN ('admitted', 'running', 'checkpointing', 'reconciling')
        )",
        [&run_str],
        |r| r.get(0),
    )?;
    if has_inv {
        return Ok(true);
    }
    let has_worker: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM replay_workers
            WHERE run_id = ?1
              AND state IN ('admitted', 'running', 'checkpointing', 'reconciling')
        )",
        [&run_str],
        |r| r.get(0),
    )?;
    Ok(has_worker)
}

fn ensure_no_unknown_actions_for_step_tx(
    tx: &Transaction<'_>,
    step_id: StepId,
) -> Result<(), StoreError> {
    let unknown: Option<String> = tx
        .query_row(
            "SELECT action_id FROM actions WHERE step_id = ?1 AND state = 'outcome_unknown' LIMIT 1",
            [step_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(action_str) = unknown {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id: action_str.parse()?,
            detail: "une action en issue inconnue bloque toute décision sur l'étape".to_owned(),
        });
    }
    Ok(())
}

fn ensure_no_unknown_actions_for_run_tx(
    tx: &Transaction<'_>,
    run_id: RunId,
) -> Result<(), StoreError> {
    let unknown: Option<String> = tx
        .query_row(
            "SELECT action_id FROM actions WHERE run_id = ?1 AND state = 'outcome_unknown' LIMIT 1",
            [run_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(action_str) = unknown {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id: action_str.parse()?,
            detail: "une action en issue inconnue bloque la reprise du run".to_owned(),
        });
    }
    Ok(())
}

fn read_domain_decision_conn(
    conn: &Connection,
    decision_id: &str,
) -> Result<DomainDecisionRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT decision_id, decision_kind, project_id, subject_kind, subject_id, verdict,
                    owner_epoch, reviewed_revision, evidence_bundle_id, reason, payload_json,
                    decided_by_principal_id, command_receipt_id, created_at_ms
             FROM domain_decisions
             WHERE decision_id = ?1",
            [decision_id],
            parse_decision_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "décision métier introuvable : '{decision_id}'"
        ))),
    }
}

fn parse_decision_row(
    row: &Row<'_>,
) -> Result<Result<DomainDecisionRecord, StoreError>, rusqlite::Error> {
    let decision_id: String = row.get(0)?;
    let decision_kind: String = row.get(1)?;
    let project_str: Option<String> = row.get(2)?;
    let subject_kind: String = row.get(3)?;
    let subject_id: String = row.get(4)?;
    let verdict: String = row.get(5)?;
    let owner_epoch: Option<i64> = row.get(6)?;
    let reviewed_rev: i64 = row.get(7)?;
    let evidence_bundle_id: Option<String> = row.get(8)?;
    let reason: String = row.get(9)?;
    let payload_json: String = row.get(10)?;
    let decided_by_principal_id: String = row.get(11)?;
    let receipt_str: String = row.get(12)?;
    let created_at_ms: i64 = row.get(13)?;

    let parsed = (|| -> Result<DomainDecisionRecord, StoreError> {
        Ok(DomainDecisionRecord {
            decision_id,
            decision_kind,
            project_id: project_str.map(|s| s.parse()).transpose()?,
            subject_kind,
            subject_id,
            verdict,
            owner_epoch: owner_epoch.map(|v| u64::try_from(v).unwrap_or(0)),
            reviewed_revision: Revision::new(u64::try_from(reviewed_rev).unwrap_or(0)),
            evidence_bundle_id,
            reason,
            payload: serde_json::from_str(&payload_json)?,
            decided_by_principal_id,
            command_receipt_id: receipt_str.parse()?,
            created_at_ms: TimestampMs::new(created_at_ms),
        })
    })();
    Ok(parsed)
}

fn read_workflow_draft_conn(
    conn: &Connection,
    draft_id: &str,
) -> Result<WorkflowDraftRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT draft_id, project_id, text_hash, text_utf8, revision,
                    created_by_actor, created_at_ms, updated_at_ms
             FROM workflow_drafts
             WHERE draft_id = ?1",
            [draft_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((id, proj_str, hash_str, bytes, rev_i64, actor, created_ms, updated_ms)) = row else {
        return Err(StoreError::NotFound(format!(
            "brouillon de workflow introuvable : '{draft_id}'"
        )));
    };
    let text_utf8 = String::from_utf8(bytes).map_err(|err| {
        StoreError::InvariantViolation(format!("brouillon workflow UTF-8 invalide : {err}"))
    })?;
    Ok(WorkflowDraftRecord {
        draft_id: id,
        project_id: proj_str.parse()?,
        text_hash: hash_str.parse()?,
        text_utf8,
        revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
        created_by_actor: actor,
        created_at_ms: TimestampMs::new(created_ms),
        updated_at_ms: TimestampMs::new(updated_ms),
    })
}

fn read_workflow_simulation_conn(
    conn: &Connection,
    simulation_id: &str,
) -> Result<WorkflowSimulationRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT simulation_id, project_id, draft_id, workflow_version_id, validation_report_id,
                    source_digest, scenario_name, fixture_seed, max_paths, explored_paths_count,
                    unexplored_branches_json, assumptions_json, trace_json, limitations_json,
                    result_status, content_hash, command_receipt_id, created_by_actor, created_at_ms
             FROM workflow_simulations
             WHERE simulation_id = ?1",
            [simulation_id],
            parse_simulation_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "simulation de workflow introuvable : '{simulation_id}'"
        ))),
    }
}

fn parse_simulation_row(
    row: &Row<'_>,
) -> Result<Result<WorkflowSimulationRecord, StoreError>, rusqlite::Error> {
    let simulation_id: String = row.get(0)?;
    let proj_str: String = row.get(1)?;
    let draft_id: Option<String> = row.get(2)?;
    let workflow_version_id: Option<String> = row.get(3)?;
    let validation_report_id: Option<String> = row.get(4)?;
    let source_digest: String = row.get(5)?;
    let scenario_name: String = row.get(6)?;
    let fixture_seed: i64 = row.get(7)?;
    let max_paths: i64 = row.get(8)?;
    let explored_paths_count: i64 = row.get(9)?;
    let unexplored_json: String = row.get(10)?;
    let assumptions_json: String = row.get(11)?;
    let trace_json: String = row.get(12)?;
    let limitations_json: String = row.get(13)?;
    let status_str: String = row.get(14)?;
    let content_hash: Option<String> = row.get(15)?;
    let receipt_str: String = row.get(16)?;
    let created_by_actor: String = row.get(17)?;
    let created_at_ms: i64 = row.get(18)?;

    let parsed = (|| -> Result<WorkflowSimulationRecord, StoreError> {
        Ok(WorkflowSimulationRecord {
            simulation_id,
            project_id: proj_str.parse()?,
            draft_id,
            workflow_version_id,
            validation_report_id,
            source_digest: source_digest.parse()?,
            scenario_name,
            fixture_seed,
            max_paths: u64::try_from(max_paths).unwrap_or(0),
            explored_paths_count: u64::try_from(explored_paths_count).unwrap_or(0),
            unexplored_branches: serde_json::from_str(&unexplored_json)?,
            assumptions: serde_json::from_str(&assumptions_json)?,
            trace: serde_json::from_str(&trace_json)?,
            limitations: serde_json::from_str(&limitations_json)?,
            result_status: WorkflowSimulationStatus::parse(&status_str)?,
            content_hash: content_hash.map(|s| s.parse()).transpose()?,
            command_receipt_id: receipt_str.parse()?,
            created_by_actor,
            created_at_ms: TimestampMs::new(created_at_ms),
        })
    })();
    Ok(parsed)
}

fn read_binding_conn(
    conn: &Connection,
    run_id: RunId,
    slot_id: &str,
) -> Result<RegistryBindingRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT bound_versions_hash, bound_event_id, state
             FROM registry_bindings
             WHERE run_id = ?1 AND slot_id = ?2",
            params![run_id.to_string(), slot_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((hash_str, bound_event_id, state)) = row else {
        return Err(StoreError::NotFound(format!(
            "liaison introuvable pour run={run_id} slot='{slot_id}'"
        )));
    };
    Ok(RegistryBindingRecord {
        run_id,
        slot_id: slot_id.to_owned(),
        bound_versions_hash: hash_str.parse()?,
        bound_event_id,
        state,
    })
}

fn read_workflow_version_conn(
    conn: &Connection,
    workflow_version_id: &str,
) -> Result<WorkflowVersionRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT wv.workflow_version_id, wv.registry_version_id, wp.workflow_id, wp.version,
                    wp.validation_report_id, wv.schema_version, wv.visibility, wv.content_hash,
                    wv.publication_project_id, wv.created_at_ms
             FROM workflow_versions wv
             LEFT JOIN workflow_publication_versions wp
               ON wp.workflow_version_id = wv.workflow_version_id
             WHERE wv.workflow_version_id = ?1",
            [workflow_version_id],
            parse_workflow_version_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "version de workflow introuvable : '{workflow_version_id}'"
        ))),
    }
}

fn list_workflows_conn(
    conn: &Connection,
    query: &ListWorkflowsQuery,
    limit: i64,
) -> Result<Vec<WorkflowVersionRecord>, StoreError> {
    let proj_str = query.project_id.map(|id| id.to_string());
    let mut stmt = conn.prepare(
        "SELECT wv.workflow_version_id, wv.registry_version_id, wp.workflow_id, wp.version,
                wp.validation_report_id, wv.schema_version, wv.visibility, wv.content_hash,
                wv.publication_project_id, wv.created_at_ms
         FROM workflow_versions wv
         LEFT JOIN workflow_publication_versions wp
           ON wp.workflow_version_id = wv.workflow_version_id
         WHERE (?1 IS NULL OR wv.publication_project_id = ?1)
           AND (?2 IS NULL OR wv.visibility = ?2)
         ORDER BY wv.created_at_ms DESC, wv.workflow_version_id ASC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(
        params![proj_str, query.visibility, limit],
        parse_workflow_version_row,
    )?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item??);
    }
    Ok(out)
}

fn parse_workflow_version_row(
    row: &Row<'_>,
) -> Result<Result<WorkflowVersionRecord, StoreError>, rusqlite::Error> {
    let workflow_version_id: String = row.get(0)?;
    let registry_version_id: Option<String> = row.get(1)?;
    let workflow_id: Option<String> = row.get(2)?;
    let version: Option<i64> = row.get(3)?;
    let validation_report_id: Option<String> = row.get(4)?;
    let schema_version: i64 = row.get(5)?;
    let visibility: String = row.get(6)?;
    let content_hash: String = row.get(7)?;
    let pub_proj_str: Option<String> = row.get(8)?;
    let created_at_ms: i64 = row.get(9)?;

    let parsed = (|| -> Result<WorkflowVersionRecord, StoreError> {
        Ok(WorkflowVersionRecord {
            workflow_version_id,
            registry_version_id,
            workflow_id,
            version: version.map(|v| u32::try_from(v).unwrap_or(0)),
            validation_report_id,
            schema_version: u32::try_from(schema_version).unwrap_or(1),
            visibility,
            content_hash: content_hash.parse()?,
            publication_project_id: pub_proj_str.map(|s| s.parse()).transpose()?,
            created_at_ms: TimestampMs::new(created_at_ms),
        })
    })();
    Ok(parsed)
}

fn parse_step_state(raw: &str) -> Result<StepState, StoreError> {
    match raw {
        "ready" => Ok(StepState::Ready),
        "queued" => Ok(StepState::Queued),
        "running" => Ok(StepState::Running),
        "waiting_evidence" => Ok(StepState::WaitingEvidence),
        "awaiting_decision" => Ok(StepState::AwaitingDecision),
        "blocked" => Ok(StepState::Blocked),
        "succeeded" => Ok(StepState::Succeeded),
        "failed" => Ok(StepState::Failed),
        "cancelled" => Ok(StepState::Cancelled),
        other => Err(StoreError::InvariantViolation(format!(
            "état step_instances inconnu : '{other}'"
        ))),
    }
}

#[test]
fn t_f006_normalization_replay_keeps_one_revision() -> Result<(), StoreError> {
    use unleash_domain::{Sequence, StreamId};
    use unleash_protocol::ReceiptState;

    // T-F006-007: regression on replay after a later edit of the same draft.
    let directory = tempfile::tempdir()?;
    let mut conn = Connection::open(directory.path().join("draft.sqlite"))?;
    let tx = conn.transaction()?;
    let original = br#"{"n":1}"#;
    let changed = br#"{"n":2}"#;
    let expected = Sha256Digest::from_bytes(original);
    let receipt = CommandReceipt {
        receipt_id: ReceiptId::from_u128(10),
        command_id: CommandId::from_u128(11),
        accepted_at: chrono::DateTime::UNIX_EPOCH,
        aggregate_id: uuid::Uuid::from_u128(12),
        new_revision: Revision::new(2),
        operation_id: None,
        state: ReceiptState::Completed,
        event_cursor: EventCursor::new(StreamId::from_u128(14), Sequence::new(1)),
        result_ref: Some("workflow-draft:d".into()),
    };
    tx.execute(
        "CREATE TABLE workflow_drafts AS SELECT 'd' AS draft_id, ?1 AS project_id,
        ?2 AS text_hash, ?3 AS text_utf8, 3 AS revision, 'user:fixture' AS created_by_actor,
        0 AS created_at_ms, 45 AS updated_at_ms",
        params![
            ProjectId::from_u128(1).to_string(),
            Sha256Digest::from_bytes(changed).as_prefixed_str(),
            changed.as_slice()
        ],
    )?;
    tx.execute("CREATE TABLE events AS SELECT ?1 AS causation_receipt_id,?2 AS payload_json",
        params![receipt.receipt_id.to_string(),json!({
            "previous_hash":expected.as_prefixed_str(),"normalized_hash":expected.as_prefixed_str(),
            "previous_byte_length":original.len(),"normalized_byte_length":original.len(),"changed":false
        }).to_string()])?;
    assert!(matches!(
        read_normalize_draft_replay_tx(&tx, "d", receipt.clone()),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    for text in [original.as_slice(), br#" { "n" : 1 } "#.as_slice()] {
        tx.execute(
            "UPDATE workflow_drafts SET text_utf8=?1,text_hash=?2",
            params![text, Sha256Digest::from_bytes(text).as_prefixed_str()],
        )?;
        let result = read_normalize_draft_replay_tx(&tx, "d", receipt.clone())?;
        assert_eq!(result.normalized_text.as_bytes(), original);
        assert_eq!(result.normalized_hash, expected);
        assert_eq!(result.draft.text_utf8, result.normalized_text);
        assert_eq!(result.draft.text_hash, expected);
        assert_eq!(result.draft.revision, result.receipt.new_revision);
        assert_eq!(result.draft.updated_at_ms, TimestampMs::new(0));
    }
    tx.execute(
        "UPDATE events SET payload_json=json_set(payload_json, '$.normalized_byte_length', 88)",
        [],
    )?;
    assert!(matches!(
        read_normalize_draft_replay_tx(&tx, "d", receipt),
        Err(StoreError::InvariantViolation(_))
    ));
    Ok(())
}

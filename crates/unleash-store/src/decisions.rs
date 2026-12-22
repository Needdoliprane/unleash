// SPDX-License-Identifier: Apache-2.0
//! Persistance append-only des décisions métier F004/F017 (`domain_decisions`).
//!
//! Couvre les 5 opérations : `RecordGoalDecision`, `RecordMissionDecision`,
//! `RecordDeclassificationDecision`, `GetDecision` et `ListDecisions`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AgentId, AgentLevel, AgentState, AuthorityGeneration, CommandId, DaemonMode,
    GoalId, InvocationId, MissionId, ModelPolicy, ProjectId, ReceiptId, RequestId, Revision,
    Sequence, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, EventCursor, ReasonCode, ReceiptState, Sensitivity,
    canonical_sha256, compute_command_digest_v2,
};
use uuid::Uuid;

use crate::admission::{
    AdmissionEligibilityObservation, AdmissionUnit, AdmissionUrgency, record_eligibility,
};
use crate::commands::{
    DaemonStateRow, NewAgent, ensure_scope_not_frozen_tx, insert_agent_and_session,
    read_daemon_state_tx,
};
use crate::config::{StoreConfig, WriteCriticality};
use crate::conversations::{
    CompletionPolicy, StagedCasObject, TxCommandMeta, bounded_limit, check_command_replay_tx,
    commit_event_and_receipt_tx, compute_next_offset, compute_request_command_digest,
    parse_prefixed_uuid, parse_uuid, publish_staged_cas_tx, read_goal_conn, read_mission_conn,
    release_staged_pin, require_active_principal_tx, stage_cas_bytes,
};
use crate::objects::read_verified_object_bytes_conn;
use crate::policies_secrets::{
    AlertSeverity, CallerAuthority, CallerRole, NewAlertSpec, SubjectKind,
    ensure_subject_not_blocked_tx, record_alert_tx,
};
use crate::{CommitOutcome, SnapshotProjection, StoreError, UnleashStore};

#[path = "delegation_scope.rs"]
mod delegation_scope;

#[path = "agent_bootstrap.rs"]
mod agent_bootstrap;
pub use agent_bootstrap::ProjectLeaderBootstrapSnapshot;

const DEFAULT_PAGE_LIMIT: u32 = 50;
const MAX_PAGE_LIMIT: u32 = 200;

/// Catégorie persistée dans `domain_decisions.decision_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainDecisionKind {
    /// Décision de clôture ou d'arbitrage sur un goal (`RecordGoalDecision`).
    GoalDecision,
    /// Décision de clôture ou d'arbitrage sur une mission (`RecordMissionDecision`).
    MissionDecision,
    /// Acceptation d'une étape (`AcceptStep`).
    AcceptStep,
    /// Demande de correction (`RequestCorrection`).
    RequestCorrection,
    /// Décision humaine de déclassification de données (`RecordDeclassificationDecision`).
    Declassification,
}

impl DomainDecisionKind {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GoalDecision => "goal_decision",
            Self::MissionDecision => "mission_decision",
            Self::AcceptStep => "accept_step",
            Self::RequestCorrection => "request_correction",
            Self::Declassification => "declassification",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "goal_decision" => Ok(Self::GoalDecision),
            "mission_decision" => Ok(Self::MissionDecision),
            "accept_step" => Ok(Self::AcceptStep),
            "request_correction" => Ok(Self::RequestCorrection),
            "declassification" => Ok(Self::Declassification),
            other => Err(StoreError::InvariantViolation(format!(
                "decision_kind inconnu : '{other}'"
            ))),
        }
    }
}

/// Verdict typé d'une décision de clôture de goal ou de mission (F004 R6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosureVerdict {
    /// Acceptation finale (mène mission à `succeeded`, goal à `achieved`).
    Accept,
    /// Reprise demandée (conserve `active` ou `blocked`).
    Rework,
    /// Escalade visible (`blocked`).
    Escalate,
    /// Décision négative finale (mission à `failed`, goal à `blocked`).
    Fail,
}

impl ClosureVerdict {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Rework => "rework",
            Self::Escalate => "escalate",
            Self::Fail => "fail",
        }
    }
}

/// Verdict typé d'une décision de déclassification F012/F017.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclassificationVerdict {
    /// Déclassification approuvée sous portée et validité bornées.
    Approved,
    /// Déclassification refusée.
    Denied,
}

impl DeclassificationVerdict {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
        }
    }
}

/// Requête de commande `RecordGoalDecision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordGoalDecisionRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Goal ciblé.
    pub goal_id: GoalId,
    /// Révision attendue du goal.
    pub expected_revision: Revision,
    /// Révision des critères examinés.
    pub criteria_revision: Revision,
    /// Révision exacte du goal examinée par le décideur.
    pub reviewed_revision: Revision,
    /// Époque d'affectation du propriétaire examinée.
    pub owner_epoch: u64,
    /// Verdict de clôture.
    pub verdict: ClosureVerdict,
    /// Indique si les critères observables requis sont satisfaits.
    pub criteria_satisfied: bool,
    /// Identifiant du bundle de preuves examiné.
    pub evidence_bundle_id: Option<String>,
    /// Principal actif émetteur de la décision.
    pub decided_by_principal_id: String,
    /// Vrai lorsqu'un principal humain exerce un override explicitement autorisé.
    pub human_override: bool,
    /// Justification partageable (jamais de raisonnement privé).
    pub reason: String,
}

/// Requête de commande `RecordMissionDecision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordMissionDecisionRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Mission ciblée.
    pub mission_id: MissionId,
    /// Révision attendue de la mission.
    pub expected_revision: Revision,
    /// Révision des critères examinés.
    pub criteria_revision: Revision,
    /// Révision exacte de la mission examinée par le décideur.
    pub reviewed_revision: Revision,
    /// Époque d'affectation du propriétaire ou du leader examinée.
    pub owner_epoch: u64,
    /// Verdict de clôture.
    pub verdict: ClosureVerdict,
    /// Indique si les critères observables requis sont satisfaits.
    pub criteria_satisfied: bool,
    /// Identifiant du bundle de preuves examiné.
    pub evidence_bundle_id: Option<String>,
    /// Principal actif émetteur de la décision.
    pub decided_by_principal_id: String,
    /// Vrai lorsqu'un principal humain exerce un override explicitement autorisé.
    pub human_override: bool,
    /// Justification partageable.
    pub reason: String,
}

/// Requête de commande `RecordDeclassificationDecision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordDeclassificationDecisionRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Nature du sujet ciblé (`context_manifest`, `artifact`, `document_snapshot`, ...).
    pub subject_kind: String,
    /// Identifiant du sujet ciblé.
    pub subject_id: String,
    /// Révision examinée du sujet.
    pub reviewed_revision: Revision,
    /// Sources concernées par la déclassification.
    pub sources: Vec<String>,
    /// Politique de données avant transformation.
    pub before_policy: String,
    /// Politique de données après transformation.
    pub after_policy: String,
    /// Description de la transformation appliquée.
    pub transformation: String,
    /// Destination autorisée.
    pub destination: String,
    /// Empreinte `SHA-256` du contenu visé.
    pub content_digest: Sha256Digest,
    /// Portée exacte de validité de la déclassification.
    pub scope: String,
    /// Borne temporelle d'expiration (ms UTC, strictement postérieure à maintenant).
    pub valid_until_ms: TimestampMs,
    /// Verdict (`approved` ou `denied`).
    pub verdict: DeclassificationVerdict,
    /// Principal humain actif émetteur de la décision (jamais agent ni système).
    pub decided_by_principal_id: String,
    /// Atteste que le principal humain détient l'autorité sur chaque source.
    pub authorized_on_sources: bool,
    /// Atteste que le principal humain détient l'autorité sur la destination.
    pub authorized_on_destination: bool,
    /// Justification partageable.
    pub reason: String,
}

/// Enregistrement append-only d'une décision (`domain_decisions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainDecisionRecord {
    /// Identifiant durable unique de la décision.
    pub decision_id: Uuid,
    /// Catégorie de décision.
    pub decision_kind: DomainDecisionKind,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Nature du sujet.
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Verdict enregistré.
    pub verdict: String,
    /// Époque d'affectation examinée éventuelle.
    pub owner_epoch: Option<u64>,
    /// Révision exacte examinée.
    pub reviewed_revision: Revision,
    /// Bundle de preuves éventuel.
    pub evidence_bundle_id: Option<String>,
    /// Justification partageable.
    pub reason: String,
    /// Charge structurée complémentaire.
    pub payload_json: Value,
    /// Principal décideur.
    pub decided_by_principal_id: String,
    /// Reçu de commande causal.
    pub command_receipt_id: ReceiptId,
    /// Horodatage d'enregistrement (ms UTC).
    pub created_at_ms: TimestampMs,
}

/// Résultat durable d'une commande de décision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainDecisionResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Décision immuable persistée.
    pub decision: DomainDecisionRecord,
    /// Nouvel état du sujet lorsqu'une transition a eu lieu (goal ou mission).
    pub resulting_subject_state: Option<String>,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
    /// Curseurs additionnels émis atomiquement (clôture ou réarmement de chaîne de décision).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_event_cursors: Vec<EventCursor>,
}

/// Instantané transactionnel d'une clôture `goal` ou `mission` validé par `unleash-harness::orchestration::closure::check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosureCheckSnapshot {
    /// Nature du sujet (`goal` ou `mission`).
    pub subject_kind: String,
    /// Politique de clôture active.
    pub policy: CompletionPolicy,
    /// État courant du sujet.
    pub subject_state: String,
    /// Révision attendue dans l'enveloppe.
    pub expected_revision: Revision,
    /// Révision exacte examinée.
    pub reviewed_revision: Revision,
    /// Révision actuelle en base.
    pub current_revision: Revision,
    /// Époque attendue par la requête.
    pub expected_owner_epoch: u64,
    /// Époque active en base.
    pub current_owner_epoch: u64,
    /// Propriétaire humain éventuel.
    pub subject_owner_user_id: Option<String>,
    /// Propriétaire agent effectif éventuel.
    pub subject_owner_agent_id: Option<AgentId>,
    /// Politique modèle active sur la portée (par exemple `ModelPolicy::Forbidden`).
    pub model_policy: ModelPolicy,
    /// Verdict demandé.
    pub verdict: ClosureVerdict,
    /// Critères observables satisfaits.
    pub criteria_satisfied: bool,
    /// Identifiant d'action bloquante en `outcome_unknown` si présente.
    pub unresolved_action_id: Option<ActionId>,
    /// Quiescence des missions/runs enfants.
    pub is_quiescent: bool,
    /// Principal décideur.
    pub decider_principal_id: String,
    /// Type de principal (`user`, `agent`, `system`, `service`).
    pub decider_principal_kind: String,
    /// Dérogation humaine explicite.
    pub human_override: bool,
    /// Justification partageable.
    pub reason: String,
}

/// Requête de lecture `ListDecisions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDecisionsQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par catégorie de décision.
    pub decision_kind: Option<DomainDecisionKind>,
    /// Filtre optionnel par nature de sujet.
    pub subject_kind: Option<String>,
    /// Filtre optionnel par identifiant de sujet.
    pub subject_id: Option<String>,
    /// Filtre optionnel par verdict.
    pub verdict: Option<String>,
    /// Nombre maximal d'éléments.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Page paginée de décisions (`ListDecisions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainDecisionPage {
    /// Décisions retournées.
    pub items: Vec<DomainDecisionRecord>,
    /// Nombre total correspondant au filtre.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

impl UnleashStore {
    /// Enregistre une décision de clôture ou d'arbitrage de goal (`RecordGoalDecision`).
    ///
    /// # Errors
    /// Refuse un motif vide, une révision obsolète (`RevisionConflict`), un `owner_epoch`
    /// périmé (`OWNER_EPOCH_CHANGED`), une autorité insuffisante (`DECISION_AUTHORITY_REQUIRED`),
    /// des critères non satisfaits (`DONE_NOT_MET`) ou un effet externe `outcome_unknown`
    /// (`UNRESOLVED_EFFECT`).
    pub fn record_goal_decision(
        &self,
        req: RecordGoalDecisionRequest,
    ) -> Result<DomainDecisionResult, StoreError> {
        self.record_goal_decision_with(req, baseline_closure_check)
    }

    /// Variante de [`Self::record_goal_decision`] injectant le vérificateur de clôture
    /// du harness (`unleash-harness::orchestration::closure::check`) dans la transaction writer.
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::record_goal_decision`] ainsi que les refus
    /// retournés par `validate`.
    pub fn record_goal_decision_with<F>(
        &self,
        req: RecordGoalDecisionRequest,
        validate: F,
    ) -> Result<DomainDecisionResult, StoreError>
    where
        F: FnOnce(&ClosureCheckSnapshot) -> Result<(), StoreError> + Send + 'static,
    {
        if req.reason.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "RecordGoalDecision exige un reason non vide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("RecordGoalDecision", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_record_goal_decision(
                tx,
                &config,
                now_ms,
                &req,
                command_digest,
                validate,
                active_progress_policy(),
            )
        })
    }

    /// Enregistre une décision de clôture ou d'arbitrage de mission (`RecordMissionDecision`).
    ///
    /// # Errors
    /// Refuse un motif vide, une révision obsolète (`RevisionConflict`), un `owner_epoch`
    /// périmé (`OWNER_EPOCH_CHANGED`), une autorité insuffisante (`DECISION_AUTHORITY_REQUIRED`),
    /// des critères non satisfaits (`DONE_NOT_MET`) ou un effet externe `outcome_unknown`.
    pub fn record_mission_decision(
        &self,
        req: RecordMissionDecisionRequest,
    ) -> Result<DomainDecisionResult, StoreError> {
        self.record_mission_decision_with(req, baseline_closure_check)
    }

    /// Variante de [`Self::record_mission_decision`] injectant le vérificateur de clôture
    /// du harness (`unleash-harness::orchestration::closure::check`) dans la transaction writer.
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::record_mission_decision`] ainsi que les refus
    /// retournés par `validate`.
    pub fn record_mission_decision_with<F>(
        &self,
        req: RecordMissionDecisionRequest,
        validate: F,
    ) -> Result<DomainDecisionResult, StoreError>
    where
        F: FnOnce(&ClosureCheckSnapshot) -> Result<(), StoreError> + Send + 'static,
    {
        if req.reason.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "RecordMissionDecision exige un reason non vide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("RecordMissionDecision", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_record_mission_decision(
                tx,
                &config,
                now_ms,
                &req,
                command_digest,
                validate,
                active_progress_policy(),
            )
        })
    }

    /// Enregistre une décision humaine immuable de déclassification (`RecordDeclassificationDecision`).
    ///
    /// # Errors
    /// Refuse tout principal non humain ou non autorisé sur sources et destination
    /// (`DECLASSIFICATION_AUTHORITY_REQUIRED`), ou une politique/validité incohérente
    /// (`DATA_POLICY_CONFLICT`).
    pub fn record_declassification_decision(
        &self,
        req: RecordDeclassificationDecisionRequest,
    ) -> Result<DomainDecisionResult, StoreError> {
        if req.reason.trim().is_empty()
            || req.subject_kind.trim().is_empty()
            || req.subject_id.trim().is_empty()
            || req.sources.is_empty()
            || req.transformation.trim().is_empty()
            || req.destination.trim().is_empty()
            || req.scope.trim().is_empty()
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "RecordDeclassificationDecision exige des champs structurants non vides"
                    .to_owned(),
            });
        }
        let command_digest =
            compute_request_command_digest("RecordDeclassificationDecision", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_record_declassification_decision(tx, &config, now_ms, &req, command_digest)
        })
    }

    /// Lit une décision exacte (`GetDecision`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la décision n'existe pas.
    pub fn get_decision(
        &self,
        decision_id: Uuid,
    ) -> Result<SnapshotProjection<DomainDecisionRecord>, StoreError> {
        self.project_snapshot(move |conn| read_decision_conn(conn, decision_id))
    }

    /// Liste les décisions filtrées et paginées (`ListDecisions`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn list_decisions(
        &self,
        query: ListDecisionsQuery,
    ) -> Result<SnapshotProjection<DomainDecisionPage>, StoreError> {
        self.project_snapshot(move |conn| list_decisions_conn(conn, &query))
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RecordGoalDecision : contrôles d'epoch, autorité, critères, transition, chaîne de décision et journalisation"
)]
fn tx_record_goal_decision<F>(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &RecordGoalDecisionRequest,
    command_digest: Sha256Digest,
    validate: F,
    progress_policy: &dyn DecisionProgressPolicyPort,
) -> Result<DomainDecisionResult, StoreError>
where
    F: FnOnce(&ClosureCheckSnapshot) -> Result<(), StoreError>,
{
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let decision_id = parse_prefixed_uuid(receipt.result_ref.as_deref(), "decision:")?;
        let decision = read_decision_conn(tx, decision_id)?;
        let resulting_subject_state = decision
            .payload_json
            .get("resulting_state")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        return Ok(DomainDecisionResult {
            receipt,
            decision,
            resulting_subject_state,
            replayed: true,
            extra_event_cursors: Vec::new(),
        });
    }

    let goal = read_goal_conn(tx, req.goal_id)?;
    let decider_principal_kind = require_active_principal_tx(tx, &req.decided_by_principal_id)?;
    let unresolved_action_id = find_unresolved_goal_action_tx(tx, req.goal_id)?;
    let is_quiescent = goal_is_quiescent_tx(tx, req.goal_id)?;
    let model_policy = if goal_has_forbidden_run_tx(tx, req.goal_id)? {
        ModelPolicy::Forbidden
    } else {
        ModelPolicy::AllowedBounded
    };

    let snapshot = ClosureCheckSnapshot {
        subject_kind: "goal".to_owned(),
        policy: goal.completion_policy,
        subject_state: goal.state.clone(),
        expected_revision: req.expected_revision,
        reviewed_revision: req.reviewed_revision,
        current_revision: goal.revision,
        expected_owner_epoch: req.owner_epoch,
        current_owner_epoch: goal.owner_epoch,
        subject_owner_user_id: goal.owner_user_id.clone(),
        subject_owner_agent_id: goal.owner_agent_id,
        model_policy,
        verdict: req.verdict,
        criteria_satisfied: req.criteria_satisfied,
        unresolved_action_id,
        is_quiescent,
        decider_principal_id: req.decided_by_principal_id.clone(),
        decider_principal_kind: decider_principal_kind.clone(),
        human_override: req.human_override,
        reason: req.reason.clone(),
    };
    validate(&snapshot).map_err(|err| attach_command_id(err, req.command_id))?;
    baseline_closure_check(&snapshot).map_err(|err| attach_command_id(err, req.command_id))?;

    let next_state = match req.verdict {
        ClosureVerdict::Accept => "achieved",
        ClosureVerdict::Rework => {
            if goal.state == "blocked" {
                "blocked"
            } else {
                "active"
            }
        }
        ClosureVerdict::Escalate | ClosureVerdict::Fail => "blocked",
    };
    let next_rev = Revision::new(goal.revision.as_u64().saturating_add(1));

    let changed = tx.execute(
        "UPDATE goals SET state = ?1, revision = ?2 WHERE goal_id = ?3 AND revision = ?4",
        params![
            next_state,
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            req.goal_id.to_string(),
            i64::try_from(goal.revision.as_u64()).unwrap_or(i64::MAX),
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: goal.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let decision_id = config.id_generator.new_uuid();
    let payload = json!({
        "goal_id": req.goal_id,
        "criteria_revision": req.criteria_revision,
        "reviewed_revision": req.reviewed_revision,
        "owner_epoch": req.owner_epoch,
        "verdict": req.verdict.as_str(),
        "criteria_satisfied": req.criteria_satisfied,
        "human_override": req.human_override,
        "resulting_state": next_state,
    });

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "RecordGoalDecision",
            aggregate_type: "goal",
            aggregate_id: req.goal_id.as_uuid(),
            project_id: Some(goal.project_id),
            new_revision: next_rev,
            event_type: "GoalDecisionRecorded",
            event_payload: payload.clone(),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("decision:{decision_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO domain_decisions(
            decision_id, decision_kind, project_id, subject_kind, subject_id,
            verdict, owner_epoch, reviewed_revision, evidence_bundle_id,
            reason, payload_json, decided_by_principal_id, command_receipt_id, created_at_ms
         ) VALUES(?1, 'goal_decision', ?2, 'goal', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            decision_id.to_string(),
            goal.project_id.to_string(),
            req.goal_id.to_string(),
            req.verdict.as_str(),
            i64::try_from(req.owner_epoch).unwrap_or(i64::MAX),
            i64::try_from(req.reviewed_revision.as_u64()).unwrap_or(i64::MAX),
            req.evidence_bundle_id,
            req.reason,
            serde_json::to_string(&payload)?,
            req.decided_by_principal_id,
            committed.receipt.receipt_id.to_string(),
            now_ms.as_i64(),
        ],
    )?;

    let mut extra_event_cursors = Vec::new();
    if req.verdict == ClosureVerdict::Accept {
        extra_event_cursors.extend(close_decision_chain_for_subject_tx(
            tx,
            config,
            now_ms,
            "goal",
            &req.goal_id.to_string(),
            Some(goal.project_id),
            &req.reason,
        )?);
    } else if req.verdict == ClosureVerdict::Rework || decider_principal_kind == "user" {
        let kind = if decider_principal_kind == "user" {
            DecisionChainProgressKind::HumanMandateRevision
        } else {
            DecisionChainProgressKind::RequiredObservableResult
        };
        if let Some(cursors) = record_admissible_progress_in_tx(
            tx,
            config,
            now_ms,
            "goal",
            &req.goal_id.to_string(),
            Some(goal.project_id),
            committed.event_id,
            kind,
            &req.reason,
            progress_policy,
        )? {
            extra_event_cursors.extend(cursors);
        }
    }

    let decision = read_decision_conn(tx, decision_id)?;
    Ok(DomainDecisionResult {
        receipt: committed.receipt,
        decision,
        resulting_subject_state: Some(next_state.to_owned()),
        replayed: false,
        extra_event_cursors,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RecordMissionDecision : contrôles d'epoch, autorité, critères, transition, chaîne de décision et journalisation"
)]
fn tx_record_mission_decision<F>(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &RecordMissionDecisionRequest,
    command_digest: Sha256Digest,
    validate: F,
    progress_policy: &dyn DecisionProgressPolicyPort,
) -> Result<DomainDecisionResult, StoreError>
where
    F: FnOnce(&ClosureCheckSnapshot) -> Result<(), StoreError>,
{
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let decision_id = parse_prefixed_uuid(receipt.result_ref.as_deref(), "decision:")?;
        let decision = read_decision_conn(tx, decision_id)?;
        let resulting_subject_state = decision
            .payload_json
            .get("resulting_state")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        return Ok(DomainDecisionResult {
            receipt,
            decision,
            resulting_subject_state,
            replayed: true,
            extra_event_cursors: Vec::new(),
        });
    }

    let mission = read_mission_conn(tx, req.mission_id)?;
    let expected_epoch = read_mission_owner_epoch_conn(tx, req.mission_id)?;
    let decider_principal_kind = require_active_principal_tx(tx, &req.decided_by_principal_id)?;
    let unresolved_action_id = find_unresolved_mission_action_tx(tx, req.mission_id)?;
    let is_quiescent = mission_is_quiescent_tx(tx, req.mission_id)?;
    let model_policy = if mission_has_any_forbidden_run_tx(tx, req.mission_id)? {
        ModelPolicy::Forbidden
    } else {
        ModelPolicy::AllowedBounded
    };

    let snapshot = ClosureCheckSnapshot {
        subject_kind: "mission".to_owned(),
        policy: mission.completion_policy,
        subject_state: mission.state.clone(),
        expected_revision: req.expected_revision,
        reviewed_revision: req.reviewed_revision,
        current_revision: mission.revision,
        expected_owner_epoch: req.owner_epoch,
        current_owner_epoch: expected_epoch,
        subject_owner_user_id: mission.owner_user_id.clone(),
        subject_owner_agent_id: mission.owner_agent_id,
        model_policy,
        verdict: req.verdict,
        criteria_satisfied: req.criteria_satisfied,
        unresolved_action_id,
        is_quiescent,
        decider_principal_id: req.decided_by_principal_id.clone(),
        decider_principal_kind: decider_principal_kind.clone(),
        human_override: req.human_override,
        reason: req.reason.clone(),
    };
    validate(&snapshot).map_err(|err| attach_command_id(err, req.command_id))?;
    baseline_closure_check(&snapshot).map_err(|err| attach_command_id(err, req.command_id))?;

    let next_state = match req.verdict {
        ClosureVerdict::Accept => "succeeded",
        ClosureVerdict::Rework => {
            if mission.state == "blocked" {
                "blocked"
            } else {
                "active"
            }
        }
        ClosureVerdict::Escalate => "blocked",
        ClosureVerdict::Fail => "failed",
    };
    let next_rev = Revision::new(mission.revision.as_u64().saturating_add(1));

    let changed = tx.execute(
        "UPDATE missions SET state = ?1, revision = ?2 WHERE mission_id = ?3 AND revision = ?4",
        params![
            next_state,
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            req.mission_id.to_string(),
            i64::try_from(mission.revision.as_u64()).unwrap_or(i64::MAX),
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: mission.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let decision_id = config.id_generator.new_uuid();
    let payload = json!({
        "mission_id": req.mission_id,
        "criteria_revision": req.criteria_revision,
        "reviewed_revision": req.reviewed_revision,
        "owner_epoch": req.owner_epoch,
        "verdict": req.verdict.as_str(),
        "criteria_satisfied": req.criteria_satisfied,
        "human_override": req.human_override,
        "resulting_state": next_state,
    });

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "RecordMissionDecision",
            aggregate_type: "mission",
            aggregate_id: req.mission_id.as_uuid(),
            project_id: Some(mission.project_id),
            new_revision: next_rev,
            event_type: "MissionDecisionRecorded",
            event_payload: payload.clone(),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("decision:{decision_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO domain_decisions(
            decision_id, decision_kind, project_id, subject_kind, subject_id,
            verdict, owner_epoch, reviewed_revision, evidence_bundle_id,
            reason, payload_json, decided_by_principal_id, command_receipt_id, created_at_ms
         ) VALUES(?1, 'mission_decision', ?2, 'mission', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            decision_id.to_string(),
            mission.project_id.to_string(),
            req.mission_id.to_string(),
            req.verdict.as_str(),
            i64::try_from(req.owner_epoch).unwrap_or(i64::MAX),
            i64::try_from(req.reviewed_revision.as_u64()).unwrap_or(i64::MAX),
            req.evidence_bundle_id,
            req.reason,
            serde_json::to_string(&payload)?,
            req.decided_by_principal_id,
            committed.receipt.receipt_id.to_string(),
            now_ms.as_i64(),
        ],
    )?;

    let mut extra_event_cursors = Vec::new();
    if matches!(req.verdict, ClosureVerdict::Accept | ClosureVerdict::Fail) {
        extra_event_cursors.extend(close_decision_chain_for_subject_tx(
            tx,
            config,
            now_ms,
            "mission",
            &req.mission_id.to_string(),
            Some(mission.project_id),
            &req.reason,
        )?);
    } else if req.verdict == ClosureVerdict::Rework || decider_principal_kind == "user" {
        let kind = if decider_principal_kind == "user" {
            DecisionChainProgressKind::HumanMandateRevision
        } else {
            DecisionChainProgressKind::RequiredObservableResult
        };
        if let Some(cursors) = record_admissible_progress_in_tx(
            tx,
            config,
            now_ms,
            "mission",
            &req.mission_id.to_string(),
            Some(mission.project_id),
            committed.event_id,
            kind,
            &req.reason,
            progress_policy,
        )? {
            extra_event_cursors.extend(cursors);
        }
    }

    let decision = read_decision_conn(tx, decision_id)?;
    Ok(DomainDecisionResult {
        receipt: committed.receipt,
        decision,
        resulting_subject_state: Some(next_state.to_owned()),
        replayed: false,
        extra_event_cursors,
    })
}

fn read_mission_owner_epoch_conn(
    conn: &Connection,
    mission_id: MissionId,
) -> Result<u64, StoreError> {
    let active_epoch: Option<i64> = conn.query_row(
        "SELECT MAX(assignment_epoch) FROM mission_assignments
          WHERE mission_id = ?1 AND state = 'active'",
        [mission_id.to_string()],
        |r| r.get(0),
    )?;
    let epoch_i64: i64 = match active_epoch {
        Some(ep) => ep,
        None => conn.query_row(
            "SELECT COALESCE(MAX(assignment_epoch), 0) FROM mission_assignments
              WHERE mission_id = ?1",
            [mission_id.to_string()],
            |r| r.get(0),
        )?,
    };
    u64::try_from(epoch_i64)
        .map_err(|_| StoreError::InvariantViolation("assignment_epoch négatif en base".to_owned()))
}

fn baseline_closure_check(snap: &ClosureCheckSnapshot) -> Result<(), StoreError> {
    if snap.reason.trim().is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "motif de clôture obligatoire non vide".to_owned(),
        });
    }
    let is_terminal = if snap.subject_kind == "goal" {
        matches!(snap.subject_state.as_str(), "achieved" | "cancelled")
    } else {
        matches!(
            snap.subject_state.as_str(),
            "succeeded" | "failed" | "cancelled"
        )
    };
    if is_terminal {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "sujet {} déjà terminal ({})",
                snap.subject_kind, snap.subject_state
            ),
        });
    }
    if snap.current_revision != snap.expected_revision
        || snap.reviewed_revision != snap.current_revision
    {
        return Err(StoreError::RevisionConflict {
            current_revision: snap.current_revision,
            expected_revision: snap.expected_revision,
            command_id: None,
        });
    }
    if snap.expected_owner_epoch != snap.current_owner_epoch {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::OwnerEpochChanged),
            message: format!(
                "owner_epoch périmé : attendu {}, courant {}",
                snap.expected_owner_epoch, snap.current_owner_epoch
            ),
        });
    }
    check_closure_authority(snap)?;
    let requires_quiescent_clean = if snap.subject_kind == "goal" {
        snap.verdict == ClosureVerdict::Accept
    } else {
        matches!(snap.verdict, ClosureVerdict::Accept | ClosureVerdict::Fail)
    };
    if requires_quiescent_clean {
        if let Some(action_id) = snap.unresolved_action_id {
            return Err(StoreError::ActionOutcomeUnknown {
                action_id,
                detail: "action en état outcome_unknown bloque la clôture".to_owned(),
            });
        }
        if !snap.is_quiescent {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DoneNotMet),
                message: "sujet non quiescent pour cette clôture finale".to_owned(),
            });
        }
    }
    if snap.verdict == ClosureVerdict::Accept && !snap.criteria_satisfied {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DoneNotMet),
            message: "critères de fin non satisfaits".to_owned(),
        });
    }
    Ok(())
}

fn check_closure_authority(snap: &ClosureCheckSnapshot) -> Result<(), StoreError> {
    if snap.model_policy == ModelPolicy::Forbidden
        && snap.policy == CompletionPolicy::OwnerAgent
        && !(snap.decider_principal_kind == "user" && snap.human_override)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AutomationModePolicyMismatch),
            message: "politique owner_agent interdite sous model_policy=forbidden".to_owned(),
        });
    }
    let allowed = match snap.policy {
        CompletionPolicy::Human => {
            snap.decider_principal_kind == "user"
                && snap
                    .subject_owner_user_id
                    .as_deref()
                    .is_none_or(|owner| owner == snap.decider_principal_id)
        }
        CompletionPolicy::Mechanical => {
            matches!(snap.decider_principal_kind.as_str(), "system" | "service")
                || (snap.decider_principal_kind == "user" && snap.human_override)
        }
        CompletionPolicy::OwnerAgent => {
            if snap.decider_principal_kind == "user" && snap.human_override {
                true
            } else if snap.decider_principal_kind == "agent" {
                snap.subject_owner_agent_id.is_some_and(|owner| {
                    let owner_s = owner.to_string();
                    snap.decider_principal_id == owner_s
                        || snap.decider_principal_id == format!("agent:{owner_s}")
                })
            } else {
                false
            }
        }
    };
    if !allowed {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DecisionAuthorityRequired,
            message: format!(
                "principal '{}' ({}) non habilité pour completion_policy={}",
                snap.decider_principal_id,
                snap.decider_principal_kind,
                snap.policy.as_str()
            ),
        });
    }
    Ok(())
}

fn tx_record_declassification_decision(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &RecordDeclassificationDecisionRequest,
    command_digest: Sha256Digest,
) -> Result<DomainDecisionResult, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let decision_id = parse_prefixed_uuid(receipt.result_ref.as_deref(), "decision:")?;
        let decision = read_decision_conn(tx, decision_id)?;
        return Ok(DomainDecisionResult {
            receipt,
            decision,
            resulting_subject_state: None,
            replayed: true,
            extra_event_cursors: Vec::new(),
        });
    }

    let principal_kind = require_active_principal_tx(tx, &req.decided_by_principal_id)?;
    if principal_kind != "user" || !req.authorized_on_sources || !req.authorized_on_destination {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DeclassificationAuthorityRequired,
            message: format!(
                "la déclassification exige un principal humain autorisé sur sources et destination (principal '{}' de type '{principal_kind}')",
                req.decided_by_principal_id
            ),
        });
    }

    if req.before_policy.trim().is_empty()
        || req.after_policy.trim().is_empty()
        || req.valid_until_ms.as_i64() <= now_ms.as_i64()
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DataPolicyConflict),
            message:
                "politiques avant/après et valid_until_ms futur obligatoires pour déclassifier"
                    .to_owned(),
        });
    }

    let decision_id = config.id_generator.new_uuid();
    let payload = json!({
        "sources": req.sources,
        "before_policy": req.before_policy,
        "after_policy": req.after_policy,
        "transformation": req.transformation,
        "destination": req.destination,
        "content_digest": req.content_digest.as_prefixed_str(),
        "scope": req.scope,
        "valid_until_ms": req.valid_until_ms.as_i64(),
        "verdict": req.verdict.as_str(),
    });

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "RecordDeclassificationDecision",
            aggregate_type: "domain_decision",
            aggregate_id: decision_id,
            project_id: req.project_id,
            new_revision: Revision::new(1),
            event_type: "DeclassificationDecisionRecorded",
            event_payload: payload.clone(),
            sensitivity: Sensitivity::Restricted,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("decision:{decision_id}")),
        },
    )?;

    tx.execute(
        "INSERT INTO domain_decisions(
            decision_id, decision_kind, project_id, subject_kind, subject_id,
            verdict, owner_epoch, reviewed_revision, evidence_bundle_id,
            reason, payload_json, decided_by_principal_id, command_receipt_id, created_at_ms
         ) VALUES(?1, 'declassification', ?2, ?3, ?4, ?5, NULL, ?6, NULL, ?7, ?8, ?9, ?10, ?11)",
        params![
            decision_id.to_string(),
            req.project_id.map(|id| id.to_string()),
            req.subject_kind,
            req.subject_id,
            req.verdict.as_str(),
            i64::try_from(req.reviewed_revision.as_u64()).unwrap_or(i64::MAX),
            req.reason,
            serde_json::to_string(&payload)?,
            req.decided_by_principal_id,
            committed.receipt.receipt_id.to_string(),
            now_ms.as_i64(),
        ],
    )?;

    let decision = read_decision_conn(tx, decision_id)?;
    Ok(DomainDecisionResult {
        receipt: committed.receipt,
        decision,
        resulting_subject_state: None,
        replayed: false,
        extra_event_cursors: Vec::new(),
    })
}

fn find_unresolved_goal_action_tx(
    tx: &Transaction<'_>,
    goal_id: GoalId,
) -> Result<Option<ActionId>, StoreError> {
    let unresolved: Option<String> = tx
        .query_row(
            "SELECT a.action_id
               FROM actions a
               JOIN workflow_runs r ON r.run_id = a.run_id
               JOIN missions m ON m.mission_id = r.mission_id
              WHERE m.goal_id = ?1 AND a.state = 'outcome_unknown'
              LIMIT 1",
            [goal_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    unresolved
        .map(|s| s.parse().map_err(Into::into))
        .transpose()
}

fn goal_is_quiescent_tx(tx: &Transaction<'_>, goal_id: GoalId) -> Result<bool, StoreError> {
    let active_mission: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM missions
             WHERE goal_id = ?1
               AND state NOT IN ('succeeded', 'failed', 'cancelled')
         )",
        [goal_id.to_string()],
        |r| r.get(0),
    )?;
    if active_mission {
        return Ok(false);
    }
    let active_run: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1
              FROM workflow_runs r
              JOIN missions m ON m.mission_id = r.mission_id
             WHERE m.goal_id = ?1
               AND r.state NOT IN ('succeeded', 'failed', 'cancelled')
         )",
        [goal_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(!active_run)
}

fn mission_is_quiescent_tx(
    tx: &Transaction<'_>,
    mission_id: MissionId,
) -> Result<bool, StoreError> {
    let active_run: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM workflow_runs
             WHERE mission_id = ?1
               AND state NOT IN ('succeeded', 'failed', 'cancelled')
         )",
        [mission_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(!active_run)
}

fn find_unresolved_mission_action_tx(
    tx: &Transaction<'_>,
    mission_id: MissionId,
) -> Result<Option<ActionId>, StoreError> {
    let unresolved: Option<String> = tx
        .query_row(
            "SELECT a.action_id
               FROM actions a
               JOIN workflow_runs r ON r.run_id = a.run_id
              WHERE r.mission_id = ?1 AND a.state = 'outcome_unknown'
              LIMIT 1",
            [mission_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    unresolved
        .map(|s| s.parse().map_err(Into::into))
        .transpose()
}

fn goal_has_forbidden_run_tx(tx: &Transaction<'_>, goal_id: GoalId) -> Result<bool, StoreError> {
    tx.query_row(
        "SELECT EXISTS(
            SELECT 1
              FROM automation_runs ar
              JOIN workflow_runs wr ON wr.run_id = ar.run_id
              JOIN missions m ON m.mission_id = wr.mission_id
             WHERE m.goal_id = ?1
               AND ar.model_policy = 'forbidden'
               AND wr.state NOT IN ('succeeded', 'failed', 'cancelled')
         )",
        [goal_id.to_string()],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

fn mission_has_any_forbidden_run_tx(
    tx: &Transaction<'_>,
    mission_id: MissionId,
) -> Result<bool, StoreError> {
    tx.query_row(
        "SELECT EXISTS(
            SELECT 1
              FROM automation_runs ar
              JOIN workflow_runs wr ON wr.run_id = ar.run_id
             WHERE wr.mission_id = ?1
               AND ar.model_policy = 'forbidden'
               AND wr.state NOT IN ('succeeded', 'failed', 'cancelled')
         )",
        [mission_id.to_string()],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

fn read_decision_conn(
    conn: &Connection,
    decision_id: Uuid,
) -> Result<DomainDecisionRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT decision_id, decision_kind, project_id, subject_kind, subject_id,
                    verdict, owner_epoch, reviewed_revision, evidence_bundle_id,
                    reason, payload_json, decided_by_principal_id, command_receipt_id, created_at_ms
               FROM domain_decisions
              WHERE decision_id = ?1",
            [decision_id.to_string()],
            map_decision_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::NotFound(format!(
            "décision {decision_id} introuvable"
        ))),
    }
}

fn list_decisions_conn(
    conn: &Connection,
    query: &ListDecisionsQuery,
) -> Result<DomainDecisionPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let proj = query.project_id.map(|id| id.to_string());
    let kind = query.decision_kind.map(DomainDecisionKind::as_str);

    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM domain_decisions
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR decision_kind = ?2)
            AND (?3 IS NULL OR subject_kind = ?3)
            AND (?4 IS NULL OR subject_id = ?4)
            AND (?5 IS NULL OR verdict = ?5)",
        params![
            proj,
            kind,
            query.subject_kind,
            query.subject_id,
            query.verdict
        ],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT decision_id, decision_kind, project_id, subject_kind, subject_id,
                verdict, owner_epoch, reviewed_revision, evidence_bundle_id,
                reason, payload_json, decided_by_principal_id, command_receipt_id, created_at_ms
           FROM domain_decisions
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR decision_kind = ?2)
            AND (?3 IS NULL OR subject_kind = ?3)
            AND (?4 IS NULL OR subject_id = ?4)
            AND (?5 IS NULL OR verdict = ?5)
          ORDER BY created_at_ms DESC, decision_id ASC
          LIMIT ?6 OFFSET ?7",
    )?;
    let items = stmt
        .query_map(
            params![
                proj,
                kind,
                query.subject_kind,
                query.subject_id,
                query.verdict,
                limit,
                offset
            ],
            map_decision_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let next_offset = compute_next_offset(offset, items.len(), total);
    Ok(DomainDecisionPage {
        items,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn map_decision_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<DomainDecisionRecord, StoreError>> {
    let id_str: String = row.get(0)?;
    let kind_str: String = row.get(1)?;
    let proj_opt: Option<String> = row.get(2)?;
    let subject_kind: String = row.get(3)?;
    let subject_id: String = row.get(4)?;
    let verdict: String = row.get(5)?;
    let owner_epoch: Option<i64> = row.get(6)?;
    let reviewed_rev: i64 = row.get(7)?;
    let evidence_bundle_id: Option<String> = row.get(8)?;
    let reason: String = row.get(9)?;
    let payload_str: String = row.get(10)?;
    let decided_by: String = row.get(11)?;
    let receipt_str: String = row.get(12)?;
    let created: i64 = row.get(13)?;

    Ok((|| -> Result<DomainDecisionRecord, StoreError> {
        Ok(DomainDecisionRecord {
            decision_id: parse_uuid(&id_str)?,
            decision_kind: DomainDecisionKind::parse(&kind_str)?,
            project_id: proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?,
            subject_kind,
            subject_id,
            verdict,
            owner_epoch: owner_epoch.map(|e| u64::try_from(e).unwrap_or(0)),
            reviewed_revision: Revision::new(u64::try_from(reviewed_rev).unwrap_or(0)),
            evidence_bundle_id,
            reason,
            payload_json: serde_json::from_str(&payload_str)?,
            decided_by_principal_id: decided_by,
            command_receipt_id: receipt_str.parse()?,
            created_at_ms: TimestampMs::new(created),
        })
    })())
}

// ============================================================================
// FUN-011 : Délégation directe N+2 via CreateAgent F004
// ============================================================================

/// Coordonnées validées d'une délégation directe F004 via `CreateAgent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectDelegationCoordinates {
    /// Décision humaine explicite, distincte du chemin de leader avec preuve.
    pub operator_decision: bool,
    /// Niveau hiérarchique cible (`"N"` ou `"N+1"` ou `"N+2"` — contrôlé par la règle pure).
    pub level: String,
    /// Parent organisationnel direct résolu en `AgentId`.
    pub organization_parent_id: AgentId,
    /// Mission cible de l'affectation directe.
    pub mission_id: MissionId,
    /// Agent propriétaire effectif unique de la mission.
    pub owner_agent_id: AgentId,
    /// Référence de portée métier explicite.
    pub scope_ref: String,
    /// Référence du binding rôle/compétence.
    pub role_binding_ref: String,
    /// Objectif borné et partageable de l'agent délégué.
    pub objective: String,
    /// Identifiant du bundle de preuves justifiant la délégation.
    pub evidence_bundle_id: Option<String>,
    /// Révision attendue obligatoire de la mission cible.
    pub mission_revision: Revision,
    /// Révision optionnelle de portée.
    pub scope_revision: Option<Revision>,
}

/// Instantané d'un agent utilisé par la validation hiérarchique injectée.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HierarchyAgentSnapshot {
    /// Identifiant de l'agent.
    pub agent_id: AgentId,
    /// Niveau hiérarchique persisté (`N`, `N+1`, `N+2`).
    pub level: String,
    /// État courant dans `agents.state`.
    pub state: String,
    /// Révision persistée dans `agents.revision`.
    pub revision: Revision,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Parent organisationnel direct éventuel.
    pub organization_parent_id: Option<AgentId>,
}

/// Instantané du bundle de preuves examiné pendant la transaction de délégation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectDelegationEvidenceSnapshot {
    /// Identifiant brut du bundle demandé.
    pub evidence_id: String,
    /// Nature persistée (`observation`, `claim`, `judgment`).
    pub kind: String,
    /// Vrai si le bundle existe et reste disponible (`availability = 'available'`).
    pub available: bool,
    /// Projet de rattachement du bundle lorsqu'il est connu.
    pub project_id: Option<ProjectId>,
    /// Mission de rattachement éventuelle du bundle.
    pub mission_id: Option<MissionId>,
    /// Empreinte attendue / référencée par le bundle.
    pub expected_digest: Option<Sha256Digest>,
    /// Empreinte réelle de l'objet CAS associé vérifiée sur disque.
    pub observed_digest: Option<Sha256Digest>,
}

/// Snapshot transactionnel fourni par [`UnleashStore::create_agent_direct_delegation`]
/// au vérificateur hiérarchique pur (`unleash-harness`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectDelegationSnapshot {
    /// Provenance humaine explicite authentifiée avant toute mutation.
    pub operator_decision: bool,
    /// Autorité appelante vérifiée.
    pub caller: CallerAuthority,
    /// Agent correspondant à l'appelant lorsque `caller.role == CallerRole::Agent`.
    pub caller_agent: Option<HierarchyAgentSnapshot>,
    /// Nouvel agent demandé (`aggregate_id`).
    pub target_agent_id: AgentId,
    /// Projet cible de l'enveloppe.
    pub target_project_id: ProjectId,
    /// Niveau demandé (`"N"`, `"N+1"`, etc.).
    pub requested_level: String,
    /// Identifiant de mission cible.
    pub mission_id: MissionId,
    /// État courant de la mission.
    pub mission_state: String,
    /// Projet de la mission.
    pub mission_project_id: ProjectId,
    /// Type de propriétaire (`user` ou `agent`).
    pub mission_owner_kind: String,
    /// Propriétaire humain éventuel de la mission.
    pub mission_owner_user_id: Option<String>,
    /// Propriétaire agent éventuel de la mission.
    pub mission_owner_agent_id: Option<AgentId>,
    /// Leader agent éventuel de la mission.
    pub mission_leader_agent_id: Option<AgentId>,
    /// Owner agent retenu par une délégation antérieure sur la mission.
    pub prior_delegated_owner_agent_id: Option<AgentId>,
    /// Époque d'affectation courante de la mission.
    pub mission_owner_epoch: u64,
    /// Révision courante persistée de la mission.
    pub mission_revision: Revision,
    /// Révision de mission attendue par le client.
    pub requested_mission_revision: Revision,
    /// Référence du binding de rôle demandé.
    pub role_binding_ref: String,
    /// Référence de portée demandée.
    pub scope_ref: String,
    /// Chaîne des ancêtres de bas en haut en partant de `organization_parent_id`.
    pub ancestor_chain: Vec<HierarchyAgentSnapshot>,
    /// Enregistrement du propriétaire proposé.
    pub proposed_owner: Option<HierarchyAgentSnapshot>,
    /// Métadonnées de disponibilité, portée et empreinte CAS réelle du bundle de preuves.
    pub evidence: Option<DirectDelegationEvidenceSnapshot>,
    /// Vrai si la mission a un run actif sous politique `forbidden`.
    pub model_calls_forbidden: bool,
    /// Vrai si la chaîne de décision associée est `stalled`.
    pub chain_stalled: bool,
    /// Nombre courant de tours sans progression sur la chaîne de mission.
    pub chain_consecutive_turns: u32,
    /// Plafond configuré de tours sans progression.
    pub chain_max_no_progress_turns: u32,
    /// Objectif partageable demandé.
    pub objective: String,
    /// Révision attendue de l'enveloppe (`expected_revision`).
    pub envelope_expected_revision: Revision,
}

/// Indique si le payload JSON de `CreateAgent` suit la forme F004 de délégation directe
/// (et non la forme 4 champs liée à une tâche workflow).
#[must_use]
pub fn looks_like_direct_delegation_payload(payload: &serde_json::Map<String, Value>) -> bool {
    !payload.contains_key("task_id")
        && (payload.contains_key("level")
            || payload.contains_key("objective")
            || payload.contains_key("organization_parent_id")
            || payload.contains_key("owner_agent_id")
            || payload.contains_key("role_binding_ref")
            || payload.contains_key("scope_ref")
            || payload.contains_key("evidence_bundle_id"))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDirectDelegationPayload {
    #[serde(default)]
    mode: Option<OperatorDelegationMode>,
    level: String,
    organization_parent_id: String,
    mission_id: MissionId,
    owner_agent_id: String,
    scope_ref: String,
    role_binding_ref: String,
    objective: String,
    #[serde(default)]
    evidence_bundle_id: Option<String>,
    mission_revision: Revision,
    #[serde(default)]
    scope_revision: Option<Revision>,
}

#[derive(Debug, Deserialize)]
enum OperatorDelegationMode {
    #[serde(rename = "operator_delegation")]
    Human,
}

fn parse_agent_ref_or_uuid(field: &str, raw: &str) -> Result<AgentId, StoreError> {
    let trimmed = raw.trim().strip_prefix("agent:").unwrap_or(raw.trim());
    trimmed
        .parse::<AgentId>()
        .map_err(|_| StoreError::InvalidArgument {
            reason: None,
            message: format!(
                "{field} doit être un identifiant d'agent valide (UUID ou agent:<UUID>)"
            ),
        })
}

/// Décode strictement le payload F004 d'une commande `CreateAgent` en délégation directe.
///
/// # Errors
/// Retourne [`StoreError::InvalidArgument`] si un champ requis manque, si un champ inconnu
/// est présent (`deny_unknown_fields`) ou si un identifiant est invalide.
pub fn parse_direct_delegation_payload(
    payload: &serde_json::Map<String, Value>,
) -> Result<DirectDelegationCoordinates, StoreError> {
    let raw: RawDirectDelegationPayload = serde_json::from_value(Value::Object(payload.clone()))
        .map_err(|err| StoreError::InvalidArgument {
            reason: None,
            message: format!("payload CreateAgent de délégation directe invalide : {err}"),
        })?;
    let operator_decision = raw.mode.is_some();
    if payload.contains_key("mode") != operator_decision
        || (operator_decision && payload.contains_key("evidence_bundle_id"))
        || operator_decision == raw.evidence_bundle_id.is_some()
        || !matches!(raw.level.as_str(), "N" | "N+1" | "N+2")
        || raw.scope_ref.trim().is_empty()
        || raw.role_binding_ref.trim().is_empty()
        || raw.objective.trim().is_empty()
        || raw.objective.len() > 8192
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "CreateAgent exige un niveau, un mandat et une provenance fermée : opérateur ou preuve de leader".into(),
        });
    }
    Ok(DirectDelegationCoordinates {
        operator_decision,
        level: raw.level,
        organization_parent_id: parse_agent_ref_or_uuid(
            "organization_parent_id",
            &raw.organization_parent_id,
        )?,
        mission_id: raw.mission_id,
        owner_agent_id: parse_agent_ref_or_uuid("owner_agent_id", &raw.owner_agent_id)?,
        scope_ref: raw.scope_ref,
        role_binding_ref: raw.role_binding_ref,
        objective: raw.objective,
        evidence_bundle_id: raw.evidence_bundle_id,
        mission_revision: raw.mission_revision,
        scope_revision: raw.scope_revision,
    })
}

impl UnleashStore {
    /// Résout côté serveur l'autorité réelle (`HumanOperator` ou `Agent`) d'une session
    /// appelant `CreateAgent` ou `AssignTask`, en échouant fermé sur tout principal
    /// agent/worker/probe non enregistré, inactif ou retiré.
    ///
    /// # Errors
    /// Retourne [`StoreError::CapabilityDenied`] si l'appelant s'annonce comme agent/worker/probe
    /// sans mandat actif valide.
    pub fn resolve_create_agent_caller(
        &self,
        actor_id: &ActorId,
        actor_ref: &str,
    ) -> Result<CallerAuthority, StoreError> {
        let aid_owned = actor_id.clone();
        let aref = actor_ref.to_owned();
        self.read_snapshot(move |conn, _| {
            let row: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT principal_id, principal_kind, state
                       FROM principals
                      WHERE principal_id = ?1 OR actor_id = ?2
                      LIMIT 1",
                    params![aref, aid_owned.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;

            if let Some((principal_id, kind, state)) = row {
                if state != "active" {
                    return Err(StoreError::CapabilityDenied {
                        reason: ReasonCode::OperationNotAuthorized,
                        message: format!("principal appelant '{principal_id}' inactif ({state})"),
                    });
                }
                return match kind.as_str() {
                    "agent" => {
                        let agent_raw = principal_id
                            .strip_prefix("agent:")
                            .unwrap_or(aid_owned.as_str());
                        let agent_id = agent_raw.parse::<AgentId>().map_err(|_| {
                            StoreError::CapabilityDenied {
                                reason: ReasonCode::OperationNotAuthorized,
                                message: "identifiant d'agent appelant invalide".to_owned(),
                            }
                        })?;
                        let agent =
                            read_hierarchy_agent_optional_tx(conn, agent_id)?.ok_or_else(|| {
                                StoreError::CapabilityDenied {
                                    reason: ReasonCode::OperationNotAuthorized,
                                    message: format!("agent appelant {agent_id} introuvable"),
                                }
                            })?;
                        if agent.state == "retired" {
                            return Err(StoreError::CapabilityDenied {
                                reason: ReasonCode::OperationNotAuthorized,
                                message: format!("agent appelant {agent_id} retiré"),
                            });
                        }
                        Ok(CallerAuthority {
                            actor_id: aid_owned,
                            role: CallerRole::Agent,
                        })
                    }
                    "user" => Ok(CallerAuthority {
                        actor_id: aid_owned,
                        role: CallerRole::HumanOperator,
                    }),
                    other => Err(StoreError::CapabilityDenied {
                        reason: ReasonCode::OperationNotAuthorized,
                        message: format!("type de principal '{other}' non autorisé"),
                    }),
                };
            }

            if aref.starts_with("agent:")
                || aid_owned.as_str().starts_with("agent:")
                || aref.starts_with("worker:")
                || aref.starts_with("probe:")
            {
                return Err(StoreError::CapabilityDenied {
                    reason: ReasonCode::OperationNotAuthorized,
                    message: format!("principal '{aref}' non enregistré pour CreateAgent"),
                });
            }

            Ok(CallerAuthority {
                actor_id: aid_owned,
                role: CallerRole::HumanOperator,
            })
        })
    }

    /// Crée atomiquement un agent dormant (`N` ou `N+1`), sa session primaire ouverte,
    /// son affectation de mission et la décision causale associée par délégation directe (`FUN-011`).
    ///
    /// Le callback `validate` permet à `unleash-daemon` d'exécuter les règles pures
    /// `orchestration::hierarchy::check` et `orchestration::decision::reduce` sous le writer
    /// avant toute écriture durable.
    ///
    /// # Errors
    /// Refuse toute violation hiérarchique (cycle, 4e niveau, double owner effectif),
    /// tout conflit de révision, toute preuve indisponible ou étrangère, ou toute
    /// autorité insuffisante sans muter l'arbre ni les révisions.
    pub fn create_agent_direct_delegation<F>(
        &self,
        mut envelope: CommandEnvelope,
        caller: CallerAuthority,
        coords: DirectDelegationCoordinates,
        validate: F,
    ) -> Result<CommitOutcome, StoreError>
    where
        F: FnOnce(&DirectDelegationSnapshot) -> Result<(), StoreError> + Send + 'static,
    {
        validate_direct_coords(&envelope, &coords)?;
        envelope
            .actor_ref
            .get_or_insert_with(|| caller.actor_id.to_string());
        let command_digest = compute_command_digest_v2(&envelope)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_create_agent_direct_delegation(
                tx,
                &config,
                now_ms,
                &envelope,
                &caller,
                &coords,
                command_digest,
                validate,
            )
        })
    }
}

fn validate_direct_coords(
    envelope: &CommandEnvelope,
    coords: &DirectDelegationCoordinates,
) -> Result<(), StoreError> {
    if envelope.command_type != "CreateAgent"
        || envelope.aggregate_id.is_nil()
        || envelope.project_id.is_none()
        || coords.mission_id.as_uuid().is_nil()
        || coords.organization_parent_id.as_uuid().is_nil()
        || coords.owner_agent_id.as_uuid().is_nil()
        || coords.level.trim().is_empty()
        || coords.scope_ref.trim().is_empty()
        || coords.role_binding_ref.trim().is_empty()
        || coords.objective.trim().is_empty()
        || (!coords.operator_decision
            && coords
                .evidence_bundle_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty()))
        || (coords.operator_decision && coords.evidence_bundle_id.is_some())
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message:
                "CreateAgent en délégation directe exige des coordonnées complètes et non vides"
                    .to_owned(),
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Transaction atomique CreateAgent délégation directe N+2 : rejeu, autorité, hiérarchie, session et décision"
)]
fn tx_create_agent_direct_delegation<F>(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    envelope: &CommandEnvelope,
    caller: &CallerAuthority,
    coords: &DirectDelegationCoordinates,
    command_digest: Sha256Digest,
    validate: F,
) -> Result<CommitOutcome, StoreError>
where
    F: FnOnce(&DirectDelegationSnapshot) -> Result<(), StoreError>,
{
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &caller.actor_id,
        envelope.command_id,
        envelope.authority_generation,
        command_digest,
    )? {
        return Ok(CommitOutcome::IdempotentReplay(receipt));
    }

    let daemon = read_daemon_state_tx(tx)?;
    if daemon.mode != DaemonMode::Ready {
        return Err(StoreError::RecoveryInProgress(
            "délégation directe CreateAgent requiert un daemon ready".to_owned(),
        ));
    }

    let project_id = envelope
        .project_id
        .ok_or_else(|| StoreError::InvalidArgument {
            reason: None,
            message: "CreateAgent exige un project_id non nul".to_owned(),
        })?;
    let target_agent_id = AgentId::from_uuid(envelope.aggregate_id);

    let existing_agent_rev: Option<i64> = tx
        .query_row(
            "SELECT revision FROM agents WHERE agent_id = ?1",
            [target_agent_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    if existing_agent_rev.is_some() || envelope.expected_revision != Revision::INITIAL {
        let cur_rev = existing_agent_rev
            .map(u64::try_from)
            .transpose()
            .map_err(|_| StoreError::InvariantViolation("révision agent négative".to_owned()))?
            .unwrap_or(0);
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(cur_rev),
            expected_revision: envelope.expected_revision,
            command_id: Some(envelope.command_id),
        });
    }

    let (caller_principal_id, caller_agent) = resolve_delegation_caller_tx(tx, caller)?;
    if coords.operator_decision
        && (caller.role != CallerRole::HumanOperator || caller_agent.is_some())
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: "Une décision operator_delegation exige un opérateur humain authentifié"
                .into(),
        });
    }
    let mission = read_mission_conn(tx, coords.mission_id)?;
    if matches!(mission.state.as_str(), "succeeded" | "failed" | "cancelled") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "mission {} terminale ({})",
                coords.mission_id, mission.state
            ),
        });
    }
    if mission.project_id != project_id {
        return Err(StoreError::NotFound(format!(
            "mission {} introuvable dans le projet {project_id}",
            coords.mission_id
        )));
    }
    let project_active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1 AND state = 'active')",
        [project_id.to_string()],
        |r| r.get(0),
    )?;
    if !project_active {
        return Err(StoreError::NotFound(format!(
            "projet actif {project_id} introuvable"
        )));
    }

    if mission.revision != coords.mission_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: mission.revision,
            expected_revision: coords.mission_revision,
            command_id: Some(envelope.command_id),
        });
    }

    // Contrôle immédiat d'auto-cycle avant toute résolution SQL du parent inexistant.
    if coords.organization_parent_id == target_agent_id {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DependencyCycle),
            message: format!("auto-cycle organisationnel interdit sur {target_agent_id}"),
        });
    }

    let ancestor_chain =
        load_ancestor_chain_tx(tx, coords.organization_parent_id, target_agent_id)?;
    let proposed_owner = read_hierarchy_agent_optional_tx(tx, coords.owner_agent_id)?;
    let prior_delegated_owner_agent_id =
        read_prior_delegated_mission_owner_tx(tx, coords.mission_id)?;
    let mission_owner_epoch = read_mission_owner_epoch_conn(tx, coords.mission_id)?;
    let role_binding_ref =
        resolve_delegation_role_binding_tx(tx, project_id, &coords.role_binding_ref)?;
    delegation_scope::validate(tx, config, project_id, coords)?;

    agent_bootstrap::validate_role_document_level(
        tx,
        config,
        &role_binding_ref,
        project_id,
        &coords.level,
    )?;
    let evidence = coords
        .evidence_bundle_id
        .as_deref()
        .map(|id| load_delegation_evidence_tx(tx, config, id))
        .transpose()?;
    if let Some(evidence) = &evidence
        && (evidence.project_id != Some(project_id)
            || evidence
                .mission_id
                .is_some_and(|ev_mid| ev_mid != coords.mission_id))
    {
        return Err(StoreError::NotFound(
            "evidence bundle introuvable dans le périmètre de cette mission".to_owned(),
        ));
    }

    let model_calls_forbidden = mission_has_forbidden_active_run_tx(tx, coords.mission_id)?;
    let max_turns = read_max_no_progress_turns_conn(tx, Some(project_id))?;
    let chain = read_decision_chain_conn(
        tx,
        "mission",
        &coords.mission_id.to_string(),
        MANAGER_DECISION_CATEGORY,
    )?;

    let snapshot = DirectDelegationSnapshot {
        operator_decision: coords.operator_decision,
        caller: caller.clone(),
        caller_agent: caller_agent.clone(),
        target_agent_id,
        target_project_id: project_id,
        requested_level: coords.level.clone(),
        mission_id: coords.mission_id,
        mission_state: mission.state.clone(),
        mission_project_id: mission.project_id,
        mission_owner_kind: mission.owner_kind.clone(),
        mission_owner_user_id: mission.owner_user_id.clone(),
        mission_owner_agent_id: mission.owner_agent_id,
        mission_leader_agent_id: mission.leader_agent_id,
        prior_delegated_owner_agent_id,
        mission_owner_epoch,
        mission_revision: mission.revision,
        requested_mission_revision: coords.mission_revision,
        role_binding_ref: role_binding_ref.clone(),
        scope_ref: coords.scope_ref.clone(),
        ancestor_chain: ancestor_chain.clone(),
        proposed_owner: proposed_owner.clone(),
        evidence: evidence.clone(),
        model_calls_forbidden,
        chain_stalled: chain.as_ref().is_some_and(|c| c.state == "stalled"),
        chain_consecutive_turns: chain.as_ref().map_or(0, |c| c.consecutive_turns),
        chain_max_no_progress_turns: max_turns,
        objective: coords.objective.clone(),
        envelope_expected_revision: envelope.expected_revision,
    };

    // Validation injectée (unleash-harness::orchestration::{hierarchy::check, decision::reduce})
    // puis contrôles structurels Store (défense en profondeur si appelé hors daemon).
    validate(&snapshot).map_err(|err| attach_command_id(err, envelope.command_id))?;
    enforce_direct_delegation_baseline(&snapshot)?;

    ensure_scope_not_frozen_tx(tx, Some(project_id), Some(&coords.scope_ref), None)?;
    ensure_subject_not_blocked_tx(
        tx,
        SubjectKind::Actor,
        caller.actor_id.as_str(),
        Some(project_id),
    )?;
    if let Some(caller_ag) = &caller_agent {
        ensure_subject_not_blocked_tx(
            tx,
            SubjectKind::Agent,
            &caller_ag.agent_id.to_string(),
            Some(project_id),
        )?;
    }
    ensure_subject_not_blocked_tx(
        tx,
        SubjectKind::Agent,
        &coords.owner_agent_id.to_string(),
        Some(project_id),
    )?;
    ensure_subject_not_blocked_tx(
        tx,
        SubjectKind::Agent,
        &coords.organization_parent_id.to_string(),
        Some(project_id),
    )?;

    let target_level = parse_agent_level_str(&coords.level)?;
    let creator_agent_id = caller_agent.as_ref().map(|a| a.agent_id);
    let session_id = insert_agent_and_session(
        tx,
        config,
        now_ms,
        &NewAgent {
            agent_id: target_agent_id,
            level: target_level,
            organization_parent_id: Some(coords.organization_parent_id),
            created_by_agent_id: creator_agent_id,
            project_id: Some(project_id),
            state: AgentState::Dormant,
        },
    )?;

    let assignment_id = config.id_generator.new_uuid();
    let scope_rev = coords.scope_revision.unwrap_or(Revision::INITIAL);
    let next_epoch = tx
        .query_row(
            "SELECT COALESCE(MAX(assignment_epoch), 0) FROM mission_assignments WHERE mission_id = ?1",
            [coords.mission_id.to_string()],
            |r| r.get::<_, i64>(0),
        )?
        .max(1);
    tx.execute(
        "INSERT INTO mission_assignments(
            assignment_id, mission_id, agent_id, role_version_id,
            scope_id, scope_revision, assignment_epoch, state, revision
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', 1)",
        params![
            assignment_id.to_string(),
            coords.mission_id.to_string(),
            target_agent_id.to_string(),
            role_binding_ref,
            coords.scope_ref,
            i64::try_from(scope_rev.as_u64()).unwrap_or(i64::MAX),
            next_epoch,
        ],
    )?;

    let new_agent_principal = format!("agent:{target_agent_id}");
    tx.execute(
        "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES(?1, 'agent', ?1, 'active', ?2)",
        params![new_agent_principal, now_ms.as_i64()],
    )?;

    let event_payload = json!({
        "agent_id": target_agent_id,
        "session_id": session_id,
        "assignment_id": assignment_id,
        "assignment_epoch": next_epoch,
        "level": target_level.to_string(),
        "organization_parent_id": coords.organization_parent_id,
        "created_by_agent_id": creator_agent_id,
        "mission_id": coords.mission_id,
        "owner_agent_id": coords.owner_agent_id,
        "role_binding_ref": role_binding_ref,
        "scope_ref": coords.scope_ref,
        "scope_revision": scope_rev,
        "objective": coords.objective,
        "evidence_bundle_id": coords.evidence_bundle_id,
        "decision_source": if coords.operator_decision { "human_operator" } else { "leader_evidence" },
        "state": "dormant",
    });

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &caller.actor_id,
            command_id: envelope.command_id,
            request_id: envelope.request_id,
            authority_generation: envelope.authority_generation,
            command_type: "CreateAgent",
            aggregate_type: "agent",
            aggregate_id: target_agent_id.as_uuid(),
            project_id: Some(project_id),
            new_revision: Revision::new(1),
            event_type: "AgentCreated",
            event_payload: event_payload.clone(),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("mission-assignment:{assignment_id}")),
        },
    )?;

    let decision_id = config.id_generator.new_uuid();
    tx.execute(
        "INSERT INTO domain_decisions(
            decision_id, decision_kind, project_id, subject_kind, subject_id,
            verdict, owner_epoch, reviewed_revision, evidence_bundle_id,
            reason, payload_json, decided_by_principal_id, command_receipt_id, created_at_ms
         ) VALUES(?1, 'mission_decision', ?2, 'mission', ?3, 'delegate_agent', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            decision_id.to_string(),
            project_id.to_string(),
            coords.mission_id.to_string(),
            next_epoch,
            i64::try_from(mission.revision.as_u64()).unwrap_or(i64::MAX),
            coords.evidence_bundle_id,
            coords.objective,
            serde_json::to_string(&event_payload)?,
            caller_principal_id,
            committed.receipt.receipt_id.to_string(),
            now_ms.as_i64(),
        ],
    )?;

    Ok(CommitOutcome::Committed(committed.receipt))
}

fn attach_command_id(err: StoreError, command_id: CommandId) -> StoreError {
    match err {
        StoreError::RevisionConflict {
            current_revision,
            expected_revision,
            command_id: None,
        } => StoreError::RevisionConflict {
            current_revision,
            expected_revision,
            command_id: Some(command_id),
        },
        other => other,
    }
}

fn resolve_delegation_caller_tx(
    tx: &Transaction<'_>,
    caller: &CallerAuthority,
) -> Result<(String, Option<HierarchyAgentSnapshot>), StoreError> {
    if caller.role == CallerRole::Agent {
        let row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT principal_id, principal_kind, state
                   FROM principals
                  WHERE principal_id = ?1 OR actor_id = ?1
                  LIMIT 1",
                [caller.actor_id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((principal_id, kind, state)) = row else {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: "principal agent appelant non enregistré".to_owned(),
            });
        };
        if kind != "agent" || state != "active" {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: format!(
                    "principal appelant '{principal_id}' non habilité ({kind}/{state})"
                ),
            });
        }
        let agent_raw = principal_id
            .strip_prefix("agent:")
            .unwrap_or(caller.actor_id.as_str());
        let agent_id = agent_raw
            .parse::<AgentId>()
            .map_err(|_| StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: "identifiant d'agent appelant invalide".to_owned(),
            })?;
        let agent = read_hierarchy_agent_optional_tx(tx, agent_id)?.ok_or_else(|| {
            StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: format!("agent appelant {agent_id} introuvable"),
            }
        })?;
        return Ok((principal_id, Some(agent)));
    }
    if !caller.role.is_human_decision_maker() {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: format!(
                "rôle '{}' non autorisé à déléguer un agent",
                caller.role.as_str()
            ),
        });
    }
    let principal_id = lookup_or_register_human_principal_tx(tx, caller.actor_id.as_str())?;
    Ok((principal_id, None))
}

fn lookup_or_register_human_principal_tx(
    tx: &Transaction<'_>,
    actor: &str,
) -> Result<String, StoreError> {
    let existing: Option<(String, String, String)> = tx
        .query_row(
            "SELECT principal_id, principal_kind, state
               FROM principals
              WHERE principal_id = ?1 OR actor_id = ?1
              LIMIT 1",
            [actor],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((principal_id, kind, state)) = existing {
        if kind != "user" {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: "Le principal authentifié ne correspond pas à un opérateur humain".into(),
            });
        }
        if state != "active" {
            return Err(StoreError::Unauthorized(format!(
                "principal '{principal_id}' inactif"
            )));
        }
        return Ok(principal_id);
    }
    let daemon = read_daemon_state_tx(tx)?;
    tx.execute(
        "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES(?1, 'user', ?1, 'active', ?2)",
        params![actor, daemon.started_at_ms.as_i64()],
    )?;
    Ok(actor.to_owned())
}

pub(crate) fn read_hierarchy_agent_optional_tx(
    conn: &Connection,
    agent_id: AgentId,
) -> Result<Option<HierarchyAgentSnapshot>, StoreError> {
    let row: Option<(String, String, i64, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT level, state, revision, project_id, organization_parent_id
               FROM agents
              WHERE agent_id = ?1",
            [agent_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    row.map(|(level, state, rev_i64, proj_opt, parent_opt)| {
        let rev_u64 = u64::try_from(rev_i64)
            .map_err(|_| StoreError::InvariantViolation("révision agent négative".to_owned()))?;
        Ok(HierarchyAgentSnapshot {
            agent_id,
            level,
            state,
            revision: Revision::new(rev_u64),
            project_id: proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?,
            organization_parent_id: parent_opt.map(|s| s.parse::<AgentId>()).transpose()?,
        })
    })
    .transpose()
}

pub(crate) fn load_ancestor_chain_tx(
    conn: &Connection,
    start_parent_id: AgentId,
    subject_id: AgentId,
) -> Result<Vec<HierarchyAgentSnapshot>, StoreError> {
    let mut chain = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    visited.insert(subject_id);
    let mut cursor = Some(start_parent_id);
    while let Some(current_id) = cursor {
        if !visited.insert(current_id) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DependencyCycle),
                message: format!("cycle détecté dans la chaîne organisationnelle via {current_id}"),
            });
        }
        let Some(node) = read_hierarchy_agent_optional_tx(conn, current_id)? else {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("parent organisationnel {current_id} introuvable"),
            });
        };
        cursor = node.organization_parent_id;
        chain.push(node);
        if chain.len() > 16 {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "profondeur de chaîne hiérarchique excessive".to_owned(),
            });
        }
    }
    Ok(chain)
}

fn read_prior_delegated_mission_owner_tx(
    conn: &Connection,
    mission_id: MissionId,
) -> Result<Option<AgentId>, StoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload_json, '$.owner_agent_id')
               FROM domain_decisions
              WHERE decision_kind = 'mission_decision'
                AND subject_kind = 'mission'
                AND subject_id = ?1
                AND verdict = 'delegate_agent'
              ORDER BY created_at_ms ASC, decision_id ASC
              LIMIT 1",
            [mission_id.to_string()],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    raw.map(|s| s.parse::<AgentId>())
        .transpose()
        .map_err(Into::into)
}

pub(crate) fn project_owns_repository_tx(
    conn: &Connection,
    project_id: ProjectId,
    repo_id: &str,
) -> Result<bool, StoreError> {
    let repos_raw: Option<String> = conn
        .query_row(
            "SELECT repositories_json FROM projects WHERE project_id = ?1",
            [project_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(raw) = repos_raw
        && let Ok(repos) = unleash_protocol::from_json_str_strict::<Vec<Value>>(&raw)
        && repos
            .iter()
            .any(|item| item.get("repo_id").and_then(Value::as_str) == Some(repo_id))
    {
        return Ok(true);
    }
    Ok(false)
}

fn resolve_delegation_role_binding_tx(
    conn: &Connection,
    project_id: ProjectId,
    role_binding_ref: &str,
) -> Result<String, StoreError> {
    let reference = role_binding_ref.trim();
    let public_id = Uuid::parse_str(reference).ok();
    let mut statement = conn.prepare(
        "SELECT DISTINCT v.registry_version_id, v.scope_kind, v.scope_owner_key
           FROM registry_versions v
           JOIN object_records o ON o.object_hash=v.content_hash AND o.state='live'
           JOIN object_references r ON r.object_hash=o.object_hash AND r.state='live'
             AND r.owner_kind='registry_version' AND r.owner_id=v.registry_version_id
             AND r.source_field='content_hash'
          WHERE v.entry_kind='role' AND v.publication_state='published'
            AND ((v.scope_kind='global' AND v.scope_owner_key='global')
                 OR (v.scope_kind='project' AND v.scope_owner_key=?1)
                 OR v.scope_kind='repository')",
    )?;
    let rows = statement
        .query_map([project_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut resolved = None;
    for (id, scope_kind, scope_owner_key) in rows {
        let matches = id == reference
            || public_id.is_some_and(|uuid| {
                crate::registry_studio::deterministic_version_uuid(&id) == uuid
            });
        if !matches {
            continue;
        }
        if scope_kind == "repository"
            && !project_owns_repository_tx(conn, project_id, &scope_owner_key)?
        {
            continue;
        }
        if resolved.replace(id).is_some() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "Référence de rôle publiée ambiguë".into(),
            });
        }
    }
    resolved.ok_or_else(|| StoreError::ContractViolation {
        reason: Some(ReasonCode::ContractRejected),
        message: "Version de rôle publiée indisponible dans cette portée".into(),
    })
}

fn load_delegation_evidence_tx(
    conn: &Connection,
    config: &StoreConfig,
    evidence_id: &str,
) -> Result<DirectDelegationEvidenceSnapshot, StoreError> {
    struct RawEvidenceRow {
        kind: String,
        availability: String,
        proj_opt: Option<String>,
        miss_opt: Option<String>,
        obj_hash_opt: Option<String>,
        obj_state: String,
    }

    let row = conn
        .query_row(
            "SELECT e.kind,
                    e.availability,
                    COALESCE(mr.project_id, ma.project_id, a.project_id, o.project_id),
                    COALESCE(wr_e.mission_id, wr_a.mission_id),
                    e.object_hash,
                    o.state
               FROM evidence e
               LEFT JOIN actions a ON a.action_id = e.action_id
               LEFT JOIN workflow_runs wr_e ON wr_e.run_id = e.run_id
               LEFT JOIN missions mr ON mr.mission_id = wr_e.mission_id
               LEFT JOIN workflow_runs wr_a ON wr_a.run_id = a.run_id
               LEFT JOIN missions ma ON ma.mission_id = wr_a.mission_id
               JOIN object_records o ON o.object_hash = e.object_hash
              WHERE e.evidence_id = ?1",
            [evidence_id],
            |r| {
                Ok(RawEvidenceRow {
                    kind: r.get(0)?,
                    availability: r.get(1)?,
                    proj_opt: r.get(2)?,
                    miss_opt: r.get(3)?,
                    obj_hash_opt: r.get(4)?,
                    obj_state: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(raw) = row else {
        return Err(StoreError::NotFound(format!(
            "evidence bundle '{evidence_id}' introuvable"
        )));
    };
    if !matches!(raw.kind.as_str(), "observation" | "judgment") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: format!(
                "evidence '{evidence_id}' de nature '{}' insuffisante : observation ou judgment requis",
                raw.kind
            ),
        });
    }
    let expected_digest = raw
        .obj_hash_opt
        .map(|s| s.parse::<Sha256Digest>())
        .transpose()?;
    let (observed_digest, cas_ok) = if raw.availability == "available" && raw.obj_state == "live" {
        if let Some(digest) = expected_digest {
            match read_verified_object_bytes_conn(conn, config, digest) {
                Ok(bytes) => {
                    let computed = Sha256Digest::from_bytes(&bytes);
                    (Some(computed), computed == digest)
                }
                Err(_) => (None, false),
            }
        } else {
            (None, false)
        }
    } else {
        (None, false)
    };
    Ok(DirectDelegationEvidenceSnapshot {
        evidence_id: evidence_id.to_owned(),
        kind: raw.kind,
        available: raw.availability == "available" && raw.obj_state == "live" && cas_ok,
        project_id: raw.proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?,
        mission_id: raw.miss_opt.map(|s| s.parse::<MissionId>()).transpose()?,
        expected_digest,
        observed_digest,
    })
}

fn enforce_direct_delegation_provenance(snap: &DirectDelegationSnapshot) -> Result<(), StoreError> {
    if snap.operator_decision && snap.caller.role != CallerRole::HumanOperator {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: "Provenance humaine non authentifiée".into(),
        });
    }
    if let Some(evidence) = &snap.evidence {
        if !matches!(evidence.kind.as_str(), "observation" | "judgment") {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceUnavailable),
                message: format!(
                    "evidence bundle '{}' de type '{}' insuffisant",
                    evidence.evidence_id, evidence.kind
                ),
            });
        }
        if evidence.project_id != Some(snap.target_project_id) {
            return Err(StoreError::NotFound(
                "evidence bundle introuvable dans ce projet".to_owned(),
            ));
        }
        if !evidence.available
            || evidence.expected_digest != evidence.observed_digest
            || evidence.observed_digest.is_none()
        {
            return Err(StoreError::EvidenceUnavailable(format!(
                "evidence bundle '{}' indisponible ou corrompu",
                evidence.evidence_id
            )));
        }
    } else if !snap.operator_decision {
        return Err(StoreError::EvidenceUnavailable(
            "Preuve de leader requise".into(),
        ));
    }
    Ok(())
}

fn enforce_direct_delegation_baseline(snap: &DirectDelegationSnapshot) -> Result<(), StoreError> {
    enforce_direct_delegation_provenance(snap)?;
    if let Some(caller_ag) = &snap.caller_agent
        && (caller_ag.level != "N+2" || caller_ag.state == "retired")
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: format!(
                "agent {} ({}) non autorisé à créer un agent",
                caller_ag.agent_id, caller_ag.level
            ),
        });
    }
    let child_level = parse_agent_level_str(&snap.requested_level)?;
    let child_rank = level_rank_num(child_level);
    let Some(parent) = snap.ancestor_chain.first() else {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "parent organisationnel manquant".to_owned(),
        });
    };
    let tier_ancestors = effective_tier_ancestors_for_delegation(
        &snap.ancestor_chain,
        child_level,
        snap.target_project_id,
    );
    if parent.level == "N" || tier_ancestors.len() >= 3 {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "quatrième niveau hiérarchique interdit (max 3 niveaux N+2/N+1/N)".to_owned(),
        });
    }
    if !tier_ancestors.is_empty() {
        let parent_level = parse_agent_level_str(&parent.level)?;
        if level_rank_num(parent_level) <= child_rank {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "hiérarchie invalide : parent ({}) <= enfant ({})",
                    parent.level, snap.requested_level
                ),
            });
        }
    }
    let Some(owner) = &snap.proposed_owner else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "owner_agent_id introuvable".to_owned(),
        });
    };
    if owner.state == "retired" || owner.level == "N" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "owner {} invalide ({}/{})",
                owner.agent_id, owner.level, owner.state
            ),
        });
    }
    let existing_owner = snap
        .mission_owner_agent_id
        .or(snap.mission_leader_agent_id)
        .or(snap.prior_delegated_owner_agent_id);
    if let Some(existing) = existing_owner
        && existing != owner.agent_id
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "double owner effectif interdit sur mission {} (existant {}, demandé {})",
                snap.mission_id, existing, owner.agent_id
            ),
        });
    }
    Ok(())
}

fn effective_tier_ancestors_for_delegation(
    ancestor_chain: &[HierarchyAgentSnapshot],
    subject_level: AgentLevel,
    subject_project_id: ProjectId,
) -> &[HierarchyAgentSnapshot] {
    let Some((last, prefix)) = ancestor_chain.split_last() else {
        return ancestor_chain;
    };
    if last.level != "N+2" || last.project_id.is_some() || last.organization_parent_id.is_some() {
        return ancestor_chain;
    }
    let caps_project_n2 = match prefix.last() {
        Some(prev) => prev.level == "N+2" && prev.project_id == Some(subject_project_id),
        None => subject_level == AgentLevel::NPlus2,
    };
    if caps_project_n2 {
        prefix
    } else {
        ancestor_chain
    }
}

fn parse_agent_level_str(raw: &str) -> Result<AgentLevel, StoreError> {
    match raw {
        "N" => Ok(AgentLevel::N),
        "N+1" => Ok(AgentLevel::NPlus1),
        "N+2" => Ok(AgentLevel::NPlus2),
        other => Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("niveau d'agent invalide ou 4e niveau interdit : '{other}'"),
        }),
    }
}

const fn level_rank_num(level: AgentLevel) -> u8 {
    match level {
        AgentLevel::N => 0,
        AgentLevel::NPlus1 => 1,
        AgentLevel::NPlus2 => 2,
    }
}

// ============================================================================
// FUN-012 : Chaînes de décision durables, borne 8 tours sans progrès et DecisionStalled
// ============================================================================

/// Version canonique par défaut de `DecisionProgressPolicy`.
pub const DECISION_CHAIN_POLICY_VERSION: &str = "unleash.decision_progress.v1";

/// Seuil minimal configurable de tours sans progression.
pub const MIN_DECISION_CHAIN_NO_PROGRESS_TURNS: u32 = 1;

/// Seuil maximal configurable de tours sans progression (`ADR-12`).
pub const MAX_DECISION_CHAIN_NO_PROGRESS_TURNS: u32 = 100;

/// Seuil par défaut (`ADR-12`) de tours consécutifs sans progression admissible.
pub const DEFAULT_DECISION_CHAIN_MAX_NO_PROGRESS_TURNS: u32 = 8;

/// Catégorie principale utilisée pour les chaînes de décision des managers sur mission.
pub const MANAGER_DECISION_CATEGORY: &str = "manager_decision";

/// Principal système attribuant les observations d'éligibilité des réveils managers.
pub const MANAGER_WAKEUP_OBSERVER_PRINCIPAL: &str = "system:manager-wakeup";

/// Catégorie d'avancement soumise lors de la clôture d'un tour sur chaîne.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionChainProgressKind {
    /// Transition d'étape avec nouvelle preuve validée.
    StepTransitionWithEvidence,
    /// Résultat observable requis auparavant absent.
    RequiredObservableResult,
    /// Effet externe / `outcome_unknown` résolu.
    ExternalEffectResolved,
    /// Révision du mandat par l'autorité humaine.
    HumanMandateRevision,
    /// Message, paraphrase, rapport seul ou log ordinaire (ne réarme pas `consecutive_turns`).
    NonAdmissible,
}

impl DecisionChainProgressKind {
    /// Vrai uniquement si la classe est admissible selon `ADR-12`.
    #[must_use]
    pub const fn is_admissible(self) -> bool {
        !matches!(self, Self::NonAdmissible)
    }
}

/// État durable d'une ligne de `decision_chains` enrichi du coût cumulé journalisé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionChainRecord {
    /// Identifiant unique de la chaîne.
    pub decision_chain_id: Uuid,
    /// Nature du sujet (`mission`, `goal`, `agent`).
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Catégorie du problème de décision.
    pub category: String,
    /// Chaîne parente éventuelle.
    pub parent_chain_id: Option<Uuid>,
    /// Version de politique appliquée.
    pub policy_version: String,
    /// Tours consécutifs sans progression admissible.
    pub consecutive_turns: u32,
    /// Tours totaux consommés sur cette chaîne (jamais remis à zéro).
    pub cumulative_turns: u32,
    /// Réservations en vol non encore classées.
    pub reserved_turns: u32,
    /// Coût cumulé en micro-unités (jamais remis à zéro).
    pub cumulative_cost_micros: u64,
    /// Dernier événement de progression appliqué.
    pub last_progress_event_id: Option<Uuid>,
    /// État (`open`, `stalled`, `closed`).
    pub state: String,
    /// Révision courante.
    pub revision: Revision,
    /// Seuil configuré de tours sans progression.
    pub max_no_progress_turns: u32,
}

/// État canonique typé du cycle de vie d'une chaîne de décision (`open`, `stalled`, `closed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionChainStateKind {
    /// Chaîne ouverte pouvant encore admettre un tour dans son seuil.
    Open,
    /// Borne atteinte : réarmement humain ou progression admissible vérifiée requis.
    Stalled,
    /// Chaîne définitivement close.
    Closed,
}

impl DecisionChainStateKind {
    /// Représentation SQL canonique (`open`, `stalled`, `closed`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Stalled => "stalled",
            Self::Closed => "closed",
        }
    }

    /// Analyse l'état SQL canonique de `decision_chains.state`.
    ///
    /// # Errors
    /// Retourne [`StoreError::InvariantViolation`] pour toute valeur inconnue.
    pub fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "open" => Ok(Self::Open),
            "stalled" => Ok(Self::Stalled),
            "closed" => Ok(Self::Closed),
            other => Err(StoreError::InvariantViolation(format!(
                "état decision_chains inconnu : '{other}'"
            ))),
        }
    }
}

/// État complet transmis au port pur [`DecisionProgressPolicyPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionChainPolicyState {
    /// Identifiant durable de chaîne.
    pub decision_chain_id: Uuid,
    /// Version de politique appliquée.
    pub policy_version: String,
    /// Tours consécutifs sans progression admissible.
    pub consecutive_turns: u32,
    /// Tours cumulés historiques.
    pub cumulative_turns: u32,
    /// Réservations en vol.
    pub reserved_turns: u32,
    /// Coût cumulé en micro-unités.
    pub cumulative_cost_micros: u64,
    /// Dernier événement de progression appliqué.
    pub last_progress_event_id: Option<Uuid>,
    /// État courant de la chaîne.
    pub state: DecisionChainStateKind,
    /// Révision courante persistée.
    pub revision: Revision,
    /// Plafond configuré (`1..=100`).
    pub max_no_progress_turns: u32,
    /// Invocations actuellement réservées sans événement `DecisionChainTurnFinished`.
    pub reserved_invocation_ids: BTreeSet<InvocationId>,
}

impl DecisionChainPolicyState {
    fn from_record(
        rec: &DecisionChainRecord,
        reserved_invocation_ids: BTreeSet<InvocationId>,
    ) -> Result<Self, StoreError> {
        Ok(Self {
            decision_chain_id: rec.decision_chain_id,
            policy_version: rec.policy_version.clone(),
            consecutive_turns: rec.consecutive_turns,
            cumulative_turns: rec.cumulative_turns,
            reserved_turns: rec.reserved_turns,
            cumulative_cost_micros: rec.cumulative_cost_micros,
            last_progress_event_id: rec.last_progress_event_id,
            state: DecisionChainStateKind::parse(&rec.state)?,
            revision: rec.revision,
            max_no_progress_turns: rec.max_no_progress_turns,
            reserved_invocation_ids,
        })
    }
}

/// Verdict pur d'évaluation de seuil hors réservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyStallDecision {
    /// Chaîne en deçà du seuil.
    Open,
    /// Chaîne bloquée ou venant de basculer à `stalled`.
    Stalled {
        /// Vrai si cette vérification provoque la transition `Open -> Stalled`.
        newly_stalled: bool,
        /// Prochaine révision de la chaîne.
        next_revision: Revision,
    },
}

/// Issue pure d'une tentative de réservation avant admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyReserveDecision {
    /// Réservation déjà enregistrée pour cette `invocation_id` (crash/redelivery sans double débit).
    AlreadyReserved,
    /// Nouvelle réservation accordée.
    Reserved {
        /// Prochain compteur `reserved_turns`.
        next_reserved_turns: u32,
        /// Prochaine révision de la chaîne.
        next_revision: Revision,
    },
    /// Borne atteinte ou chaîne déjà `stalled`.
    Stalled {
        /// Vrai si cette évaluation bascule `Open -> Stalled`.
        newly_stalled: bool,
        /// Prochaine révision de la chaîne.
        next_revision: Revision,
    },
}

/// Paramètres soumis au port pur pour clôturer un tour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyFinishRequest {
    /// Invocation achevée.
    pub invocation_id: InvocationId,
    /// Vrai si une réservation existait pour cette invocation.
    pub release_reservation: bool,
    /// Coût consommé en micro-unités.
    pub cost_micros: u64,
    /// Événement de progression candidat.
    pub progress_event_id: Option<Uuid>,
    /// Nature de cet événement.
    pub progress_kind: Option<DecisionChainProgressKind>,
}

/// Issue calculée pour un tour terminé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyFinishDecision {
    /// Vrai si une progression admissible nouvelle a réinitialisé `consecutive_turns`.
    pub progressed: bool,
    /// Vrai si une progression admissible nouvelle a réarmé `stalled -> open`.
    pub rearmed: bool,
    /// Vrai si `consecutive_turns + reserved_turns >= max_no_progress_turns`.
    pub threshold_reached: bool,
    /// Prochain `consecutive_turns`.
    pub next_consecutive_turns: u32,
    /// Prochain `cumulative_turns`.
    pub next_cumulative_turns: u32,
    /// Prochain `reserved_turns`.
    pub next_reserved_turns: u32,
    /// Prochain `cumulative_cost_micros`.
    pub next_cumulative_cost_micros: u64,
    /// Prochain `last_progress_event_id`.
    pub next_last_progress_event_id: Option<Uuid>,
    /// Prochain état `decision_chains.state`.
    pub next_state: DecisionChainStateKind,
    /// Prochaine révision.
    pub next_revision: Revision,
}

/// Issue calculée pour l'application d'une progression admissible ou d'une révision humaine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyProgressDecision {
    /// Événement déjà dédupliqué sur `last_progress_event_id`.
    AlreadyApplied,
    /// Événement non admissible (`NonAdmissible`).
    IgnoredNonAdmissible,
    /// Compteur réinitialisé et réarmement éventuel calculé.
    Applied {
        /// Vrai si la chaîne repasse de `stalled` à `open`.
        rearmed: bool,
        /// Prochain `consecutive_turns` (`0`).
        next_consecutive_turns: u32,
        /// Nouvel événement retenu.
        next_last_progress_event_id: Uuid,
        /// Prochain état (`open`).
        next_state: DecisionChainStateKind,
        /// Prochaine révision.
        next_revision: Revision,
    },
}

/// Catégorie d'événement soumise à la coalescence pure de réveil.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeupCoalesceKind {
    /// Message humain adressé ou visible.
    HumanMessage,
    /// Incident bloquant.
    BlockingIncident,
    /// Demande ou résultat de correction.
    CorrectionAvailable,
    /// Conflit de priorité.
    PriorityConflict,
    /// Révision de mandat.
    MandateRevision,
    /// Log ordinaire / heartbeat coalesçable.
    OrdinaryLog,
}

/// Entrée individuelle d'un événement candidat à la coalescence de réveils.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeupCoalesceInput {
    /// Identifiant de l'événement durable.
    pub event_id: Uuid,
    /// Catégorie de réveil.
    pub kind: WakeupCoalesceKind,
    /// Clé de coalescence optionnelle.
    pub coalescing_key: Option<String>,
}

/// Requête de prise en compte d'une progression admissible issue d'une commande domaine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandAdmissibleProgressRequest {
    /// Type de sujet (`goal`, `mission`, `agent`).
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Curseur de l'événement durable déjà engagé attestant la progression.
    pub progress_cursor: EventCursor,
    /// Classe d'admissibilité de la progression.
    pub kind: DecisionChainProgressKind,
    /// Motif ou description associée.
    pub reason: String,
}

/// Paramètres contextuels d'un réarmement humain de chaîne de décision.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HumanRevisionRearmContext<'a> {
    /// Projet associé à la révision.
    pub project_id: Option<ProjectId>,
    /// Identifiant de l'événement durable `GoalRevised` / `MissionRevised`.
    pub revision_event_id: Uuid,
    /// Motif de révision humaine.
    pub reason: &'a str,
}

/// Résultat déterministe de coalescence produit par [`DecisionProgressPolicyPort::coalesce_wakeups`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WakeupCoalesceDecision {
    /// Événements urgents conservés individuellement.
    pub urgent_event_ids: Vec<Uuid>,
    /// Logs ordinaires regroupés sans réveil dédié.
    pub coalesced_log_event_ids: Vec<Uuid>,
    /// Vrai si au moins un événement urgent impose un réveil.
    pub requires_immediate_wake: bool,
}

/// Port pur injecté par `unleash-daemon` depuis `unleash_harness::orchestration::progress::Policy`.
pub trait DecisionProgressPolicyPort: Send + Sync {
    /// Vrai uniquement pour l'adaptateur officiel adossé à `unleash-harness`.
    fn is_harness_backed(&self) -> bool {
        false
    }

    /// Vérifie si la chaîne est déjà `stalled` ou a atteint le seuil `max_no_progress_turns`.
    ///
    /// # Errors
    /// Retourne [`StoreError::ContractViolation`] si la chaîne est `closed` ou invalide.
    fn check_stall(
        &self,
        state: &DecisionChainPolicyState,
    ) -> Result<PolicyStallDecision, StoreError>;

    /// Évalue la réservation d'un tour sur chaîne avant admission.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la chaîne est `closed` ou si le seuil est invalide.
    fn try_reserve_turn(
        &self,
        state: &DecisionChainPolicyState,
        invocation_id: InvocationId,
        leader_level: AgentLevel,
    ) -> Result<PolicyReserveDecision, StoreError>;

    /// Clôt un tour sur chaîne en calculant compteurs, coût cumulé et éventuel réarmement.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la chaîne est `closed` ou si le seuil est invalide.
    fn finish_turn(
        &self,
        state: &DecisionChainPolicyState,
        req: &PolicyFinishRequest,
    ) -> Result<PolicyFinishDecision, StoreError>;

    /// Applique une progression admissible ou révision humaine hors clôture de tour d'invocation.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la chaîne est `closed` ou si le seuil est invalide.
    fn apply_admissible_progress(
        &self,
        state: &DecisionChainPolicyState,
        event_id: Uuid,
        kind: DecisionChainProgressKind,
    ) -> Result<PolicyProgressDecision, StoreError>;

    /// Coalesce les logs ordinaires sans jamais supprimer les réveils urgents ni réarmer le compteur.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la politique ne peut pas être évaluée.
    fn coalesce_wakeups(
        &self,
        events: &[WakeupCoalesceInput],
    ) -> Result<WakeupCoalesceDecision, StoreError>;
}

static HARNESS_PROGRESS_POLICY: OnceLock<&'static dyn DecisionProgressPolicyPort> = OnceLock::new();

/// Enregistre l'implémentation officielle de [`DecisionProgressPolicyPort`] fournie par
/// `unleash-daemon` (adossée à `unleash_harness::orchestration::progress::Policy`).
pub fn register_decision_progress_policy(policy: &'static dyn DecisionProgressPolicyPort) {
    let _ = HARNESS_PROGRESS_POLICY.set(policy);
}

/// Indique si le processus courant a enregistré le port officiel `unleash-harness` pour `progress::Policy`.
#[must_use]
pub fn is_harness_progress_policy_registered() -> bool {
    HARNESS_PROGRESS_POLICY
        .get()
        .is_some_and(|p| p.is_harness_backed())
}

/// Retourne la politique active (`unleash-harness` dès l'enregistrement côté daemon, ou
/// repli structurel équivalent pour les tests unitaires autonomes de `unleash-store`).
#[must_use]
pub fn active_progress_policy() -> &'static dyn DecisionProgressPolicyPort {
    HARNESS_PROGRESS_POLICY
        .get()
        .copied()
        .unwrap_or(&STORE_FALLBACK_PROGRESS_POLICY)
}

struct StoreFallbackDecisionProgressPolicy;

static STORE_FALLBACK_PROGRESS_POLICY: StoreFallbackDecisionProgressPolicy =
    StoreFallbackDecisionProgressPolicy;

impl DecisionProgressPolicyPort for StoreFallbackDecisionProgressPolicy {
    fn check_stall(
        &self,
        state: &DecisionChainPolicyState,
    ) -> Result<PolicyStallDecision, StoreError> {
        validate_fallback_threshold(state.max_no_progress_turns)?;
        if state.state == DecisionChainStateKind::Closed {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!("chaîne de décision {} déjà close", state.decision_chain_id),
            });
        }
        if state.state == DecisionChainStateKind::Stalled
            || state.consecutive_turns.saturating_add(state.reserved_turns)
                >= state.max_no_progress_turns
        {
            let newly_stalled = state.state != DecisionChainStateKind::Stalled;
            let next_revision = if newly_stalled {
                state.revision.next()
            } else {
                state.revision
            };
            Ok(PolicyStallDecision::Stalled {
                newly_stalled,
                next_revision,
            })
        } else {
            Ok(PolicyStallDecision::Open)
        }
    }

    fn try_reserve_turn(
        &self,
        state: &DecisionChainPolicyState,
        invocation_id: InvocationId,
        _leader_level: AgentLevel,
    ) -> Result<PolicyReserveDecision, StoreError> {
        validate_fallback_threshold(state.max_no_progress_turns)?;
        if state.state == DecisionChainStateKind::Closed {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!("chaîne de décision {} déjà close", state.decision_chain_id),
            });
        }
        if state.reserved_invocation_ids.contains(&invocation_id) {
            return Ok(PolicyReserveDecision::AlreadyReserved);
        }
        match self.check_stall(state)? {
            PolicyStallDecision::Stalled {
                newly_stalled,
                next_revision,
            } => Ok(PolicyReserveDecision::Stalled {
                newly_stalled,
                next_revision,
            }),
            PolicyStallDecision::Open => Ok(PolicyReserveDecision::Reserved {
                next_reserved_turns: state.reserved_turns.saturating_add(1),
                next_revision: state.revision.next(),
            }),
        }
    }

    fn finish_turn(
        &self,
        state: &DecisionChainPolicyState,
        req: &PolicyFinishRequest,
    ) -> Result<PolicyFinishDecision, StoreError> {
        validate_fallback_threshold(state.max_no_progress_turns)?;
        if state.state == DecisionChainStateKind::Closed {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!("chaîne de décision {} déjà close", state.decision_chain_id),
            });
        }
        let next_reserved_turns = if req.release_reservation
            || state.reserved_invocation_ids.contains(&req.invocation_id)
        {
            state.reserved_turns.saturating_sub(1)
        } else {
            state.reserved_turns
        };
        let next_cumulative_turns = state.cumulative_turns.saturating_add(1);
        let next_cumulative_cost_micros =
            state.cumulative_cost_micros.saturating_add(req.cost_micros);

        if let Some(ev_id) = req.progress_event_id
            && let Some(kind) = req.progress_kind
            && let PolicyProgressDecision::Applied {
                rearmed,
                next_consecutive_turns,
                next_last_progress_event_id,
                next_state,
                next_revision,
            } = self.apply_admissible_progress(state, ev_id, kind)?
        {
            return Ok(PolicyFinishDecision {
                progressed: true,
                rearmed,
                threshold_reached: false,
                next_consecutive_turns,
                next_cumulative_turns,
                next_reserved_turns,
                next_cumulative_cost_micros,
                next_last_progress_event_id: Some(next_last_progress_event_id),
                next_state,
                next_revision,
            });
        }

        let next_consecutive_turns = state.consecutive_turns.saturating_add(1);
        let threshold_reached = next_consecutive_turns.saturating_add(next_reserved_turns)
            >= state.max_no_progress_turns;
        Ok(PolicyFinishDecision {
            progressed: false,
            rearmed: false,
            threshold_reached,
            next_consecutive_turns,
            next_cumulative_turns,
            next_reserved_turns,
            next_cumulative_cost_micros,
            next_last_progress_event_id: state.last_progress_event_id,
            next_state: state.state,
            next_revision: state.revision.next(),
        })
    }

    fn apply_admissible_progress(
        &self,
        state: &DecisionChainPolicyState,
        event_id: Uuid,
        kind: DecisionChainProgressKind,
    ) -> Result<PolicyProgressDecision, StoreError> {
        validate_fallback_threshold(state.max_no_progress_turns)?;
        if state.state == DecisionChainStateKind::Closed {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!("chaîne de décision {} déjà close", state.decision_chain_id),
            });
        }
        if state.last_progress_event_id == Some(event_id) {
            return Ok(PolicyProgressDecision::AlreadyApplied);
        }
        if !kind.is_admissible() {
            return Ok(PolicyProgressDecision::IgnoredNonAdmissible);
        }
        let rearmed = state.state == DecisionChainStateKind::Stalled;
        Ok(PolicyProgressDecision::Applied {
            rearmed,
            next_consecutive_turns: 0,
            next_last_progress_event_id: event_id,
            next_state: DecisionChainStateKind::Open,
            next_revision: state.revision.next(),
        })
    }

    fn coalesce_wakeups(
        &self,
        events: &[WakeupCoalesceInput],
    ) -> Result<WakeupCoalesceDecision, StoreError> {
        let mut out = WakeupCoalesceDecision::default();
        let mut seen_urgent = BTreeSet::new();
        let mut seen_logs = BTreeSet::new();
        for ev in events {
            if ev.kind == WakeupCoalesceKind::OrdinaryLog {
                if seen_logs.insert(ev.event_id) {
                    out.coalesced_log_event_ids.push(ev.event_id);
                }
            } else if seen_urgent.insert(ev.event_id) {
                out.urgent_event_ids.push(ev.event_id);
            }
        }
        out.requires_immediate_wake = !out.urgent_event_ids.is_empty();
        Ok(out)
    }
}

fn validate_fallback_threshold(max_no_progress_turns: u32) -> Result<(), StoreError> {
    if !(MIN_DECISION_CHAIN_NO_PROGRESS_TURNS..=MAX_DECISION_CHAIN_NO_PROGRESS_TURNS)
        .contains(&max_no_progress_turns)
    {
        return Err(StoreError::InvalidArgument {
            reason: Some(ReasonCode::InvalidRuleParameters),
            message: format!(
                "max_no_progress_turns {max_no_progress_turns} hors plage [{MIN_DECISION_CHAIN_NO_PROGRESS_TURNS}..={MAX_DECISION_CHAIN_NO_PROGRESS_TURNS}]"
            ),
        });
    }
    Ok(())
}

/// Issue de la réservation d'un tour de décision à l'admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionChainReservationOutcome {
    /// Réservation déjà présente pour cette invocation (crash/redelivery sans double débit).
    AlreadyReserved(DecisionChainRecord),
    /// Tour réservé.
    Reserved(DecisionChainRecord),
    /// Borne atteinte ou chaîne déjà `stalled` : événement `DecisionStalled` et alerte engagés.
    Stalled(DecisionChainRecord),
}

/// Issue de la vérification préalable à `SendHumanMessage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageDecisionGateResult {
    /// Vrai si le message est bloqué sur `NO_PROGRESS_LIMIT` (aucun réveil à programmer).
    pub stalled: bool,
    /// Curseur de l'événement `DecisionStalled` s'il vient d'être émis.
    pub stalled_event_cursor: Option<EventCursor>,
}

/// Demande de règlement et classement d'un tour sur chaîne de décision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionChainTurnOutcomeRequest {
    /// Nature du sujet (`mission`, `goal`, `agent`).
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Catégorie (`manager_decision` par défaut).
    pub category: String,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Invocation achevée ou réglée.
    pub invocation_id: InvocationId,
    /// Coût consommé durant le tour (toujours ajouté au cumul).
    pub cost_micros: u64,
    /// Événement éventuel de progression candidat.
    pub progress_event_id: Option<Uuid>,
    /// Nature de cet événement de progression.
    pub progress_kind: Option<DecisionChainProgressKind>,
    /// Si vrai, finalise proprement l'invocation et libère sa réservation/lease éventuels.
    pub finalize_invocation_as_completed: bool,
}

/// Contexte durable d'une invocation de réveil manager (`ManagerWakeupQueued`) prête à être réglée.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlWakeupChainContext {
    /// Nature du sujet (`mission`, `goal`, `agent`).
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Catégorie (`manager_decision`).
    pub category: String,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Invocation concernée.
    pub invocation_id: InvocationId,
    /// Coût cumulé des réservations/règlements budgétaires associés à cette invocation.
    pub cost_micros: u64,
}

/// Résumé d'une passe de consommation de réveils managers (`consume_pending_manager_wakeups`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ManagerWakeupBatchSummary {
    /// Invocations `control` nouvellement mises en file.
    pub queued_invocations: Vec<InvocationId>,
    /// Dernier curseur d'événement durable émis (`ManagerWakeupQueued` ou `DecisionStalled`).
    pub latest_event_cursor: Option<EventCursor>,
    /// Tous les curseurs d'événements émis pendant cette passe.
    pub emitted_event_cursors: Vec<EventCursor>,
    /// Chaînes passées ou confirmées en `stalled` pendant cette passe.
    pub stalled_chains: Vec<Uuid>,
}

impl UnleashStore {
    /// Lit l'état courant d'une chaîne de décision ouverte ou bloquée (`decision_chains`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn get_decision_chain_for_subject(
        &self,
        subject_kind: &str,
        subject_id: &str,
        category: &str,
    ) -> Result<Option<DecisionChainRecord>, StoreError> {
        let sk = subject_kind.to_owned();
        let sid = subject_id.to_owned();
        let cat = category.to_owned();
        self.read_snapshot(move |conn, _| read_decision_chain_conn(conn, &sk, &sid, &cat))
    }

    /// Vérifie (et bloque si le seuil `max_no_progress_turns` est atteint) la chaîne
    /// de décision associée avant d'enregistrer un nouveau message humain appelant un leader.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'écriture échoue.
    pub fn prepare_human_message_decision_chain(
        &self,
        mission_id: Option<MissionId>,
        recipient_agent_id: Option<AgentId>,
        project_id: Option<ProjectId>,
    ) -> Result<MessageDecisionGateResult, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            prepare_human_message_decision_chain_tx(
                tx,
                &config,
                now_ms,
                mission_id,
                recipient_agent_id,
                project_id,
                active_progress_policy(),
            )
        })
    }

    /// Retourne le contexte de chaîne d'une invocation de contrôle issue de `ManagerWakeupQueued`
    /// afin que `managed_workers` règle automatiquement son tour à sa terminaison.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si les métadonnées durables sont incohérentes.
    pub fn manager_wakeup_chain_context_for_invocation(
        &self,
        invocation_id: InvocationId,
    ) -> Result<Option<ControlWakeupChainContext>, StoreError> {
        self.read_snapshot(move |conn, _| {
            load_manager_wakeup_chain_context_conn(conn, invocation_id)
        })
    }

    /// Enregistre le résultat d'un tour de décision (`cost_micros`, progression éventuelle),
    /// met à jour `decision_chains` et finalise l'invocation associée si demandé.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la chaîne est close, si `progress_event_id` est absent/étranger/invalide,
    /// ou si la persistance échoue.
    pub fn record_decision_chain_turn_outcome(
        &self,
        req: DecisionChainTurnOutcomeRequest,
    ) -> Result<DecisionChainRecord, StoreError> {
        let (record, _) =
            self.record_decision_chain_turn_outcome_with(req, active_progress_policy())?;
        Ok(record)
    }

    /// Variante de [`Self::record_decision_chain_turn_outcome`] injectant explicitement le port
    /// [`DecisionProgressPolicyPort`] (`unleash-harness`) et retournant le curseur durable émis.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la chaîne est close, si `progress_event_id` est absent/étranger/invalide,
    /// ou si la persistance échoue.
    pub fn record_decision_chain_turn_outcome_with(
        &self,
        req: DecisionChainTurnOutcomeRequest,
        policy: &'static dyn DecisionProgressPolicyPort,
    ) -> Result<(DecisionChainRecord, EventCursor), StoreError> {
        let config = self.config().clone();
        let (record, finish_cursor, _) =
            self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
                tx_record_decision_chain_turn_outcome(
                    tx,
                    &config,
                    now_ms,
                    &req,
                    "completed",
                    policy,
                )
            })?;
        Ok((record, finish_cursor))
    }

    /// Règle en succès (ou clôture de chaîne déjà fermée) une invocation de réveil manager
    /// dont le worker s'est arrêté proprement après ouverture du canal, en libérant
    /// `reserved_turns`, le bail et la place globale dans `capacity_reservations`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'état durable est incohérent.
    pub fn settle_completed_control_wakeup_invocation_with(
        &self,
        invocation_id: InvocationId,
        policy: &'static dyn DecisionProgressPolicyPort,
    ) -> Result<Option<(EventCursor, usize)>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_settle_control_wakeup_invocation(tx, &config, now_ms, invocation_id, false, policy)
        })
    }

    /// Règle en échec une invocation de réveil manager dont le worker a échoué après admission
    /// avec sortie processus confirmée, en libérant la réservation `reserved_turns` et la capacité.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'état durable est incohérent.
    pub fn settle_failed_control_wakeup_invocation_with(
        &self,
        invocation_id: InvocationId,
        policy: &'static dyn DecisionProgressPolicyPort,
    ) -> Result<Option<(EventCursor, usize)>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_settle_control_wakeup_invocation(tx, &config, now_ms, invocation_id, true, policy)
        })
    }

    /// Règle une invocation de réveil manager après fermeture de canal (`OutputCollection::ChannelClosed`)
    /// en vérifiant les preuves persistées de sortie processus (`process_exit_observed`, `exit_code`,
    /// `exit_signal`, `termination_reason`, `invocation_attempts.error_code`) afin qu'une sortie
    /// anormale ou tuée sur timeout EOF soit réglée en `failed` (`InvocationFailed`) et jamais `completed`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'état durable est incohérent.
    pub fn settle_control_wakeup_on_channel_closed_with(
        &self,
        invocation_id: InvocationId,
        output_failed: bool,
        policy: &'static dyn DecisionProgressPolicyPort,
    ) -> Result<Option<(EventCursor, usize)>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            let failed =
                output_failed || control_worker_exit_requires_failure_tx(tx, invocation_id)?;
            tx_settle_control_wakeup_invocation(tx, &config, now_ms, invocation_id, failed, policy)
        })
    }

    /// Applique une progression admissible issue d'une commande hors clôture de mission/goal
    /// (par exemple `RequestCorrection`) à une chaîne de décision ouverte ou bloquée existante.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la vérification d'événement ou la mise à jour échoue.
    pub fn record_command_admissible_progress_with(
        &self,
        req: CommandAdmissibleProgressRequest,
        policy: &'static dyn DecisionProgressPolicyPort,
    ) -> Result<Vec<EventCursor>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            let seq_i64 = i64::try_from(req.progress_cursor.sequence.as_u64()).map_err(|_| {
                StoreError::InvariantViolation("séquence d'événement hors plage i64".to_owned())
            })?;
            let ev_id_str: String = tx
                .query_row(
                    "SELECT event_id FROM events WHERE stream_id = ?1 AND sequence = ?2",
                    params![req.progress_cursor.stream_id.to_string(), seq_i64],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| {
                    StoreError::NotFound(format!(
                        "événement de progression {}:{} introuvable",
                        req.progress_cursor.stream_id, req.progress_cursor.sequence
                    ))
                })?;
            let ev_id = parse_uuid(&ev_id_str)?;
            Ok(record_admissible_progress_in_tx(
                tx,
                &config,
                now_ms,
                &req.subject_kind,
                &req.subject_id,
                req.project_id,
                ev_id,
                req.kind,
                &req.reason,
                policy,
            )?
            .unwrap_or_default())
        })
    }

    /// Réarme une chaîne de décision suite à une révision humaine explicite (`ReviseMission` / `ReviseGoal`)
    /// sans jamais réinitialiser `cumulative_turns` ni `cumulative_cost_micros`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'événement de révision manque ou si la mise à jour échoue.
    pub fn rearm_decision_chain_on_human_revision(
        &self,
        subject_kind: &str,
        subject_id: &str,
        project_id: Option<ProjectId>,
        revision_cursor: Option<EventCursor>,
        reason: &str,
    ) -> Result<Option<(DecisionChainRecord, EventCursor)>, StoreError> {
        let sk = subject_kind.to_owned();
        let sid = subject_id.to_owned();
        let reason_owned = reason.to_owned();
        let config = self.config().clone();
        let policy = active_progress_policy();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            let cur = revision_cursor.ok_or_else(|| StoreError::InvalidArgument {
                reason: None,
                message: "revision_cursor obligatoire pour réarmer une chaîne".to_owned(),
            })?;
            let seq_i64 = i64::try_from(cur.sequence.as_u64()).map_err(|_| {
                StoreError::InvariantViolation("séquence de révision hors plage i64".to_owned())
            })?;
            let ev_id_str = tx
                .query_row(
                    "SELECT event_id FROM events WHERE stream_id = ?1 AND sequence = ?2",
                    params![cur.stream_id.to_string(), seq_i64],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| {
                    StoreError::NotFound(format!(
                        "événement de révision {}:{} introuvable",
                        cur.stream_id, cur.sequence
                    ))
                })?;
            let ev_id = parse_uuid(&ev_id_str)?;
            let Some((chain, cursors)) = rearm_decision_chain_in_tx(
                tx,
                &config,
                now_ms,
                &sk,
                &sid,
                HumanRevisionRearmContext {
                    project_id,
                    revision_event_id: ev_id,
                    reason: &reason_owned,
                },
                policy,
            )?
            else {
                return Ok(None);
            };
            let rearm_cur = cursors.last().copied().ok_or_else(|| {
                StoreError::InvariantViolation("curseur DecisionChainRearmed manquant".to_owned())
            })?;
            Ok(Some((chain, rearm_cur)))
        })
    }

    /// Renouvelle l'observation d'éligibilité d'une invocation de réveil manager (`ManagerWakeupQueued`)
    /// en attente dans la file globale (utile notamment après redémarrage ou expiration).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la transaction échoue.
    pub fn observe_manager_wakeup_eligibility(
        &self,
        invocation_id: InvocationId,
    ) -> Result<Option<Uuid>, StoreError> {
        let needs_obs: Option<(String, i64)> = self.read_snapshot(move |conn, _| {
            conn.query_row(
                "SELECT m.content_hash, i.revision
                   FROM invocations i
                   JOIN context_manifests m ON m.manifest_id = i.context_manifest_id
                   JOIN events e ON e.event_id = i.trigger_event_id
                  WHERE i.invocation_id = ?1
                    AND i.state = 'queued'
                    AND i.wait_reason IS NULL
                    AND i.admission_class = 'control'
                    AND e.event_type = 'ManagerWakeupQueued'",
                [invocation_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })?;
        let Some((hash_str, rev_raw)) = needs_obs else {
            return Ok(None);
        };
        let object_hash = hash_str.parse::<Sha256Digest>()?;
        let rev_u64 = u64::try_from(rev_raw).map_err(|_| {
            StoreError::InvariantViolation("révision invocation négative".to_owned())
        })?;
        let unit_revision = Revision::new(rev_u64);
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Ok(None);
            }
            ensure_wakeup_observer_principal_tx(tx, now_ms)?;
            let still_queued: Option<i64> = tx
                .query_row(
                    "SELECT revision FROM invocations
                      WHERE invocation_id = ?1 AND state = 'queued' AND wait_reason IS NULL",
                    [invocation_id.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            if still_queued != Some(rev_raw) {
                return Ok(None);
            }
            let source_revision = read_admission_source_revision_conn(tx)?;
            let evidence_id = config.id_generator.new_uuid();
            record_eligibility(
                tx,
                now_ms,
                &AdmissionEligibilityObservation {
                    evidence_id,
                    observer_principal_id: MANAGER_WAKEUP_OBSERVER_PRINCIPAL.to_owned(),
                    object_hash,
                    unit: AdmissionUnit::Invocation(invocation_id),
                    unit_revision,
                    source_revision,
                    authority_generation: daemon.authority_generation,
                    daemon_epoch: daemon.daemon_epoch,
                    valid_until: TimestampMs::new(now_ms.as_i64().saturating_add(60_000)),
                    urgency: AdmissionUrgency::UrgentControl,
                },
            )?;
            Ok(Some(evidence_id))
        })
    }

    /// Indique si au moins une invocation de contrôle `ManagerWakeupQueued` est en file.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn has_queued_manager_wakeups(&self) -> Result<bool, StoreError> {
        self.read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1
                      FROM invocations i
                      JOIN events e ON e.event_id = i.trigger_event_id
                     WHERE i.state = 'queued'
                       AND i.wait_reason IS NULL
                       AND i.admission_class = 'control'
                       AND e.event_type = 'ManagerWakeupQueued'
                 )",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })
    }

    /// Consomme les messages humains et items mailbox en attente pour les managers (`N+1`/`N+2`),
    /// applique le contrôle de chaîne `decision_chains`, crée l'invocation `control` bornée
    /// (ou bloque sur `DecisionStalled`) et atteste son éligibilité dans le même pool global (`FUN-012`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'état ou le stockage est incohérent.
    pub fn consume_pending_manager_wakeups(&self) -> Result<ManagerWakeupBatchSummary, StoreError> {
        self.consume_pending_manager_wakeups_with(active_progress_policy())
    }

    /// Variante de [`Self::consume_pending_manager_wakeups`] utilisant explicitement le port
    /// [`DecisionProgressPolicyPort`] (`unleash-harness`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'état ou le stockage est incohérent.
    pub fn consume_pending_manager_wakeups_with(
        &self,
        policy: &'static dyn DecisionProgressPolicyPort,
    ) -> Result<ManagerWakeupBatchSummary, StoreError> {
        let (has_work, needs_cas): (bool, bool) = self.read_snapshot(|conn, _| {
            let pending_msgs = load_pending_messages_tx(conn)?;
            let pending_mb = load_pending_mailbox_tx(conn)?;
            if pending_msgs.is_empty() && pending_mb.is_empty() {
                return Ok((false, false));
            }
            let any_enqueue_candidate =
                precheck_any_wakeup_enqueue_candidate(conn, &pending_msgs, &pending_mb)?;
            Ok((true, any_enqueue_candidate))
        })?;
        if !has_work {
            return Ok(ManagerWakeupBatchSummary::default());
        }

        let staged_opt = if needs_cas {
            let manifest_bytes = br#"{"schema_version":1,"kind":"manager_wakeup","entries":[]}"#;
            Some(stage_cas_bytes(
                self,
                manifest_bytes,
                "application/json",
                "evidence",
                "system:manager-wakeup",
                "manager_wakeup_manifest",
            )?)
        } else {
            None
        };

        let config = self.config().clone();
        let staged_for_tx = staged_opt.clone();
        let tx_res = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            // Exécute la logique sous le writer ; si une mise en file devient nécessaire
            // sans pré-staging CAS (course critique), retourne `None` pour réessayer avec CAS.
            tx_consume_pending_manager_wakeups(tx, &config, now_ms, staged_for_tx.as_ref(), policy)
        });
        match tx_res {
            Ok((summary, used_cas, need_retry_with_cas)) => {
                if let Some(ref staged) = staged_opt
                    && !used_cas
                {
                    release_staged_pin(self, staged);
                }
                if need_retry_with_cas {
                    let manifest_bytes =
                        br#"{"schema_version":1,"kind":"manager_wakeup","entries":[]}"#;
                    let staged = stage_cas_bytes(
                        self,
                        manifest_bytes,
                        "application/json",
                        "evidence",
                        "system:manager-wakeup",
                        "manager_wakeup_manifest",
                    )?;
                    let config2 = self.config().clone();
                    let staged_clone = staged.clone();
                    let res2 =
                        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
                            tx_consume_pending_manager_wakeups(
                                tx,
                                &config2,
                                now_ms,
                                Some(&staged_clone),
                                policy,
                            )
                        });
                    match res2 {
                        Ok((summary2, used2, _)) => {
                            if !used2 {
                                release_staged_pin(self, &staged);
                            }
                            Ok(summary2)
                        }
                        Err(err) => {
                            release_staged_pin(self, &staged);
                            Err(err)
                        }
                    }
                } else {
                    Ok(summary)
                }
            }
            Err(err) => {
                if let Some(ref staged) = staged_opt {
                    release_staged_pin(self, staged);
                }
                Err(err)
            }
        }
    }
}

pub(crate) fn prepare_human_message_decision_chain_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    mission_id: Option<MissionId>,
    recipient_agent_id: Option<AgentId>,
    project_id: Option<ProjectId>,
    policy: &dyn DecisionProgressPolicyPort,
) -> Result<MessageDecisionGateResult, StoreError> {
    let Some((subject_kind, subject_id, effective_proj)) =
        resolve_message_chain_subject_conn(tx, mission_id, recipient_agent_id, project_id)?
    else {
        return Ok(MessageDecisionGateResult {
            stalled: false,
            stalled_event_cursor: None,
        });
    };
    let Some(chain) =
        read_decision_chain_conn(tx, &subject_kind, &subject_id, MANAGER_DECISION_CATEGORY)?
    else {
        return Ok(MessageDecisionGateResult {
            stalled: false,
            stalled_event_cursor: None,
        });
    };
    let reserved_ids = load_open_reserved_invocation_ids_tx(tx, chain.decision_chain_id)?;
    let policy_state = DecisionChainPolicyState::from_record(&chain, reserved_ids)?;
    match policy.check_stall(&policy_state)? {
        PolicyStallDecision::Stalled {
            newly_stalled,
            next_revision,
        } => {
            let cursor = stall_decision_chain_tx(
                tx,
                config,
                now_ms,
                &chain,
                effective_proj,
                newly_stalled,
                next_revision,
            )?;
            Ok(MessageDecisionGateResult {
                stalled: true,
                stalled_event_cursor: cursor,
            })
        }
        PolicyStallDecision::Open => Ok(MessageDecisionGateResult {
            stalled: false,
            stalled_event_cursor: None,
        }),
    }
}

pub(crate) fn rearm_decision_chains_for_goal_revision_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    goal_id: GoalId,
    rearm: HumanRevisionRearmContext<'_>,
    policy: &dyn DecisionProgressPolicyPort,
) -> Result<Vec<EventCursor>, StoreError> {
    let mut cursors = Vec::new();
    if let Some((_, goal_cursors)) = rearm_decision_chain_in_tx(
        tx,
        config,
        now_ms,
        "goal",
        &goal_id.to_string(),
        rearm,
        policy,
    )? {
        cursors.extend(goal_cursors);
    }

    let mut stmt = tx.prepare(
        "SELECT mission_id FROM missions
          WHERE goal_id = ?1
            AND state NOT IN ('succeeded', 'failed', 'cancelled')
          ORDER BY mission_id ASC",
    )?;
    let child_missions: Vec<String> = stmt
        .query_map([goal_id.to_string()], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for mission_str in child_missions {
        if let Some((_, mission_cursors)) =
            rearm_decision_chain_in_tx(tx, config, now_ms, "mission", &mission_str, rearm, policy)?
        {
            cursors.extend(mission_cursors);
        }
    }
    Ok(cursors)
}

pub(crate) fn rearm_decision_chain_in_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    subject_kind: &str,
    subject_id: &str,
    rearm: HumanRevisionRearmContext<'_>,
    policy: &dyn DecisionProgressPolicyPort,
) -> Result<Option<(DecisionChainRecord, Vec<EventCursor>)>, StoreError> {
    let Some(chain) =
        read_decision_chain_conn(tx, subject_kind, subject_id, MANAGER_DECISION_CATEGORY)?
    else {
        return Ok(None);
    };
    let ev_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM events WHERE event_id = ?1)",
        [rearm.revision_event_id.to_string()],
        |r| r.get(0),
    )?;
    if !ev_exists {
        return Err(StoreError::NotFound(format!(
            "événement de révision {} introuvable",
            rearm.revision_event_id
        )));
    }
    let reserved_ids = load_open_reserved_invocation_ids_tx(tx, chain.decision_chain_id)?;
    let policy_state = DecisionChainPolicyState::from_record(&chain, reserved_ids)?;
    let PolicyProgressDecision::Applied {
        rearmed,
        next_consecutive_turns,
        next_last_progress_event_id,
        next_state,
        next_revision,
    } = policy.apply_admissible_progress(
        &policy_state,
        rearm.revision_event_id,
        DecisionChainProgressKind::HumanMandateRevision,
    )?
    else {
        return Ok(None);
    };

    let changed = tx.execute(
        "UPDATE decision_chains
            SET consecutive_turns = ?1,
                state = ?2,
                last_progress_event_id = ?3,
                revision = ?4
          WHERE decision_chain_id = ?5 AND revision = ?6 AND state != 'closed'",
        params![
            i64::from(next_consecutive_turns),
            next_state.as_str(),
            next_last_progress_event_id.to_string(),
            rev_to_i64(next_revision)?,
            chain.decision_chain_id.to_string(),
            rev_to_i64(chain.revision)?,
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: chain.revision,
            expected_revision: chain.revision,
            command_id: None,
        });
    }

    let mut emitted_cursors = Vec::new();
    if rearmed || chain.state == "stalled" {
        resolve_stalled_alert_tx(tx, now_ms, chain.decision_chain_id)?;
        emitted_cursors.extend(unpark_waiting_owner_invocations_tx(
            tx,
            config,
            now_ms,
            chain.decision_chain_id,
            rearm.project_id,
        )?);
    }

    let Some(updated) =
        read_decision_chain_by_id_conn(tx, chain.decision_chain_id, rearm.project_id)?
    else {
        return Err(StoreError::InvariantViolation(
            "chaîne de décision réarmée introuvable".to_owned(),
        ));
    };
    let (_, rearm_cursor) = append_decision_chain_event_tx(
        tx,
        config,
        now_ms,
        updated.decision_chain_id,
        updated.revision,
        rearm.project_id,
        "DecisionChainRearmed",
        &json!({
            "decision_chain_id": updated.decision_chain_id,
            "subject_kind": updated.subject_kind,
            "subject_id": updated.subject_id,
            "consecutive_turns": updated.consecutive_turns,
            "cumulative_turns": updated.cumulative_turns,
            "reserved_turns": updated.reserved_turns,
            "cumulative_cost_micros": updated.cumulative_cost_micros,
            "last_progress_event_id": rearm.revision_event_id,
            "state": updated.state,
            "reason": rearm.reason,
        }),
    )?;
    emitted_cursors.push(rearm_cursor);
    Ok(Some((updated, emitted_cursors)))
}

fn close_decision_chain_for_subject_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    subject_kind: &str,
    subject_id: &str,
    project_id: Option<ProjectId>,
    reason: &str,
) -> Result<Vec<EventCursor>, StoreError> {
    let mut emitted_cursors = Vec::new();
    if let Some(chain) =
        read_decision_chain_conn(tx, subject_kind, subject_id, MANAGER_DECISION_CATEGORY)?
    {
        let next_rev = chain.revision.next();
        let changed = tx.execute(
            "UPDATE decision_chains
                SET state = 'closed',
                    revision = ?1
              WHERE decision_chain_id = ?2 AND revision = ?3 AND state != 'closed'",
            params![
                rev_to_i64(next_rev)?,
                chain.decision_chain_id.to_string(),
                rev_to_i64(chain.revision)?,
            ],
        )?;
        if changed != 1 {
            return Err(StoreError::RevisionConflict {
                current_revision: chain.revision,
                expected_revision: chain.revision,
                command_id: None,
            });
        }
        resolve_stalled_alert_tx(tx, now_ms, chain.decision_chain_id)?;
        emitted_cursors.extend(cancel_queued_invocations_for_closed_chain_tx(
            tx,
            config,
            now_ms,
            chain.decision_chain_id,
            project_id,
        )?);
        let (_, close_cursor) = append_decision_chain_event_tx(
            tx,
            config,
            now_ms,
            chain.decision_chain_id,
            next_rev,
            project_id,
            "DecisionChainClosed",
            &json!({
                "decision_chain_id": chain.decision_chain_id,
                "subject_kind": chain.subject_kind,
                "subject_id": chain.subject_id,
                "consecutive_turns": chain.consecutive_turns,
                "cumulative_turns": chain.cumulative_turns,
                "cumulative_cost_micros": chain.cumulative_cost_micros,
                "state": "closed",
                "reason": reason,
            }),
        )?;
        emitted_cursors.push(close_cursor);
    }

    if subject_kind == "goal" {
        let mut stmt = tx.prepare(
            "SELECT m.mission_id FROM missions m
               JOIN decision_chains dc ON dc.subject_kind = 'mission'
                AND dc.subject_id = m.mission_id
              WHERE m.goal_id = ?1
                AND dc.category = ?2
                AND dc.state IN ('open', 'stalled')
              ORDER BY m.mission_id ASC",
        )?;
        let open_children: Vec<String> = stmt
            .query_map(params![subject_id, MANAGER_DECISION_CATEGORY], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for child_mid in open_children {
            emitted_cursors.extend(close_decision_chain_for_subject_tx(
                tx, config, now_ms, "mission", &child_mid, project_id, reason,
            )?);
        }
    }

    Ok(emitted_cursors)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Application atomique d'une progression vérifiée depuis une commande domaine avec CAS"
)]
pub(crate) fn record_admissible_progress_in_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    subject_kind: &str,
    subject_id: &str,
    project_id: Option<ProjectId>,
    progress_event_id: Uuid,
    kind: DecisionChainProgressKind,
    reason: &str,
    policy: &dyn DecisionProgressPolicyPort,
) -> Result<Option<Vec<EventCursor>>, StoreError> {
    let Some(chain) =
        read_decision_chain_conn(tx, subject_kind, subject_id, MANAGER_DECISION_CATEGORY)?
    else {
        return Ok(None);
    };
    verify_admissible_progress_event_tx(tx, &chain, project_id, progress_event_id, Some(kind))?;
    if progress_already_credited(tx, chain.decision_chain_id, progress_event_id)? {
        return Ok(None);
    }
    let reserved_ids = load_open_reserved_invocation_ids_tx(tx, chain.decision_chain_id)?;
    let policy_state = DecisionChainPolicyState::from_record(&chain, reserved_ids)?;
    let PolicyProgressDecision::Applied {
        rearmed,
        next_consecutive_turns,
        next_last_progress_event_id,
        next_state,
        next_revision,
    } = policy.apply_admissible_progress(&policy_state, progress_event_id, kind)?
    else {
        return Ok(None);
    };

    let changed = tx.execute(
        "UPDATE decision_chains
            SET consecutive_turns = ?1,
                state = ?2,
                last_progress_event_id = ?3,
                revision = ?4
          WHERE decision_chain_id = ?5 AND revision = ?6 AND state != 'closed'",
        params![
            i64::from(next_consecutive_turns),
            next_state.as_str(),
            next_last_progress_event_id.to_string(),
            rev_to_i64(next_revision)?,
            chain.decision_chain_id.to_string(),
            rev_to_i64(chain.revision)?,
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: chain.revision,
            expected_revision: chain.revision,
            command_id: None,
        });
    }

    let mut emitted_cursors = Vec::new();
    if rearmed {
        resolve_stalled_alert_tx(tx, now_ms, chain.decision_chain_id)?;
        emitted_cursors.extend(unpark_waiting_owner_invocations_tx(
            tx,
            config,
            now_ms,
            chain.decision_chain_id,
            project_id,
        )?);
    }

    let event_name = if rearmed {
        "DecisionChainRearmed"
    } else {
        "DecisionChainProgressRecorded"
    };
    let (_, prog_cursor) = append_decision_chain_event_tx(
        tx,
        config,
        now_ms,
        chain.decision_chain_id,
        next_revision,
        project_id,
        event_name,
        &json!({
            "decision_chain_id": chain.decision_chain_id,
            "subject_kind": chain.subject_kind,
            "subject_id": chain.subject_id,
            "consecutive_turns": next_consecutive_turns,
            "cumulative_turns": chain.cumulative_turns,
            "reserved_turns": chain.reserved_turns,
            "cumulative_cost_micros": chain.cumulative_cost_micros,
            "last_progress_event_id": next_last_progress_event_id,
            "progress_kind": kind,
            "state": next_state.as_str(),
            "rearmed": rearmed,
            "reason": reason,
        }),
    )?;
    emitted_cursors.push(prog_cursor);
    Ok(Some(emitted_cursors))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Propagation atomique d'une décision d'étape (AcceptStep/RequestCorrection) aux chaînes mission et goal"
)]
pub(crate) fn record_step_decision_progress_in_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    run_id: unleash_domain::RunId,
    project_id: ProjectId,
    progress_cursor: EventCursor,
    reason: &str,
    policy: &dyn DecisionProgressPolicyPort,
) -> Result<Vec<EventCursor>, StoreError> {
    let seq_i64 = i64::try_from(progress_cursor.sequence.as_u64()).map_err(|_| {
        StoreError::InvariantViolation("séquence d'événement hors plage i64".to_owned())
    })?;
    let ev_id_str: String = tx
        .query_row(
            "SELECT event_id FROM events WHERE stream_id = ?1 AND sequence = ?2",
            params![progress_cursor.stream_id.to_string(), seq_i64],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::NotFound(format!(
                "événement de progression {}:{} introuvable",
                progress_cursor.stream_id, progress_cursor.sequence
            ))
        })?;
    let ev_id = parse_uuid(&ev_id_str)?;
    let (mission_id_str, goal_id_opt): (String, Option<String>) = tx.query_row(
        "SELECT m.mission_id, m.goal_id
           FROM workflow_runs wr
           JOIN missions m ON m.mission_id = wr.mission_id
          WHERE wr.run_id = ?1",
        [run_id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut extra = record_admissible_progress_in_tx(
        tx,
        config,
        now_ms,
        "mission",
        &mission_id_str,
        Some(project_id),
        ev_id,
        DecisionChainProgressKind::StepTransitionWithEvidence,
        reason,
        policy,
    )?
    .unwrap_or_default();
    if let Some(goal_id_str) = goal_id_opt
        && let Some(goal_cursors) = record_admissible_progress_in_tx(
            tx,
            config,
            now_ms,
            "goal",
            &goal_id_str,
            Some(project_id),
            ev_id,
            DecisionChainProgressKind::StepTransitionWithEvidence,
            reason,
            policy,
        )?
    {
        extra.extend(goal_cursors);
    }
    Ok(extra)
}

fn unpark_waiting_owner_invocations_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    decision_chain_id: Uuid,
    fallback_project_id: Option<ProjectId>,
) -> Result<Vec<EventCursor>, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let mut stmt = tx.prepare(
        "SELECT i.invocation_id, i.revision, a.project_id
           FROM invocations i
           JOIN agents a ON a.agent_id = i.agent_id
           JOIN events e ON e.event_id = i.trigger_event_id
          WHERE i.state = 'queued'
            AND i.wait_reason = 'waiting_owner'
            AND json_extract(e.payload_json, '$.decision_chain_id') = ?1
          ORDER BY i.created_at_ms ASC, i.invocation_id ASC",
    )?;
    let rows: Vec<(String, i64, Option<String>)> = stmt
        .query_map([decision_chain_id.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut cursors = Vec::with_capacity(rows.len());
    for (inv_str, rev_raw, proj_opt) in rows {
        let inv_id: InvocationId = inv_str.parse()?;
        let cur_rev = parse_non_negative_rev(rev_raw, "invocation")?;
        let next_rev = cur_rev.next();
        let proj_id = proj_opt
            .map(|s| s.parse::<ProjectId>())
            .transpose()?
            .or(fallback_project_id);
        let changed = tx.execute(
            "UPDATE invocations
                SET wait_reason = NULL,
                    revision = ?1
              WHERE invocation_id = ?2
                AND state = 'queued'
                AND wait_reason = 'waiting_owner'
                AND revision = ?3",
            params![rev_to_i64(next_rev)?, inv_str, rev_raw],
        )?;
        if changed != 1 {
            return Err(StoreError::RevisionConflict {
                current_revision: cur_rev,
                expected_revision: cur_rev,
                command_id: None,
            });
        }
        let (_, cur) = append_system_aggregate_event_tx(
            tx,
            config,
            &daemon,
            now_ms,
            "invocation",
            inv_id.as_uuid(),
            next_rev,
            proj_id,
            "InvocationWaitCleared",
            &decision_chain_id.to_string(),
            &json!({
                "invocation_id": inv_id,
                "decision_chain_id": decision_chain_id,
                "cleared_wait_reason": "waiting_owner",
            }),
        )?;
        cursors.push(cur);
    }
    Ok(cursors)
}

fn cancel_queued_invocations_for_closed_chain_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    decision_chain_id: Uuid,
    fallback_project_id: Option<ProjectId>,
) -> Result<Vec<EventCursor>, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let mut stmt = tx.prepare(
        "SELECT i.invocation_id, i.revision, a.project_id
           FROM invocations i
           JOIN agents a ON a.agent_id = i.agent_id
           JOIN events e ON e.event_id = i.trigger_event_id
          WHERE i.state = 'queued'
            AND (i.wait_reason = 'waiting_owner'
                 OR (i.admission_class = 'control' AND e.event_type = 'ManagerWakeupQueued'))
            AND json_extract(e.payload_json, '$.decision_chain_id') = ?1
          ORDER BY i.created_at_ms ASC, i.invocation_id ASC",
    )?;
    let rows: Vec<(String, i64, Option<String>)> = stmt
        .query_map([decision_chain_id.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut cursors = Vec::with_capacity(rows.len());
    for (inv_str, rev_raw, proj_opt) in rows {
        let inv_id: InvocationId = inv_str.parse()?;
        let cur_rev = parse_non_negative_rev(rev_raw, "invocation")?;
        let next_rev = cur_rev.next();
        let proj_id = proj_opt
            .map(|s| s.parse::<ProjectId>())
            .transpose()?
            .or(fallback_project_id);
        let changed = tx.execute(
            "UPDATE invocations
                SET state = 'cancelled',
                    wait_reason = NULL,
                    terminal_at_ms = COALESCE(terminal_at_ms, ?1),
                    revision = ?2
              WHERE invocation_id = ?3
                AND state = 'queued'
                AND revision = ?4",
            params![now_ms.as_i64(), rev_to_i64(next_rev)?, inv_str, rev_raw],
        )?;
        if changed != 1 {
            return Err(StoreError::RevisionConflict {
                current_revision: cur_rev,
                expected_revision: cur_rev,
                command_id: None,
            });
        }
        let (_, cur) = append_system_aggregate_event_tx(
            tx,
            config,
            &daemon,
            now_ms,
            "invocation",
            inv_id.as_uuid(),
            next_rev,
            proj_id,
            "InvocationCancelled",
            &decision_chain_id.to_string(),
            &json!({
                "invocation_id": inv_id,
                "decision_chain_id": decision_chain_id,
                "reason": "decision_chain_closed",
            }),
        )?;
        cursors.push(cur);
    }
    Ok(cursors)
}

fn load_manager_wakeup_chain_context_conn(
    conn: &Connection,
    invocation_id: InvocationId,
) -> Result<Option<ControlWakeupChainContext>, StoreError> {
    let row: Option<(String, Option<String>, String, String, String)> = conn
        .query_row(
            "SELECT i.admission_class, a.project_id, e.event_type, e.payload_json, i.agent_id
               FROM invocations i
               JOIN agents a ON a.agent_id = i.agent_id
               JOIN events e ON e.event_id = i.trigger_event_id
              WHERE i.invocation_id = ?1",
            [invocation_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((adm_class, proj_opt, event_type, payload_raw, agent_str)) = row else {
        return Ok(None);
    };
    if adm_class != "control" || event_type != "ManagerWakeupQueued" {
        return Ok(None);
    }
    let payload: Value = serde_json::from_str(&payload_raw)?;
    let proj_id = proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?;

    let explicit_chain = payload
        .get("decision_chain_id")
        .and_then(Value::as_str)
        .map(parse_uuid)
        .transpose()?;

    let (subject_kind, subject_id, category, effective_proj) = if let (Some(sk), Some(sid)) = (
        payload.get("subject_kind").and_then(Value::as_str),
        payload.get("subject_id").and_then(Value::as_str),
    ) {
        (
            sk.to_owned(),
            sid.to_owned(),
            MANAGER_DECISION_CATEGORY.to_owned(),
            proj_id,
        )
    } else if let Some(chain_id) = explicit_chain {
        let ch = read_decision_chain_by_id_conn(conn, chain_id, proj_id)?.ok_or_else(|| {
            StoreError::NotFound(format!("chaîne de décision {chain_id} introuvable"))
        })?;
        (ch.subject_kind, ch.subject_id, ch.category, proj_id)
    } else {
        let aid: AgentId = agent_str.parse()?;
        resolve_message_chain_subject_conn(conn, None, Some(aid), proj_id)?
            .unwrap_or(("agent".to_owned(), agent_str, proj_id))
            .pipe_with_category(MANAGER_DECISION_CATEGORY)
    };

    let cost_raw: i64 = conn.query_row(
        "SELECT COALESCE(
            SUM(CASE
                WHEN br.state = 'settled' THEN COALESCE(br.settled_micros, br.reserved_micros)
                WHEN br.state IN ('held', 'unknown') THEN br.reserved_micros
                ELSE 0
            END),
            0
         )
           FROM budget_reservations br
           JOIN actions a ON a.action_id = br.action_id
          WHERE a.invocation_id = ?1",
        [invocation_id.to_string()],
        |r| r.get(0),
    )?;
    let cost_micros = u64::try_from(cost_raw).map_err(|_| {
        StoreError::InvariantViolation("coût budgétaire négatif sur invocation".to_owned())
    })?;

    Ok(Some(ControlWakeupChainContext {
        subject_kind,
        subject_id,
        category,
        project_id: effective_proj,
        invocation_id,
        cost_micros,
    }))
}

trait SubjectTupleExt {
    fn pipe_with_category(self, category: &str) -> (String, String, String, Option<ProjectId>);
}

impl SubjectTupleExt for (String, String, Option<ProjectId>) {
    fn pipe_with_category(self, category: &str) -> (String, String, String, Option<ProjectId>) {
        (self.0, self.1, category.to_owned(), self.2)
    }
}

struct ControlInvocationChainContext {
    agent_str: String,
    level: String,
    proj_id: Option<ProjectId>,
    chain: DecisionChainRecord,
}

fn resolve_control_invocation_chain_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    invocation_id: InvocationId,
) -> Result<Option<ControlInvocationChainContext>, StoreError> {
    let row: Option<(String, String, Option<String>, String, String, String, String)> = tx
        .query_row(
            "SELECT i.agent_id, a.level, a.project_id, e.event_type, e.actor_ref, e.payload_json, i.admission_class
               FROM invocations i
               JOIN agents a ON a.agent_id = i.agent_id
               JOIN events e ON e.event_id = i.trigger_event_id
              WHERE i.invocation_id = ?1",
            [invocation_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((agent_str, level, proj_opt, event_type, actor_ref, payload_raw, adm_class)) = row
    else {
        return Ok(None);
    };
    if adm_class != "control" {
        return Ok(None);
    }

    let payload: Value = serde_json::from_str(&payload_raw)?;
    let explicit_chain = payload
        .get("decision_chain_id")
        .and_then(Value::as_str)
        .map(parse_uuid)
        .transpose()?;

    if explicit_chain.is_none()
        && event_type == "InvocationQueued"
        && actor_ref == "test:admission-bench"
    {
        return Ok(None);
    }

    let proj_id = proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?;
    let chain = if let Some(chain_id) = explicit_chain {
        read_decision_chain_by_id_conn(tx, chain_id, proj_id)?.ok_or_else(|| {
            StoreError::NotFound(format!("chaîne de décision {chain_id} introuvable"))
        })?
    } else if event_type == "ManagerWakeupQueued" {
        let agent_id: AgentId = agent_str.parse()?;
        let (sk, sid, resolved_proj) =
            resolve_message_chain_subject_conn(tx, None, Some(agent_id), proj_id)?
                .unwrap_or_else(|| ("agent".to_owned(), agent_str.clone(), proj_id));
        if is_subject_closed_or_terminal_tx(tx, &sk, &sid)? {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: format!(
                    "sujet {sk} {sid} déjà terminal ou chaîne close pour réveil manager"
                ),
            });
        }
        ensure_open_decision_chain_tx(
            tx,
            config,
            &sk,
            &sid,
            MANAGER_DECISION_CATEGORY,
            resolved_proj,
        )?
    } else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "invocation control {invocation_id} ({event_type}) sans decision_chain_id valide"
            ),
        });
    };

    Ok(Some(ControlInvocationChainContext {
        agent_str,
        level,
        proj_id,
        chain,
    }))
}

/// Vérifie et réserve un tour sur la chaîne de décision avant l'admission d'une invocation
/// de contrôle manager (`admission::commit_selection`).
///
/// Retourne `Ok(None)` uniquement pour les invocations non-control ou les bancs `test:admission-bench`
/// antérieurs aux chaînes de décision.
pub(crate) fn reserve_decision_chain_turn_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    invocation_id: InvocationId,
) -> Result<Option<DecisionChainReservationOutcome>, StoreError> {
    let Some(ControlInvocationChainContext {
        agent_str,
        level,
        proj_id,
        chain,
    }) = resolve_control_invocation_chain_tx(tx, config, invocation_id)?
    else {
        return Ok(None);
    };

    let leader_level = parse_agent_level_str(&level)?;
    let reserved_ids = load_open_reserved_invocation_ids_tx(tx, chain.decision_chain_id)?;
    let policy_state = DecisionChainPolicyState::from_record(&chain, reserved_ids)?;
    let policy = active_progress_policy();

    match policy.try_reserve_turn(&policy_state, invocation_id, leader_level)? {
        PolicyReserveDecision::AlreadyReserved => Ok(Some(
            DecisionChainReservationOutcome::AlreadyReserved(chain),
        )),
        PolicyReserveDecision::Stalled {
            newly_stalled,
            next_revision,
        } => {
            let _ = stall_decision_chain_tx(
                tx,
                config,
                now_ms,
                &chain,
                proj_id,
                newly_stalled,
                next_revision,
            )?;
            let stalled = read_decision_chain_by_id_conn(tx, chain.decision_chain_id, proj_id)?
                .ok_or_else(|| {
                    StoreError::InvariantViolation(
                        "chaîne de décision introuvable après blocage".to_owned(),
                    )
                })?;
            Ok(Some(DecisionChainReservationOutcome::Stalled(stalled)))
        }
        PolicyReserveDecision::Reserved {
            next_reserved_turns,
            next_revision,
        } => {
            let changed = tx.execute(
                "UPDATE decision_chains
                    SET reserved_turns = ?1, revision = ?2
                  WHERE decision_chain_id = ?3 AND state = 'open' AND revision = ?4",
                params![
                    i64::from(next_reserved_turns),
                    rev_to_i64(next_revision)?,
                    chain.decision_chain_id.to_string(),
                    rev_to_i64(chain.revision)?,
                ],
            )?;
            if changed != 1 {
                return Err(StoreError::RevisionConflict {
                    current_revision: chain.revision,
                    expected_revision: chain.revision,
                    command_id: None,
                });
            }
            let updated = read_decision_chain_by_id_conn(tx, chain.decision_chain_id, proj_id)?
                .ok_or_else(|| {
                    StoreError::InvariantViolation(
                        "chaîne de décision introuvable après réserve".to_owned(),
                    )
                })?;
            let _ = append_decision_chain_event_tx(
                tx,
                config,
                now_ms,
                updated.decision_chain_id,
                updated.revision,
                proj_id,
                "DecisionChainTurnReserved",
                &json!({
                    "decision_chain_id": updated.decision_chain_id,
                    "invocation_id": invocation_id,
                    "agent_id": agent_str,
                    "agent_level": level,
                    "consecutive_turns": updated.consecutive_turns,
                    "cumulative_turns": updated.cumulative_turns,
                    "reserved_turns": updated.reserved_turns,
                    "cumulative_cost_micros": updated.cumulative_cost_micros,
                    "state": updated.state,
                }),
            )?;
            Ok(Some(DecisionChainReservationOutcome::Reserved(updated)))
        }
    }
}

fn load_open_reserved_invocation_ids_tx(
    conn: &Connection,
    decision_chain_id: Uuid,
) -> Result<BTreeSet<InvocationId>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT json_extract(r.payload_json, '$.invocation_id')
           FROM events r
          WHERE r.aggregate_type = 'decision_chain'
            AND r.aggregate_id = ?1
            AND r.event_type = 'DecisionChainTurnReserved'
            AND NOT EXISTS (
                SELECT 1
                  FROM decision_chain_turns f
                 WHERE f.decision_chain_id = ?1
                   AND f.invocation_id = json_extract(r.payload_json, '$.invocation_id')
            )",
    )?;
    let raw_ids: Vec<Option<String>> = stmt
        .query_map([decision_chain_id.to_string()], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut set = BTreeSet::new();
    for raw in raw_ids.into_iter().flatten() {
        set.insert(raw.parse::<InvocationId>()?);
    }
    Ok(set)
}

struct PendingMessageRow {
    message_id: Uuid,
    created_at_ms: i64,
    project_id: Option<ProjectId>,
    mission_id: Option<MissionId>,
    subject_kind: String,
    subject_id: String,
    recipient_agent_id: Option<AgentId>,
    causation_event_id: Option<Uuid>,
}

struct PendingMailboxRow {
    mailbox_item_id: Uuid,
    recipient_agent_id: AgentId,
    event_id: Uuid,
    wake_rule: String,
    coalescing_key: Option<String>,
    project_id: Option<ProjectId>,
    payload_raw: String,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct WakeupGroupKey {
    subject_kind: String,
    subject_id: String,
    recipient_agent_id: AgentId,
}

#[derive(Default)]
struct WakeupGroup {
    first_message_ms: Option<i64>,
    project_id: Option<ProjectId>,
    mission_id: Option<MissionId>,
    message_ids: Vec<Uuid>,
    mailbox_item_ids: Vec<Uuid>,
    source_event_ids: Vec<Uuid>,
    coalesce_inputs: Vec<WakeupCoalesceInput>,
}

fn agent_has_non_terminal_invocation_tx(
    conn: &Connection,
    agent_id: AgentId,
) -> Result<bool, StoreError> {
    let active: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM invocations
             WHERE agent_id = ?1 AND state NOT IN ('completed', 'failed', 'cancelled')
         )",
        [agent_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(active)
}

fn subject_chain_blocks_wakeup_tx(
    conn: &Connection,
    mission_id: Option<MissionId>,
    recipient_agent_id: AgentId,
    project_id: Option<ProjectId>,
) -> Result<bool, StoreError> {
    if let Some(mid) = mission_id
        && mission_has_forbidden_active_run_tx(conn, mid)?
    {
        return Ok(true);
    }
    let (sk, sid, _) =
        resolve_message_chain_subject_conn(conn, mission_id, Some(recipient_agent_id), project_id)?
            .unwrap_or_else(|| {
                (
                    "agent".to_owned(),
                    recipient_agent_id.to_string(),
                    project_id,
                )
            });
    if is_subject_closed_or_terminal_tx(conn, &sk, &sid)? {
        return Ok(true);
    }
    if let Some(chain) = read_decision_chain_conn(conn, &sk, &sid, MANAGER_DECISION_CATEGORY)?
        && (chain.state == "stalled"
            || chain.consecutive_turns.saturating_add(chain.reserved_turns)
                >= chain.max_no_progress_turns)
    {
        return Ok(true);
    }
    Ok(false)
}

fn precheck_any_wakeup_enqueue_candidate(
    conn: &Connection,
    pending_messages: &[PendingMessageRow],
    pending_mailbox: &[PendingMailboxRow],
) -> Result<bool, StoreError> {
    let mut msg_events: BTreeSet<Uuid> = BTreeSet::new();
    for msg in pending_messages {
        if let Some(ev) = msg.causation_event_id {
            msg_events.insert(ev);
        }
        let resolved_mission = resolve_message_mission_opt(msg)?;
        let Some(recipient_id) =
            resolve_wakeup_target_agent_tx(conn, msg.recipient_agent_id, resolved_mission)?
        else {
            continue;
        };
        if agent_has_non_terminal_invocation_tx(conn, recipient_id)? {
            continue;
        }
        if subject_chain_blocks_wakeup_tx(conn, resolved_mission, recipient_id, msg.project_id)? {
            continue;
        }
        return Ok(true);
    }

    for mb in pending_mailbox {
        if mb.wake_rule != "wake_eligible"
            || msg_events.contains(&mb.event_id)
            || mailbox_row_coalesce_kind(mb) == WakeupCoalesceKind::OrdinaryLog
        {
            continue;
        }
        let Some(ag) = read_hierarchy_agent_optional_tx(conn, mb.recipient_agent_id)? else {
            continue;
        };
        if !matches!(ag.level.as_str(), "N+1" | "N+2")
            || !matches!(ag.state.as_str(), "dormant" | "eligible" | "active")
        {
            continue;
        }
        if agent_has_non_terminal_invocation_tx(conn, mb.recipient_agent_id)? {
            continue;
        }
        let payload_val: Value = serde_json::from_str(&mb.payload_raw)?;
        let parsed_mid = payload_val
            .get("mission_id")
            .and_then(Value::as_str)
            .map(str::parse::<MissionId>)
            .transpose()?;
        if subject_chain_blocks_wakeup_tx(
            conn,
            parsed_mid,
            mb.recipient_agent_id,
            mb.project_id.or(ag.project_id),
        )? {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

fn resolve_message_mission_opt(msg: &PendingMessageRow) -> Result<Option<MissionId>, StoreError> {
    match msg.mission_id {
        Some(mid) => Ok(Some(mid)),
        None if msg.subject_kind == "mission" => Ok(Some(msg.subject_id.parse::<MissionId>()?)),
        None => Ok(None),
    }
}

fn mailbox_row_coalesce_kind(mb: &PendingMailboxRow) -> WakeupCoalesceKind {
    match mb.coalescing_key.as_deref() {
        Some("ordinary_log" | "heartbeat" | "log") => WakeupCoalesceKind::OrdinaryLog,
        Some("blocking_incident") => WakeupCoalesceKind::BlockingIncident,
        Some("correction_available") => WakeupCoalesceKind::CorrectionAvailable,
        Some("priority_conflict") => WakeupCoalesceKind::PriorityConflict,
        Some("mandate_revision") => WakeupCoalesceKind::MandateRevision,
        _ => WakeupCoalesceKind::HumanMessage,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Consommation transactionnelle atomique des réveils managers et attestation dans le pool global"
)]
fn tx_consume_pending_manager_wakeups(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    staged_manifest: Option<&StagedCasObject>,
    policy: &dyn DecisionProgressPolicyPort,
) -> Result<(ManagerWakeupBatchSummary, bool, bool), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if daemon.mode != DaemonMode::Ready {
        return Ok((ManagerWakeupBatchSummary::default(), false, false));
    }

    let pending_messages = load_pending_messages_tx(tx)?;
    let pending_mailbox = load_pending_mailbox_tx(tx)?;
    if pending_messages.is_empty() && pending_mailbox.is_empty() {
        return Ok((ManagerWakeupBatchSummary::default(), false, false));
    }
    if staged_manifest.is_none()
        && precheck_any_wakeup_enqueue_candidate(tx, &pending_messages, &pending_mailbox)?
    {
        return Ok((ManagerWakeupBatchSummary::default(), false, true));
    }

    let mut message_recipients_by_event: BTreeMap<Uuid, AgentId> = BTreeMap::new();
    for msg in &pending_messages {
        if let (Some(ev_id), Some(recipient)) = (msg.causation_event_id, msg.recipient_agent_id) {
            message_recipients_by_event.insert(ev_id, recipient);
        }
    }

    let mut groups: BTreeMap<WakeupGroupKey, WakeupGroup> = BTreeMap::new();
    let mut arrival: BTreeMap<AgentId, std::collections::VecDeque<WakeupGroupKey>> =
        BTreeMap::new();
    let mut non_waking_messages = Vec::new();
    let mut deferred_events = BTreeSet::new();

    for msg in pending_messages {
        let resolved_mission = resolve_message_mission_opt(&msg)?;
        let target_agent =
            resolve_wakeup_target_agent_tx(tx, msg.recipient_agent_id, resolved_mission)?;
        let Some(recipient_agent_id) = target_agent else {
            non_waking_messages.push(msg.message_id);
            continue;
        };
        if let Some(event_id) = msg.causation_event_id {
            let _ = message_recipients_by_event.insert(event_id, recipient_agent_id);
        }
        let (sk, sid, eff_proj) = resolve_message_chain_subject_conn(
            tx,
            resolved_mission,
            Some(recipient_agent_id),
            msg.project_id,
        )?
        .unwrap_or_else(|| {
            (
                "agent".to_owned(),
                recipient_agent_id.to_string(),
                msg.project_id,
            )
        });
        let key = WakeupGroupKey {
            subject_kind: sk,
            subject_id: sid,
            recipient_agent_id,
        };
        let group = groups.entry(key.clone()).or_default();
        if group.message_ids.is_empty() {
            arrival
                .entry(recipient_agent_id)
                .or_default()
                .push_back(key);
        }
        if group.project_id.is_none() {
            group.project_id = eff_proj;
        }
        if group.mission_id.is_none() {
            group.mission_id = resolved_mission;
        }
        let start = group.first_message_ms.get_or_insert(msg.created_at_ms);
        if msg.created_at_ms.saturating_sub(*start) > 2_000 {
            if let Some(event) = msg.causation_event_id {
                let _ = deferred_events.insert(event);
            }
            continue;
        }
        group.message_ids.push(msg.message_id);
        let ev_id = msg.causation_event_id.unwrap_or(msg.message_id);
        group.source_event_ids.push(ev_id);
        group.coalesce_inputs.push(WakeupCoalesceInput {
            event_id: ev_id,
            kind: WakeupCoalesceKind::HumanMessage,
            coalescing_key: None,
        });
    }

    for mb in pending_mailbox {
        if deferred_events.contains(&mb.event_id) {
            continue;
        }
        if mb.wake_rule != "wake_eligible" {
            mark_mailbox_state_tx(tx, mb.mailbox_item_id, "delivered")?;
            continue;
        }
        // ADR-12 : un message humain adressé à N+1 reste visible dans la mailbox N+2
        // sans provoquer un deuxième réveil LLM concurrent du destinataire direct.
        if let Some(primary) = message_recipients_by_event.get(&mb.event_id)
            && *primary != mb.recipient_agent_id
        {
            mark_mailbox_state_tx(tx, mb.mailbox_item_id, "delivered")?;
            continue;
        }
        if let Some(primary) = message_recipients_by_event.get(&mb.event_id)
            && *primary == mb.recipient_agent_id
            && let Some((_, group)) = groups.iter_mut().find(|(key, group)| {
                key.recipient_agent_id == mb.recipient_agent_id
                    && group.source_event_ids.contains(&mb.event_id)
            })
        {
            group.mailbox_item_ids.push(mb.mailbox_item_id);
            continue;
        }
        let payload_val: Value = serde_json::from_str(&mb.payload_raw)?;
        let parsed_mid = payload_val
            .get("mission_id")
            .and_then(Value::as_str)
            .map(str::parse::<MissionId>)
            .transpose()?;
        let Some(agent_info) = read_hierarchy_agent_optional_tx(tx, mb.recipient_agent_id)? else {
            mark_mailbox_state_tx(tx, mb.mailbox_item_id, "processed")?;
            continue;
        };
        if !matches!(agent_info.level.as_str(), "N+1" | "N+2")
            || !matches!(agent_info.state.as_str(), "dormant" | "eligible" | "active")
        {
            mark_mailbox_state_tx(tx, mb.mailbox_item_id, "processed")?;
            continue;
        }
        let (sk, sid, eff_proj) = resolve_message_chain_subject_conn(
            tx,
            parsed_mid,
            Some(mb.recipient_agent_id),
            mb.project_id.or(agent_info.project_id),
        )?
        .unwrap_or_else(|| {
            (
                "agent".to_owned(),
                mb.recipient_agent_id.to_string(),
                mb.project_id.or(agent_info.project_id),
            )
        });
        let key = WakeupGroupKey {
            subject_kind: sk,
            subject_id: sid,
            recipient_agent_id: mb.recipient_agent_id,
        };
        let kind = mailbox_row_coalesce_kind(&mb);
        let group = groups.entry(key).or_default();
        if group.project_id.is_none() {
            group.project_id = eff_proj;
        }
        if group.mission_id.is_none() {
            group.mission_id = parsed_mid;
        }
        group.mailbox_item_ids.push(mb.mailbox_item_id);
        group.source_event_ids.push(mb.event_id);
        group.coalesce_inputs.push(WakeupCoalesceInput {
            event_id: mb.event_id,
            kind,
            coalescing_key: mb.coalescing_key,
        });
    }

    for msg_id in non_waking_messages {
        tx.execute(
            "UPDATE conversation_messages SET needs_processing = 0 WHERE message_id = ?1",
            [msg_id.to_string()],
        )?;
    }

    let mut summary = ManagerWakeupBatchSummary::default();
    let mut newly_queued_for_obs: Vec<(InvocationId, Sha256Digest)> = Vec::new();
    let mut cas_published = false;
    let mut manifest_hash_opt: Option<Sha256Digest> = None;

    // Préserver les autres positions et classer les demandes humaines
    // du même destinataire selon la première arrivée de chaque groupe (`FIAB-1561`).
    let ordered: Vec<_> = groups
        .iter()
        .map(|(key, group)| {
            if group.message_ids.is_empty() {
                return key.clone();
            }
            arrival
                .get_mut(&key.recipient_agent_id)
                .and_then(std::collections::VecDeque::pop_front)
                .unwrap_or_else(|| key.clone())
        })
        .collect();
    for key in ordered {
        let Some(group) = groups.remove(&key) else {
            continue;
        };
        let coalesced = policy.coalesce_wakeups(&group.coalesce_inputs)?;
        if !coalesced.requires_immediate_wake {
            for msg_id in &group.message_ids {
                tx.execute(
                    "UPDATE conversation_messages SET needs_processing = 0 WHERE message_id = ?1",
                    [msg_id.to_string()],
                )?;
            }
            for mb_id in &group.mailbox_item_ids {
                mark_mailbox_state_tx(tx, *mb_id, "delivered")?;
            }
            continue;
        }

        let forbidden = if let Some(mid) = group.mission_id {
            mission_has_forbidden_active_run_tx(tx, mid)?
        } else {
            false
        };
        if forbidden {
            clear_group_messages_and_mailbox_tx(tx, &group, None)?;
            continue;
        }

        if is_subject_closed_or_terminal_tx(tx, &key.subject_kind, &key.subject_id)? {
            clear_group_messages_and_mailbox_tx(tx, &group, None)?;
            continue;
        }

        if agent_has_non_terminal_invocation_tx(tx, key.recipient_agent_id)? {
            // Laisser en attente tant qu'une invocation de cet agent est encore active.
            continue;
        }

        let chain = ensure_open_decision_chain_tx(
            tx,
            config,
            &key.subject_kind,
            &key.subject_id,
            MANAGER_DECISION_CATEGORY,
            group.project_id,
        )?;
        let reserved_ids = load_open_reserved_invocation_ids_tx(tx, chain.decision_chain_id)?;
        let policy_state = DecisionChainPolicyState::from_record(&chain, reserved_ids)?;
        if let PolicyStallDecision::Stalled {
            newly_stalled,
            next_revision,
        } = policy.check_stall(&policy_state)?
        {
            if let Some(cursor) = stall_decision_chain_tx(
                tx,
                config,
                now_ms,
                &chain,
                group.project_id,
                newly_stalled,
                next_revision,
            )? {
                summary.latest_event_cursor = Some(cursor);
                summary.emitted_event_cursors.push(cursor);
            }
            summary.stalled_chains.push(chain.decision_chain_id);
            clear_group_messages_and_mailbox_tx(tx, &group, None)?;
            continue;
        }

        let Some(agent_info) = read_hierarchy_agent_optional_tx(tx, key.recipient_agent_id)? else {
            clear_group_messages_and_mailbox_tx(tx, &group, None)?;
            continue;
        };
        if !matches!(agent_info.level.as_str(), "N+1" | "N+2")
            || !matches!(agent_info.state.as_str(), "dormant" | "eligible" | "active")
        {
            clear_group_messages_and_mailbox_tx(tx, &group, None)?;
            continue;
        }

        let Some(staged_obj) = staged_manifest else {
            return Ok((ManagerWakeupBatchSummary::default(), false, true));
        };

        if agent_info.state == "dormant" {
            let next_ag_rev = agent_info.revision.next();
            let changed = tx.execute(
                "UPDATE agents SET state = 'eligible', revision = ?1
                  WHERE agent_id = ?2 AND state = 'dormant' AND revision = ?3",
                params![
                    rev_to_i64(next_ag_rev)?,
                    key.recipient_agent_id.to_string(),
                    rev_to_i64(agent_info.revision)?,
                ],
            )?;
            if changed != 1 {
                return Err(StoreError::RevisionConflict {
                    current_revision: agent_info.revision,
                    expected_revision: agent_info.revision,
                    command_id: None,
                });
            }
            let (_, ag_cursor) = append_system_aggregate_event_tx(
                tx,
                config,
                &daemon,
                now_ms,
                "agent",
                key.recipient_agent_id.as_uuid(),
                next_ag_rev,
                agent_info.project_id,
                "AgentStateChanged",
                &chain.decision_chain_id.to_string(),
                &json!({
                    "agent_id": key.recipient_agent_id,
                    "previous_state": "dormant",
                    "state": "eligible",
                    "decision_chain_id": chain.decision_chain_id,
                }),
            )?;
            summary.latest_event_cursor = Some(ag_cursor);
            summary.emitted_event_cursors.push(ag_cursor);
        }

        let session_id =
            ensure_open_session_for_agent_tx(tx, config, now_ms, key.recipient_agent_id)?;
        let manifest_hash = if let Some(h) = manifest_hash_opt {
            h
        } else {
            ensure_wakeup_observer_principal_tx(tx, now_ms)?;
            let h = publish_staged_cas_tx(tx, config, now_ms, staged_obj)?;
            cas_published = true;
            manifest_hash_opt = Some(h);
            h
        };

        let inv_id = InvocationId::from_uuid(config.id_generator.new_uuid());
        let manifest_id = config.id_generator.new_uuid();
        let bundle_hash = canonical_sha256(&json!({
            "kind": "manager_wakeup_bundle",
            "invocation_id": inv_id,
            "decision_chain_id": chain.decision_chain_id,
        }))?;
        tx.execute(
            "INSERT INTO context_manifests(
                manifest_id, session_id, parent_manifest_id, base_session_revision,
                content_hash, schema_version, created_at_ms
             ) VALUES(?1, ?2, NULL, 0, ?3, 1, ?4)",
            params![
                manifest_id.to_string(),
                session_id,
                manifest_hash.as_prefixed_str(),
                now_ms.as_i64(),
            ],
        )?;
        let scope_id = group
            .mission_id
            .map_or_else(|| key.subject_id.clone(), |m| m.to_string());
        tx.execute(
            "INSERT INTO effective_bundles(
                bundle_hash, schema_version, role_version_id, workflow_version_id,
                requested_model_profile_version_id, allowed_model_policy_hash,
                initial_context_manifest_id, scope_id, scope_revision, content_object_hash
             ) VALUES(?1, 1, 'role.manager@1', NULL, 'model.manager@1', ?2, ?3, ?4, 0, ?2)",
            params![
                bundle_hash.as_prefixed_str(),
                manifest_hash.as_prefixed_str(),
                manifest_id.to_string(),
                scope_id,
            ],
        )?;

        let (trigger_event_id, trigger_cursor) = append_invocation_wakeup_event_tx(
            tx,
            config,
            &daemon,
            now_ms,
            inv_id,
            agent_info.project_id,
            &json!({
                "decision_chain_id": chain.decision_chain_id,
                "subject_kind": key.subject_kind,
                "subject_id": key.subject_id,
                "mission_id": group.mission_id,
                "recipient_agent_id": key.recipient_agent_id,
                "message_ids": group.message_ids,
                "mailbox_item_ids": group.mailbox_item_ids,
                "urgent_event_ids": coalesced.urgent_event_ids,
                "coalesced_log_event_ids": coalesced.coalesced_log_event_ids,
                "coalesced_event_ids": group.source_event_ids,
            }),
        )?;
        summary.latest_event_cursor = Some(trigger_cursor);
        summary.emitted_event_cursors.push(trigger_cursor);

        tx.execute(
            "INSERT INTO invocations(
                invocation_id, agent_id, session_id, parent_invocation_id, trigger_event_id,
                task_id, run_id, step_id, effective_bundle_hash, context_manifest_id,
                state, wait_reason, admission_class, revision, created_at_ms, queued_at_ms
             ) VALUES(?1, ?2, ?3, NULL, ?4, NULL, NULL, NULL, ?5, ?6, 'queued', NULL, 'control', 1, ?7, ?7)",
            params![
                inv_id.to_string(),
                key.recipient_agent_id.to_string(),
                session_id,
                trigger_event_id.to_string(),
                bundle_hash.as_prefixed_str(),
                manifest_id.to_string(),
                now_ms.as_i64(),
            ],
        )?;

        clear_group_messages_and_mailbox_tx(tx, &group, Some(inv_id))?;
        summary.queued_invocations.push(inv_id);
        newly_queued_for_obs.push((inv_id, manifest_hash));
    }

    if !newly_queued_for_obs.is_empty() {
        let source_revision = read_admission_source_revision_conn(tx)?;
        for (inv_id, manifest_hash) in newly_queued_for_obs {
            let evidence_id = config.id_generator.new_uuid();
            record_eligibility(
                tx,
                now_ms,
                &AdmissionEligibilityObservation {
                    evidence_id,
                    observer_principal_id: MANAGER_WAKEUP_OBSERVER_PRINCIPAL.to_owned(),
                    object_hash: manifest_hash,
                    unit: AdmissionUnit::Invocation(inv_id),
                    unit_revision: Revision::new(1),
                    source_revision,
                    authority_generation: daemon.authority_generation,
                    daemon_epoch: daemon.daemon_epoch,
                    valid_until: TimestampMs::new(now_ms.as_i64().saturating_add(60_000)),
                    urgency: AdmissionUrgency::UrgentControl,
                },
            )?;
        }
    }

    Ok((summary, cas_published, false))
}

fn load_pending_messages_tx(conn: &Connection) -> Result<Vec<PendingMessageRow>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT cm.message_id, c.project_id, c.mission_id, c.subject_kind, c.subject_id,
                cm.recipient_agent_id, cm.causation_event_id, cm.created_at_ms
           FROM conversation_messages cm
           JOIN conversations c ON c.conversation_id = cm.conversation_id
          WHERE cm.needs_processing = 1
            AND cm.scheduled_invocation_id IS NULL
          ORDER BY cm.created_at_ms ASC, cm.message_id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, i64>(7)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (msg_id, proj, miss, sk, sid, rec, cause, created_at_ms) = row?;
        out.push(PendingMessageRow {
            created_at_ms,
            message_id: parse_uuid(&msg_id)?,
            project_id: proj.map(|s| s.parse::<ProjectId>()).transpose()?,
            mission_id: miss.map(|s| s.parse::<MissionId>()).transpose()?,
            subject_kind: sk,
            subject_id: sid,
            recipient_agent_id: rec.map(|s| s.parse::<AgentId>()).transpose()?,
            causation_event_id: cause.as_deref().map(parse_uuid).transpose()?,
        });
    }
    Ok(out)
}

fn load_pending_mailbox_tx(conn: &Connection) -> Result<Vec<PendingMailboxRow>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT mi.mailbox_item_id, mi.recipient_agent_id, mi.event_id,
                mi.wake_rule, mi.coalescing_key, e.project_id, e.payload_json
           FROM mailbox_items mi
           JOIN events e ON e.event_id = mi.event_id
          WHERE mi.state = 'pending'
          ORDER BY e.sequence ASC, mi.mailbox_item_id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, String>(6)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (mb_id, rec, ev_id, wake_rule, coal_key, proj, payload_raw) = row?;
        out.push(PendingMailboxRow {
            mailbox_item_id: parse_uuid(&mb_id)?,
            recipient_agent_id: rec.parse()?,
            event_id: parse_uuid(&ev_id)?,
            wake_rule,
            coalescing_key: coal_key,
            project_id: proj.map(|s| s.parse::<ProjectId>()).transpose()?,
            payload_raw,
        });
    }
    Ok(out)
}

fn resolve_wakeup_target_agent_tx(
    conn: &Connection,
    explicit_recipient: Option<AgentId>,
    mission_id: Option<MissionId>,
) -> Result<Option<AgentId>, StoreError> {
    let candidate = if let Some(aid) = explicit_recipient {
        Some(aid)
    } else if let Some(mid) = mission_id {
        let m = read_mission_conn(conn, mid)?;
        m.leader_agent_id.or(m.owner_agent_id)
    } else {
        None
    };
    let Some(aid) = candidate else {
        return Ok(None);
    };
    let Some(agent) = read_hierarchy_agent_optional_tx(conn, aid)? else {
        return Ok(None);
    };
    if matches!(agent.level.as_str(), "N+1" | "N+2")
        && matches!(agent.state.as_str(), "dormant" | "eligible" | "active")
    {
        Ok(Some(aid))
    } else {
        Ok(None)
    }
}

fn clear_group_messages_and_mailbox_tx(
    tx: &Transaction<'_>,
    group: &WakeupGroup,
    invocation_id: Option<InvocationId>,
) -> Result<(), StoreError> {
    let inv_str = invocation_id.map(|id| id.to_string());
    for msg_id in &group.message_ids {
        tx.execute(
            "UPDATE conversation_messages
                SET needs_processing = 0,
                    scheduled_invocation_id = ?1
              WHERE message_id = ?2",
            params![inv_str, msg_id.to_string()],
        )?;
    }
    for mb_id in &group.mailbox_item_ids {
        mark_mailbox_state_tx(tx, *mb_id, "processed")?;
    }
    Ok(())
}

fn mark_mailbox_state_tx(
    tx: &Transaction<'_>,
    mailbox_item_id: Uuid,
    state: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE mailbox_items
            SET state = ?1, revision = revision + 1
          WHERE mailbox_item_id = ?2",
        params![state, mailbox_item_id.to_string()],
    )?;
    Ok(())
}

fn ensure_open_session_for_agent_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    agent_id: AgentId,
) -> Result<String, StoreError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT session_id FROM sessions WHERE agent_id = ?1 AND state = 'open' LIMIT 1",
            [agent_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(sid) = existing {
        return Ok(sid);
    }
    let session_id = config.id_generator.new_session_id().to_string();
    tx.execute(
        "INSERT INTO sessions(session_id, agent_id, revision, state, created_at_ms)
         VALUES(?1, ?2, 0, 'open', ?3)",
        params![session_id, agent_id.to_string(), now_ms.as_i64()],
    )?;
    Ok(session_id)
}

fn ensure_wakeup_observer_principal_tx(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
) -> Result<(), StoreError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM principals
             WHERE principal_id = ?1
               AND principal_kind = 'system'
               AND actor_id = ?1
               AND state = 'active'
         )",
        [MANAGER_WAKEUP_OBSERVER_PRINCIPAL],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES(?1, 'system', ?1, 'active', ?2)
         ON CONFLICT(principal_id) DO UPDATE SET
           principal_kind = 'system',
           actor_id = ?1,
           state = 'active'",
        params![MANAGER_WAKEUP_OBSERVER_PRINCIPAL, now_ms.as_i64()],
    )?;
    Ok(())
}

/// Rafraîchit, dans la même transaction writer et au `admission_source_clock` courant,
/// les observations d'éligibilité manquantes ou décalées des réveils managers en file.
pub(crate) fn refresh_queued_manager_wakeup_eligibility_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now_ms: TimestampMs,
    allow_principal_insert: bool,
) -> Result<bool, StoreError> {
    if daemon.mode != DaemonMode::Ready {
        return Ok(false);
    }
    let queued: Vec<(String, i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT i.invocation_id, i.revision, m.content_hash
               FROM invocations i
               JOIN context_manifests m ON m.manifest_id = i.context_manifest_id
               JOIN events e ON e.event_id = i.trigger_event_id
              WHERE i.state = 'queued'
                AND i.wait_reason IS NULL
                AND i.admission_class = 'control'
                AND e.event_type = 'ManagerWakeupQueued'
              ORDER BY i.queued_at_ms ASC, i.invocation_id ASC",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?
    };
    if queued.is_empty() {
        return Ok(false);
    }
    if allow_principal_insert {
        ensure_wakeup_observer_principal_tx(tx, now_ms)?;
    } else {
        let has_principal: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM principals
                 WHERE principal_id = ?1 AND principal_kind IN ('service', 'system') AND state = 'active'
             )",
            [MANAGER_WAKEUP_OBSERVER_PRINCIPAL],
            |r| r.get(0),
        )?;
        if !has_principal {
            return Ok(false);
        }
    }
    let source_revision = read_admission_source_revision_conn(tx)?;
    let mut refreshed = false;
    for (inv_str, rev_raw, hash_str) in queued {
        let invocation_id: InvocationId = inv_str.parse()?;
        let rev_u64 = u64::try_from(rev_raw).map_err(|_| {
            StoreError::InvariantViolation("révision invocation négative".to_owned())
        })?;
        let unit_revision = Revision::new(rev_u64);
        let unit = AdmissionUnit::Invocation(invocation_id);
        let binding =
            crate::admission::eligibility_binding(unit, unit_revision, daemon, source_revision);
        if crate::admission::current_eligibility(tx, &binding, now_ms)?.is_some_and(|obs| {
            crate::admission::verified_evidence_producer(tx, obs.evidence, &binding).is_ok()
        }) {
            continue;
        }
        let object_hash = hash_str.parse::<Sha256Digest>()?;
        let evidence_id = config.id_generator.new_uuid();
        record_eligibility(
            tx,
            now_ms,
            &AdmissionEligibilityObservation {
                evidence_id,
                observer_principal_id: MANAGER_WAKEUP_OBSERVER_PRINCIPAL.to_owned(),
                object_hash,
                unit,
                unit_revision,
                source_revision,
                authority_generation: daemon.authority_generation,
                daemon_epoch: daemon.daemon_epoch,
                valid_until: TimestampMs::new(now_ms.as_i64().saturating_add(60_000)),
                urgency: AdmissionUrgency::UrgentControl,
            },
        )?;
        refreshed = true;
    }
    Ok(refreshed)
}

fn read_admission_source_revision_conn(conn: &Connection) -> Result<Revision, StoreError> {
    let val: i64 = conn.query_row(
        "SELECT revision FROM admission_source_clock WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    parse_non_negative_rev(val, "admission_source_clock")
}

pub(crate) fn resolve_message_chain_subject_conn(
    conn: &Connection,
    mission_id: Option<MissionId>,
    recipient_agent_id: Option<AgentId>,
    project_id: Option<ProjectId>,
) -> Result<Option<(String, String, Option<ProjectId>)>, StoreError> {
    if let Some(mid) = mission_id {
        let proj_str: Option<String> = conn
            .query_row(
                "SELECT project_id FROM missions WHERE mission_id = ?1",
                [mid.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let effective_proj = proj_str
            .map(|s| s.parse::<ProjectId>())
            .transpose()?
            .or(project_id);
        return Ok(Some((
            "mission".to_owned(),
            mid.to_string(),
            effective_proj,
        )));
    }
    if let Some(aid) = recipient_agent_id {
        let mut stmt = conn.prepare(
            "SELECT mission_id, project_id FROM missions
              WHERE state NOT IN ('succeeded', 'failed', 'cancelled')
                AND (leader_agent_id = ?1 OR owner_agent_id = ?1)
              ORDER BY mission_id ASC
              LIMIT 2",
        )?;
        let direct_missions: Vec<(String, String)> = stmt
            .query_map([aid.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        if let [(mid_str, proj_str)] = direct_missions.as_slice() {
            let proj = proj_str.parse::<ProjectId>()?;
            return Ok(Some(("mission".to_owned(), mid_str.clone(), Some(proj))));
        }
        if direct_missions.is_empty() {
            let mut stmt_assign = conn.prepare(
                "SELECT DISTINCT m.mission_id, m.project_id
                   FROM mission_assignments ma
                   JOIN missions m ON m.mission_id = ma.mission_id
                  WHERE ma.agent_id = ?1
                    AND ma.state = 'active'
                    AND m.state NOT IN ('succeeded', 'failed', 'cancelled')
                  ORDER BY m.mission_id ASC
                  LIMIT 2",
            )?;
            let assigned: Vec<(String, String)> = stmt_assign
                .query_map([aid.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            if let [(mid_str, proj_str)] = assigned.as_slice() {
                let proj = proj_str.parse::<ProjectId>()?;
                return Ok(Some(("mission".to_owned(), mid_str.clone(), Some(proj))));
            }
        }
        let resolved_proj = if project_id.is_some() {
            project_id
        } else {
            read_hierarchy_agent_optional_tx(conn, aid)?.and_then(|a| a.project_id)
        };
        return Ok(Some(("agent".to_owned(), aid.to_string(), resolved_proj)));
    }
    Ok(None)
}

fn is_subject_closed_or_terminal_tx(
    conn: &Connection,
    subject_kind: &str,
    subject_id: &str,
) -> Result<bool, StoreError> {
    let closed_without_open: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM decision_chains
             WHERE subject_kind = ?1 AND subject_id = ?2 AND category = ?3
               AND parent_chain_id IS NULL AND state = 'closed'
         ) AND NOT EXISTS(
            SELECT 1 FROM decision_chains
             WHERE subject_kind = ?1 AND subject_id = ?2 AND category = ?3
               AND parent_chain_id IS NULL AND state IN ('open', 'stalled')
         )",
        params![subject_kind, subject_id, MANAGER_DECISION_CATEGORY],
        |r| r.get(0),
    )?;
    if closed_without_open {
        return Ok(true);
    }
    match subject_kind {
        "mission" => {
            let st: Option<String> = conn
                .query_row(
                    "SELECT state FROM missions WHERE mission_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(st.is_some_and(|s| matches!(s.as_str(), "succeeded" | "failed" | "cancelled")))
        }
        "goal" => {
            let st: Option<String> = conn
                .query_row(
                    "SELECT state FROM goals WHERE goal_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(st.is_some_and(|s| matches!(s.as_str(), "achieved" | "cancelled")))
        }
        "agent" => {
            let st: Option<String> = conn
                .query_row(
                    "SELECT state FROM agents WHERE agent_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(st.is_some_and(|s| s == "retired"))
        }
        _ => Ok(false),
    }
}

fn mission_has_forbidden_active_run_tx(
    conn: &Connection,
    mission_id: MissionId,
) -> Result<bool, StoreError> {
    let forbidden: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1
              FROM automation_runs ar
              JOIN workflow_runs wr ON wr.run_id = ar.run_id
             WHERE wr.mission_id = ?1
               AND ar.model_policy = 'forbidden'
               AND wr.state NOT IN ('succeeded', 'failed', 'cancelled')
         )",
        [mission_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(forbidden)
}

fn read_max_no_progress_turns_conn(
    conn: &Connection,
    project_id: Option<ProjectId>,
) -> Result<u32, StoreError> {
    if let Some(pid) = project_id {
        let proj_extra: Option<String> = conn
            .query_row(
                "SELECT extra_typed_json FROM settings WHERE scope_kind = 'project' AND scope_id = ?1",
                [pid.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = proj_extra
            && let Some(parsed) = extract_max_turns_value(&raw)?
        {
            return Ok(parsed);
        }
    }

    let user_extra: Option<String> = conn
        .query_row(
            "SELECT extra_typed_json FROM settings
              WHERE scope_kind = 'user'
              ORDER BY revision DESC, updated_at_ms DESC
              LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(raw) = user_extra
        && let Some(parsed) = extract_max_turns_value(&raw)?
    {
        return Ok(parsed);
    }
    Ok(DEFAULT_DECISION_CHAIN_MAX_NO_PROGRESS_TURNS)
}

fn extract_max_turns_value(extra_json: &str) -> Result<Option<u32>, StoreError> {
    let parsed: Value = serde_json::from_str(extra_json)?;
    let raw_val = parsed
        .get("decision_progress_policy")
        .and_then(|p| p.get("max_no_progress_turns"))
        .or_else(|| parsed.get("max_no_progress_turns"));
    let Some(val) = raw_val else {
        return Ok(None);
    };
    let Some(num) = val.as_u64() else {
        return Err(StoreError::InvalidArgument {
            reason: Some(ReasonCode::InvalidRuleParameters),
            message: "max_no_progress_turns doit être un entier positif dans [1..=100]".to_owned(),
        });
    };
    let as_u32 = u32::try_from(num).map_err(|_| StoreError::InvalidArgument {
        reason: Some(ReasonCode::InvalidRuleParameters),
        message: "max_no_progress_turns hors plage [1..=100]".to_owned(),
    })?;
    if !(MIN_DECISION_CHAIN_NO_PROGRESS_TURNS..=MAX_DECISION_CHAIN_NO_PROGRESS_TURNS)
        .contains(&as_u32)
    {
        return Err(StoreError::InvalidArgument {
            reason: Some(ReasonCode::InvalidRuleParameters),
            message: format!(
                "max_no_progress_turns {as_u32} hors de la plage [{MIN_DECISION_CHAIN_NO_PROGRESS_TURNS}..={MAX_DECISION_CHAIN_NO_PROGRESS_TURNS}]"
            ),
        });
    }
    Ok(Some(as_u32))
}

struct RawDecisionChainRow {
    decision_chain_id: String,
    subject_kind: String,
    subject_id: String,
    category: String,
    parent_chain_id: Option<String>,
    policy_version: String,
    consecutive_turns: i64,
    cumulative_turns: i64,
    reserved_turns: i64,
    last_progress_event_id: Option<String>,
    state: String,
    revision: i64,
}

fn map_decision_chain_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawDecisionChainRow> {
    Ok(RawDecisionChainRow {
        decision_chain_id: r.get(0)?,
        subject_kind: r.get(1)?,
        subject_id: r.get(2)?,
        category: r.get(3)?,
        parent_chain_id: r.get(4)?,
        policy_version: r.get(5)?,
        consecutive_turns: r.get(6)?,
        cumulative_turns: r.get(7)?,
        reserved_turns: r.get(8)?,
        last_progress_event_id: r.get(9)?,
        state: r.get(10)?,
        revision: r.get(11)?,
    })
}

fn resolve_chain_subject_project_conn(
    conn: &Connection,
    subject_kind: &str,
    subject_id: &str,
) -> Result<Option<ProjectId>, StoreError> {
    let proj_opt: Option<String> = match subject_kind {
        "mission" => conn
            .query_row(
                "SELECT project_id FROM missions WHERE mission_id = ?1",
                [subject_id],
                |r| r.get(0),
            )
            .optional()?,
        "goal" => conn
            .query_row(
                "SELECT project_id FROM goals WHERE goal_id = ?1",
                [subject_id],
                |r| r.get(0),
            )
            .optional()?,
        "agent" => conn
            .query_row(
                "SELECT project_id FROM agents WHERE agent_id = ?1",
                [subject_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten(),
        _ => None,
    };
    proj_opt
        .map(|s| s.parse::<ProjectId>())
        .transpose()
        .map_err(Into::into)
}

fn read_decision_chain_conn(
    conn: &Connection,
    subject_kind: &str,
    subject_id: &str,
    category: &str,
) -> Result<Option<DecisionChainRecord>, StoreError> {
    let row = conn
        .query_row(
            "SELECT decision_chain_id, subject_kind, subject_id, category, parent_chain_id,
                    policy_version, consecutive_turns, cumulative_turns, reserved_turns,
                    last_progress_event_id, state, revision
               FROM decision_chains
              WHERE subject_kind = ?1
                AND subject_id = ?2
                AND category = ?3
                AND parent_chain_id IS NULL
                AND state IN ('open', 'stalled')
              LIMIT 1",
            params![subject_kind, subject_id, category],
            map_decision_chain_row,
        )
        .optional()?;
    let Some(raw) = row else {
        return Ok(None);
    };
    let proj_opt = resolve_chain_subject_project_conn(conn, subject_kind, subject_id)?;
    hydrate_decision_chain_record(conn, raw, proj_opt).map(Some)
}

fn read_decision_chain_by_id_conn(
    conn: &Connection,
    decision_chain_id: Uuid,
    project_id: Option<ProjectId>,
) -> Result<Option<DecisionChainRecord>, StoreError> {
    let row = conn
        .query_row(
            "SELECT decision_chain_id, subject_kind, subject_id, category, parent_chain_id,
                    policy_version, consecutive_turns, cumulative_turns, reserved_turns,
                    last_progress_event_id, state, revision
               FROM decision_chains
              WHERE decision_chain_id = ?1",
            [decision_chain_id.to_string()],
            map_decision_chain_row,
        )
        .optional()?;
    let Some(raw) = row else {
        return Ok(None);
    };
    let eff_proj = if project_id.is_some() {
        project_id
    } else {
        resolve_chain_subject_project_conn(conn, &raw.subject_kind, &raw.subject_id)?
    };
    hydrate_decision_chain_record(conn, raw, eff_proj).map(Some)
}

fn hydrate_decision_chain_record(
    conn: &Connection,
    raw: RawDecisionChainRow,
    project_id: Option<ProjectId>,
) -> Result<DecisionChainRecord, StoreError> {
    let chain_id = parse_uuid(&raw.decision_chain_id)?;
    let cumulative_cost_raw: Option<String> = conn
        .query_row(
            "SELECT cumulative_cost_micros
               FROM decision_chain_turns
              WHERE decision_chain_id = ?1
              ORDER BY event_sequence DESC
              LIMIT 1",
            [chain_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let max_turns = read_max_no_progress_turns_conn(conn, project_id)?;
    let consecutive_turns = u32::try_from(raw.consecutive_turns).map_err(|_| {
        StoreError::InvariantViolation("consecutive_turns hors plage u32 en base".to_owned())
    })?;
    let cumulative_turns = u32::try_from(raw.cumulative_turns).map_err(|_| {
        StoreError::InvariantViolation("cumulative_turns hors plage u32 en base".to_owned())
    })?;
    let reserved_turns = u32::try_from(raw.reserved_turns).map_err(|_| {
        StoreError::InvariantViolation("reserved_turns hors plage u32 en base".to_owned())
    })?;
    let cumulative_cost_micros = match cumulative_cost_raw {
        Some(val) => val
            .parse::<u64>()
            .map_err(|_| StoreError::InvariantViolation("cumul de tours illisible".to_owned()))?,
        None if cumulative_turns == 0 => 0,
        None => {
            let has_recorded_turn: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM events
                     WHERE aggregate_type = 'decision_chain'
                       AND aggregate_id = ?1
                       AND event_type = 'DecisionChainTurnFinished'
                 )",
                [chain_id.to_string()],
                |r| r.get(0),
            )?;
            if has_recorded_turn {
                return Err(StoreError::InvariantViolation(
                    "cumul de tours indisponible".to_owned(),
                ));
            }
            0
        }
    };
    let revision = parse_non_negative_rev(raw.revision, "decision_chain")?;
    let _state = DecisionChainStateKind::parse(&raw.state)?;

    Ok(DecisionChainRecord {
        decision_chain_id: chain_id,
        subject_kind: raw.subject_kind,
        subject_id: raw.subject_id,
        category: raw.category,
        parent_chain_id: raw.parent_chain_id.as_deref().map(parse_uuid).transpose()?,
        policy_version: raw.policy_version,
        consecutive_turns,
        cumulative_turns,
        reserved_turns,
        cumulative_cost_micros,
        last_progress_event_id: raw
            .last_progress_event_id
            .as_deref()
            .map(parse_uuid)
            .transpose()?,
        state: raw.state,
        revision,
        max_no_progress_turns: max_turns,
    })
}

fn ensure_open_decision_chain_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    subject_kind: &str,
    subject_id: &str,
    category: &str,
    project_id: Option<ProjectId>,
) -> Result<DecisionChainRecord, StoreError> {
    if let Some(existing) = read_decision_chain_conn(tx, subject_kind, subject_id, category)? {
        return Ok(existing);
    }
    let chain_id = config.id_generator.new_uuid();
    tx.execute(
        "INSERT INTO decision_chains(
            decision_chain_id, subject_kind, subject_id, category, parent_chain_id,
            policy_version, consecutive_turns, cumulative_turns, reserved_turns,
            last_progress_event_id, state, revision
         ) VALUES(?1, ?2, ?3, ?4, NULL, ?5, 0, 0, 0, NULL, 'open', 1)",
        params![
            chain_id.to_string(),
            subject_kind,
            subject_id,
            category,
            DECISION_CHAIN_POLICY_VERSION,
        ],
    )?;
    read_decision_chain_by_id_conn(tx, chain_id, project_id)?.ok_or_else(|| {
        StoreError::InvariantViolation("chaîne de décision introuvable après insertion".to_owned())
    })
}

fn stall_decision_chain_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    chain: &DecisionChainRecord,
    project_id: Option<ProjectId>,
    newly_stalled: bool,
    next_revision: Revision,
) -> Result<Option<EventCursor>, StoreError> {
    let target_rev = if newly_stalled {
        let changed = tx.execute(
            "UPDATE decision_chains
                SET state = 'stalled', revision = ?1
              WHERE decision_chain_id = ?2 AND revision = ?3 AND state = 'open'",
            params![
                rev_to_i64(next_revision)?,
                chain.decision_chain_id.to_string(),
                rev_to_i64(chain.revision)?,
            ],
        )?;
        if changed != 1 {
            return Err(StoreError::RevisionConflict {
                current_revision: chain.revision,
                expected_revision: chain.revision,
                command_id: None,
            });
        }
        next_revision
    } else {
        chain.revision
    };

    let allowed_ops = if chain.subject_kind == "goal" {
        vec!["ReviseGoal".to_owned(), "RecordGoalDecision".to_owned()]
    } else {
        vec![
            "ReviseMission".to_owned(),
            "RecordMissionDecision".to_owned(),
        ]
    };
    let _alert = record_alert_tx(
        tx,
        now_ms,
        &NewAlertSpec {
            alert_id: format!("decision-stalled:{}", chain.decision_chain_id),
            kind: "decision_stalled".to_owned(),
            severity: AlertSeverity::Blocking,
            blocking: true,
            project_id,
            subject_kind: chain.subject_kind.clone(),
            subject_id: chain.subject_id.clone(),
            title: "Boucle de décision bloquée sans progression".to_owned(),
            summary: format!(
                "Limite de {} tours sans progression atteinte pour {} {} ({} tours consécutifs, {} cumulés)",
                chain.max_no_progress_turns,
                chain.subject_kind,
                chain.subject_id,
                chain.consecutive_turns,
                chain.cumulative_turns
            ),
            reason_code: Some("NO_PROGRESS_LIMIT".to_owned()),
            evidence_ref: Some(format!("decision_chain:{}", chain.decision_chain_id)),
            allowed_operations: allowed_ops,
        },
    )?;

    if !newly_stalled {
        let already_logged: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM events
                 WHERE aggregate_type = 'decision_chain'
                   AND aggregate_id = ?1
                   AND event_type = 'DecisionStalled'
             )",
            [chain.decision_chain_id.to_string()],
            |r| r.get(0),
        )?;
        if already_logged {
            return Ok(None);
        }
    }

    let (_, cursor) = append_decision_chain_event_tx(
        tx,
        config,
        now_ms,
        chain.decision_chain_id,
        target_rev,
        project_id,
        "DecisionStalled",
        &json!({
            "decision_chain_id": chain.decision_chain_id,
            "subject_kind": chain.subject_kind,
            "subject_id": chain.subject_id,
            "category": chain.category,
            "reason_code": "NO_PROGRESS_LIMIT",
            "consecutive_turns": chain.consecutive_turns,
            "cumulative_turns": chain.cumulative_turns,
            "reserved_turns": chain.reserved_turns,
            "cumulative_cost_micros": chain.cumulative_cost_micros,
            "max_no_progress_turns": chain.max_no_progress_turns,
            "state": "stalled",
        }),
    )?;
    Ok(Some(cursor))
}

fn resolve_stalled_alert_tx(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    decision_chain_id: Uuid,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE alerts
            SET state = 'resolved',
                blocking = 0,
                revision = revision + 1,
                updated_at_ms = ?1,
                resolved_at_ms = ?1
          WHERE alert_id = ?2 AND state IN ('active', 'acknowledged')",
        params![
            now_ms.as_i64(),
            format!("decision-stalled:{decision_chain_id}")
        ],
    )?;
    Ok(())
}

fn verify_admissible_progress_event_tx(
    conn: &Connection,
    chain: &DecisionChainRecord,
    req_project_id: Option<ProjectId>,
    progress_event_id: Uuid,
    progress_kind: Option<DecisionChainProgressKind>,
) -> Result<(), StoreError> {
    let row: Option<(String, String, String, Option<String>, String)> = conn
        .query_row(
            "SELECT aggregate_type, aggregate_id, event_type, project_id, payload_json
               FROM events
              WHERE event_id = ?1",
            [progress_event_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((agg_type, agg_id, event_type, ev_proj_opt, payload_raw)) = row else {
        return Err(StoreError::NotFound(format!(
            "événement de progression {progress_event_id} introuvable dans events"
        )));
    };

    let subject_proj =
        resolve_chain_subject_project_conn(conn, &chain.subject_kind, &chain.subject_id)?;
    if let (Some(req_p), Some(sub_p)) = (req_project_id, subject_proj)
        && req_p != sub_p
    {
        return Err(StoreError::NotFound(
            "projet demandé incompatible avec la chaîne de décision".to_owned(),
        ));
    }
    let expected_proj = subject_proj.or(req_project_id);
    let ev_proj = ev_proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?;
    if let Some(exp_p) = expected_proj
        && ev_proj != Some(exp_p)
    {
        return Err(StoreError::NotFound(format!(
            "événement de progression {progress_event_id} hors projet attendu {exp_p}"
        )));
    }

    let payload: Value = serde_json::from_str(&payload_raw)?;
    if !event_belongs_to_chain_subject_tx(conn, chain, &agg_type, &agg_id, &payload)? {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "événement {progress_event_id} ({agg_type}:{agg_id}) étranger au sujet {}:{}",
                chain.subject_kind, chain.subject_id
            ),
        });
    }

    if let Some(kind) = progress_kind
        && kind.is_admissible()
        && !event_matches_progress_kind(&event_type, kind)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("événement '{event_type}' non admissible pour la classe {kind:?}"),
        });
    }
    Ok(())
}

fn event_belongs_to_chain_subject_tx(
    conn: &Connection,
    chain: &DecisionChainRecord,
    agg_type: &str,
    agg_id: &str,
    payload: &Value,
) -> Result<bool, StoreError> {
    match chain.subject_kind.as_str() {
        "mission" => mission_owns_event_tx(conn, &chain.subject_id, agg_type, agg_id, payload),
        "goal" => {
            if agg_type == "goal" && agg_id == chain.subject_id {
                return Ok(true);
            }
            if payload.get("goal_id").and_then(Value::as_str) == Some(chain.subject_id.as_str()) {
                return Ok(true);
            }
            let mut stmt = conn.prepare("SELECT mission_id FROM missions WHERE goal_id = ?1")?;
            let child_missions: Vec<String> = stmt
                .query_map([&chain.subject_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for mid in child_missions {
                if mission_owns_event_tx(conn, &mid, agg_type, agg_id, payload)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "agent" => {
            if agg_type == "agent" && agg_id == chain.subject_id {
                return Ok(true);
            }
            if payload.get("agent_id").and_then(Value::as_str) == Some(chain.subject_id.as_str()) {
                return Ok(true);
            }
            if agg_type == "invocation" {
                let belongs: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM invocations WHERE invocation_id = ?1 AND agent_id = ?2)",
                    params![agg_id, &chain.subject_id],
                    |r| r.get(0),
                )?;
                return Ok(belongs);
            }
            Ok(false)
        }
        _ => Ok(agg_id == chain.subject_id),
    }
}

fn mission_owns_event_tx(
    conn: &Connection,
    mission_id: &str,
    agg_type: &str,
    agg_id: &str,
    payload: &Value,
) -> Result<bool, StoreError> {
    if agg_type == "mission" && agg_id == mission_id {
        return Ok(true);
    }
    if payload.get("mission_id").and_then(Value::as_str) == Some(mission_id) {
        return Ok(true);
    }
    match agg_type {
        "workflow_run" => Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE run_id = ?1 AND mission_id = ?2)",
            params![agg_id, mission_id],
            |r| r.get(0),
        )?),
        "step" | "step_instance" => Ok(conn.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM step_instances s
                  JOIN workflow_runs wr ON wr.run_id = s.run_id
                 WHERE s.step_id = ?1 AND wr.mission_id = ?2
             )",
            params![agg_id, mission_id],
            |r| r.get(0),
        )?),
        "action" => Ok(conn.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM actions a
                  LEFT JOIN workflow_runs wr ON wr.run_id = a.run_id
                  LEFT JOIN invocations i ON i.invocation_id = a.invocation_id
                  LEFT JOIN workflow_runs wri ON wri.run_id = i.run_id
                 WHERE a.action_id = ?1
                   AND COALESCE(wr.mission_id, wri.mission_id) = ?2
             )",
            params![agg_id, mission_id],
            |r| r.get(0),
        )?),
        "evidence" => Ok(conn.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM evidence e
                  LEFT JOIN actions a ON a.action_id = e.action_id
                  LEFT JOIN workflow_runs wr ON wr.run_id = COALESCE(e.run_id, a.run_id)
                 WHERE e.evidence_id = ?1 AND wr.mission_id = ?2
             )",
            params![agg_id, mission_id],
            |r| r.get(0),
        )?),
        "domain_decision" => {
            domain_decision_belongs_to_mission_tx(conn, mission_id, agg_id, payload)
        }
        "agent" => Ok(conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM missions
                 WHERE mission_id = ?1 AND (leader_agent_id = ?2 OR owner_agent_id = ?2)
             ) OR EXISTS(
                SELECT 1 FROM mission_assignments
                 WHERE mission_id = ?1 AND agent_id = ?2 AND state = 'active'
             )",
            params![mission_id, agg_id],
            |r| r.get(0),
        )?),
        _ => Ok(false),
    }
}

fn domain_decision_belongs_to_mission_tx(
    conn: &Connection,
    mission_id: &str,
    agg_id: &str,
    payload: &Value,
) -> Result<bool, StoreError> {
    if let Some(run_id) = payload.get("run_id").and_then(Value::as_str) {
        let belongs: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE run_id = ?1 AND mission_id = ?2)",
            params![run_id, mission_id],
            |r| r.get(0),
        )?;
        if belongs {
            return Ok(true);
        }
    }
    if let Some(step_id) = payload.get("step_id").and_then(Value::as_str) {
        let belongs: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM step_instances s
                  JOIN workflow_runs wr ON wr.run_id = s.run_id
                 WHERE s.step_id = ?1 AND wr.mission_id = ?2
             )",
            params![step_id, mission_id],
            |r| r.get(0),
        )?;
        if belongs {
            return Ok(true);
        }
    }
    let decision_id_opt = payload.get("decision_id").and_then(Value::as_str);
    let candidate_id = decision_id_opt.unwrap_or(agg_id);
    let belongs: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1
              FROM domain_decisions dd
             WHERE dd.decision_id IN (?1, ?2)
               AND (
                    (dd.subject_kind = 'mission' AND dd.subject_id = ?3)
                 OR (dd.subject_kind = 'workflow_run' AND EXISTS(
                        SELECT 1 FROM workflow_runs wr
                         WHERE wr.run_id = dd.subject_id AND wr.mission_id = ?3
                    ))
                 OR (dd.subject_kind = 'step_instance' AND EXISTS(
                        SELECT 1
                          FROM step_instances s
                          JOIN workflow_runs wr ON wr.run_id = s.run_id
                         WHERE s.step_id = dd.subject_id AND wr.mission_id = ?3
                    ))
               )
         )",
        params![candidate_id, agg_id, mission_id],
        |r| r.get(0),
    )?;
    Ok(belongs)
}

// A previously credited observation can be redelivered after a different event.
fn progress_already_credited(
    tx: &Transaction<'_>,
    chain: Uuid,
    event: Uuid,
) -> Result<bool, StoreError> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM events
          WHERE aggregate_type='decision_chain' AND aggregate_id=?1
            AND ((event_type='DecisionChainTurnFinished'
                  AND json_extract(payload_json,'$.progressed')=1
                  AND json_extract(payload_json,'$.progress_event_id')=?2)
              OR (event_type IN ('DecisionChainProgressRecorded','DecisionChainRearmed')
                  AND json_extract(payload_json,'$.last_progress_event_id')=?2)))",
        params![chain.to_string(), event.to_string()],
        |r| r.get(0),
    )?)
}

fn event_matches_progress_kind(event_type: &str, kind: DecisionChainProgressKind) -> bool {
    match kind {
        DecisionChainProgressKind::StepTransitionWithEvidence => matches!(
            event_type,
            "StepAccepted"
                | "CorrectionRequested"
                | "StepCompleted"
                | "StepTransitioned"
                | "RunResumed"
                | "RunTerminated"
        ),
        DecisionChainProgressKind::RequiredObservableResult => matches!(
            event_type,
            "EvidenceRecorded"
                | "EvidenceObserved"
                | "InvocationOutputAccepted"
                | "StepAccepted"
                | "RunTerminated"
                | "MissionDecisionRecorded"
                | "GoalDecisionRecorded"
        ),
        DecisionChainProgressKind::ExternalEffectResolved => matches!(
            event_type,
            "ActionReconciled"
                | "ActionObserved"
                | "ActionApproved"
                | "ActionDenied"
                | "ApprovalResolved"
                | "ExternalEffectResolved"
        ),
        DecisionChainProgressKind::HumanMandateRevision => matches!(
            event_type,
            "GoalRevised"
                | "MissionRevised"
                | "GoalDecisionRecorded"
                | "MissionDecisionRecorded"
                | "CorrectionRequested"
        ),
        DecisionChainProgressKind::NonAdmissible => true,
    }
}

fn control_worker_exit_requires_failure_tx(
    conn: &Connection,
    invocation_id: InvocationId,
) -> Result<bool, StoreError> {
    let inv_str = invocation_id.to_string();
    let row: Option<String> = conn
        .query_row(
            "SELECT payload_json
               FROM events
              WHERE aggregate_type = 'invocation'
                AND aggregate_id = ?1
                AND event_type = 'InvocationReconciling'
              ORDER BY sequence DESC
              LIMIT 1",
            [inv_str.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(payload_raw) = row else {
        return Ok(true);
    };
    let payload: Value = serde_json::from_str(&payload_raw)?;
    if payload
        .get("process_exit_observed")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Ok(true);
    }
    if let Some(exit_code_val) = payload.get("exit_code")
        && exit_code_val.as_i64() != Some(0)
    {
        return Ok(true);
    }
    if payload.get("exit_signal").is_some_and(|v| !v.is_null()) {
        return Ok(true);
    }
    if payload.get("abnormal_exit").and_then(Value::as_bool) == Some(true) {
        return Ok(true);
    }
    if payload
        .get("termination_reason")
        .and_then(Value::as_str)
        .is_some_and(|reason| !matches!(reason, "exit_0" | "normal" | "clean_exit"))
    {
        return Ok(true);
    }
    let attempt_failed: bool = conn.query_row(
        "SELECT COALESCE(
            (SELECT state = 'failed' OR error_code IS NOT NULL
               FROM invocation_attempts
              WHERE invocation_id = ?1
              ORDER BY ordinal DESC
              LIMIT 1),
            0
         )",
        [inv_str.as_str()],
        |r| r.get(0),
    )?;
    Ok(attempt_failed)
}

fn tx_settle_control_wakeup_invocation(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    invocation_id: InvocationId,
    failed: bool,
    policy: &dyn DecisionProgressPolicyPort,
) -> Result<Option<(EventCursor, usize)>, StoreError> {
    let state_opt: Option<String> = tx
        .query_row(
            "SELECT state FROM invocations WHERE invocation_id = ?1",
            [invocation_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(state) = state_opt else {
        return Ok(None);
    };
    let eligible = if failed {
        matches!(
            state.as_str(),
            "admitted" | "running" | "checkpointing" | "reconciling"
        )
    } else {
        !matches!(state.as_str(), "completed" | "failed" | "cancelled")
    };
    if !eligible {
        return Ok(None);
    }
    let Some(ctx) = load_manager_wakeup_chain_context_conn(tx, invocation_id)? else {
        return Ok(None);
    };
    let terminal_state = if failed { "failed" } else { "completed" };
    let existing = read_decision_chain_conn(tx, &ctx.subject_kind, &ctx.subject_id, &ctx.category)?;
    let subject_closed = is_subject_closed_or_terminal_tx(tx, &ctx.subject_kind, &ctx.subject_id)?;
    if existing.is_none() || subject_closed {
        // La chaîne a pu être fermée avant la sortie du worker : libérer l'invocation sans rouvrir.
        return finalize_control_invocation_tx(tx, config, now_ms, invocation_id, terminal_state)
            .map(|cur_opt| cur_opt.map(|c| (c, 1)));
    }
    let req = DecisionChainTurnOutcomeRequest {
        subject_kind: ctx.subject_kind,
        subject_id: ctx.subject_id,
        category: ctx.category,
        project_id: ctx.project_id,
        invocation_id,
        cost_micros: ctx.cost_micros,
        progress_event_id: None,
        progress_kind: None,
        finalize_invocation_as_completed: true,
    };
    let (_, finish_cur, extra_cursors) =
        tx_record_decision_chain_turn_outcome(tx, config, now_ms, &req, terminal_state, policy)?;
    Ok(Some((
        finish_cur,
        1_usize.saturating_add(extra_cursors.len()),
    )))
}

#[expect(
    clippy::too_many_lines,
    reason = "Règlement atomique d'un tour sur chaîne avec vérification stricte d'événement et CAS"
)]
fn tx_record_decision_chain_turn_outcome(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &DecisionChainTurnOutcomeRequest,
    terminal_invocation_state: &str,
    policy: &dyn DecisionProgressPolicyPort,
) -> Result<(DecisionChainRecord, EventCursor, Vec<EventCursor>), StoreError> {
    if req
        .progress_kind
        .is_some_and(DecisionChainProgressKind::is_admissible)
        && req.progress_event_id.is_none()
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "progress_event_id obligatoire pour une progression admissible".to_owned(),
        });
    }

    let chain = ensure_open_decision_chain_tx(
        tx,
        config,
        &req.subject_kind,
        &req.subject_id,
        &req.category,
        req.project_id,
    )?;
    if chain.state == "closed" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("chaîne de décision {} déjà close", chain.decision_chain_id),
        });
    }

    if let Some(ev_id) = req.progress_event_id {
        verify_admissible_progress_event_tx(tx, &chain, req.project_id, ev_id, req.progress_kind)?;
    }

    let existing_finish_seq: Option<i64> = tx
        .query_row(
            "SELECT event_sequence
               FROM decision_chain_turns
              WHERE decision_chain_id = ?1 AND invocation_id = ?2",
            params![
                chain.decision_chain_id.to_string(),
                req.invocation_id.to_string()
            ],
            |r| r.get(0),
        )
        .optional()?;
    let mut extra_cursors = Vec::new();
    if let Some(seq_raw) = existing_finish_seq {
        if req.finalize_invocation_as_completed
            && let Some(inv_cur) = finalize_control_invocation_tx(
                tx,
                config,
                now_ms,
                req.invocation_id,
                terminal_invocation_state,
            )?
        {
            extra_cursors.push(inv_cur);
        }
        let daemon = read_daemon_state_tx(tx)?;
        let seq = Sequence::new(u64::try_from(seq_raw).map_err(|_| {
            StoreError::InvariantViolation(
                "séquence négative sur DecisionChainTurnFinished".to_owned(),
            )
        })?);
        let mut cursor = EventCursor::new(daemon.stream_id, seq);
        if let Some(inv_cur) = extra_cursors.last()
            && inv_cur.stream_id == cursor.stream_id
            && inv_cur.sequence > cursor.sequence
        {
            cursor = *inv_cur;
        }
        return Ok((chain, cursor, extra_cursors));
    }

    let reserved_ids = load_open_reserved_invocation_ids_tx(tx, chain.decision_chain_id)?;
    let was_reserved = reserved_ids.contains(&req.invocation_id);
    let new_progress = match req.progress_event_id {
        Some(id) if progress_already_credited(tx, chain.decision_chain_id, id)? => None,
        id => id,
    };
    let policy_state = DecisionChainPolicyState::from_record(&chain, reserved_ids)?;
    let decision = policy.finish_turn(
        &policy_state,
        &PolicyFinishRequest {
            invocation_id: req.invocation_id,
            release_reservation: was_reserved,
            cost_micros: req.cost_micros,
            progress_event_id: new_progress,
            progress_kind: req.progress_kind,
        },
    )?;

    if req.finalize_invocation_as_completed
        && let Some(inv_cur) = finalize_control_invocation_tx(
            tx,
            config,
            now_ms,
            req.invocation_id,
            terminal_invocation_state,
        )?
    {
        extra_cursors.push(inv_cur);
    }

    let changed = tx.execute(
        "UPDATE decision_chains
            SET consecutive_turns = ?1,
                cumulative_turns = ?2,
                reserved_turns = ?3,
                last_progress_event_id = ?4,
                state = ?5,
                revision = ?6
          WHERE decision_chain_id = ?7 AND revision = ?8 AND state != 'closed'",
        params![
            i64::from(decision.next_consecutive_turns),
            i64::from(decision.next_cumulative_turns),
            i64::from(decision.next_reserved_turns),
            decision
                .next_last_progress_event_id
                .map(|id| id.to_string()),
            decision.next_state.as_str(),
            rev_to_i64(decision.next_revision)?,
            chain.decision_chain_id.to_string(),
            rev_to_i64(chain.revision)?,
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: chain.revision,
            expected_revision: chain.revision,
            command_id: None,
        });
    }

    if decision.rearmed {
        resolve_stalled_alert_tx(tx, now_ms, chain.decision_chain_id)?;
        extra_cursors.extend(unpark_waiting_owner_invocations_tx(
            tx,
            config,
            now_ms,
            chain.decision_chain_id,
            req.project_id,
        )?);
        let (_, rearm_cursor) = append_decision_chain_event_tx(
            tx,
            config,
            now_ms,
            chain.decision_chain_id,
            decision.next_revision,
            req.project_id,
            "DecisionChainRearmed",
            &json!({
                "decision_chain_id": chain.decision_chain_id,
                "subject_kind": chain.subject_kind,
                "subject_id": chain.subject_id,
                "consecutive_turns": decision.next_consecutive_turns,
                "cumulative_turns": decision.next_cumulative_turns,
                "reserved_turns": decision.next_reserved_turns,
                "cumulative_cost_micros": decision.next_cumulative_cost_micros,
                "last_progress_event_id": decision.next_last_progress_event_id,
                "state": decision.next_state.as_str(),
                "reason": "verified_admissible_progress",
            }),
        )?;
        extra_cursors.push(rearm_cursor);
    }

    let (_, finish_cursor) = append_decision_chain_event_tx(
        tx,
        config,
        now_ms,
        chain.decision_chain_id,
        decision.next_revision,
        req.project_id,
        "DecisionChainTurnFinished",
        &json!({
            "decision_chain_id": chain.decision_chain_id,
            "invocation_id": req.invocation_id,
            "consecutive_turns": decision.next_consecutive_turns,
            "cumulative_turns": decision.next_cumulative_turns,
            "reserved_turns": decision.next_reserved_turns,
            "cost_micros": req.cost_micros,
            "cumulative_cost_micros": decision.next_cumulative_cost_micros,
            "progress_event_id": req.progress_event_id,
            "progressed": decision.progressed,
            "rearmed": decision.rearmed,
            "threshold_reached": decision.threshold_reached,
            "state": decision.next_state.as_str(),
        }),
    )?;

    tx.execute(
        "INSERT INTO decision_chain_turns(decision_chain_id, invocation_id, event_sequence, cumulative_cost_micros)
         VALUES(?1, ?2, ?3, ?4)",
        params![
            chain.decision_chain_id.to_string(),
            req.invocation_id.to_string(),
            i64::try_from(finish_cursor.sequence.as_u64())
                .map_err(|_| StoreError::InvariantViolation("séquence hors plage".to_owned()))?,
            decision.next_cumulative_cost_micros.to_string(),
        ],
    )?;

    let updated = read_decision_chain_by_id_conn(tx, chain.decision_chain_id, req.project_id)?
        .ok_or_else(|| {
            StoreError::InvariantViolation(
                "chaîne de décision introuvable après règlement du tour".to_owned(),
            )
        })?;
    Ok((updated, finish_cursor, extra_cursors))
}

fn finalize_control_invocation_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    invocation_id: InvocationId,
    terminal_state: &str,
) -> Result<Option<EventCursor>, StoreError> {
    let inv_str = invocation_id.to_string();
    let row: Option<(String, i64, Option<String>)> = tx
        .query_row(
            "SELECT i.state, i.revision, a.project_id
               FROM invocations i
               LEFT JOIN agents a ON a.agent_id = i.agent_id
              WHERE i.invocation_id = ?1",
            [inv_str.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((cur_state, rev_raw, proj_opt)) = row else {
        return Ok(None);
    };
    if matches!(cur_state.as_str(), "completed" | "failed" | "cancelled") {
        return Ok(None);
    }
    let cur_rev = parse_non_negative_rev(rev_raw, "invocation")?;
    let next_rev = cur_rev.next();
    let proj_id = proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?;

    let attempt_terminal = if terminal_state == "failed" {
        "failed"
    } else {
        "ended"
    };
    tx.execute(
        "UPDATE invocation_attempts
            SET state = ?1,
                ended_at_ms = COALESCE(ended_at_ms, ?2)
          WHERE invocation_id = ?3
            AND state IN ('admitted', 'running', 'checkpointing', 'reconciling')",
        params![attempt_terminal, now_ms.as_i64(), inv_str],
    )?;
    tx.execute(
        "UPDATE capacity_reservations
            SET state = 'released',
                released_at_ms = COALESCE(released_at_ms, ?1)
          WHERE owner_type = 'agent_invocation'
            AND owner_id = ?2
            AND state IN ('held', 'reconciling')",
        params![now_ms.as_i64(), inv_str],
    )?;
    tx.execute(
        "UPDATE resource_leases
            SET state = 'released'
          WHERE owner_type = 'agent_invocation'
            AND owner_id = ?1
            AND state IN ('held', 'suspect', 'reconciling')",
        [inv_str.as_str()],
    )?;
    let changed = tx.execute(
        "UPDATE invocations
            SET state = ?1,
                wait_reason = NULL,
                terminal_at_ms = COALESCE(terminal_at_ms, ?2),
                revision = ?3
          WHERE invocation_id = ?4
            AND revision = ?5
            AND state NOT IN ('completed', 'failed', 'cancelled')",
        params![
            terminal_state,
            now_ms.as_i64(),
            rev_to_i64(next_rev)?,
            inv_str,
            rev_raw,
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: cur_rev,
            expected_revision: cur_rev,
            command_id: None,
        });
    }
    let daemon = read_daemon_state_tx(tx)?;
    let event_type = if terminal_state == "failed" {
        "InvocationFailed"
    } else {
        "InvocationCompleted"
    };
    let (_, cursor) = append_system_aggregate_event_tx(
        tx,
        config,
        &daemon,
        now_ms,
        "invocation",
        invocation_id.as_uuid(),
        next_rev,
        proj_id,
        event_type,
        &inv_str,
        &json!({
            "invocation_id": invocation_id,
            "state": terminal_state,
            "admission_class": "control",
        }),
    )?;
    Ok(Some(cursor))
}

fn rev_to_i64(rev: Revision) -> Result<i64, StoreError> {
    i64::try_from(rev.as_u64())
        .map_err(|_| StoreError::InvariantViolation("révision hors plage i64".to_owned()))
}

fn parse_non_negative_rev(raw: i64, label: &str) -> Result<Revision, StoreError> {
    u64::try_from(raw)
        .map(Revision::new)
        .map_err(|_| StoreError::InvariantViolation(format!("révision {label} négative en base")))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Émission atomique d'événement sur l'agrégat decision_chain et mise en outbox"
)]
fn append_decision_chain_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    chain_id: Uuid,
    aggregate_revision: Revision,
    project_id: Option<ProjectId>,
    event_type: &str,
    payload: &Value,
) -> Result<(Uuid, EventCursor), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    append_system_aggregate_event_tx(
        tx,
        config,
        &daemon,
        now_ms,
        "decision_chain",
        chain_id,
        aggregate_revision,
        project_id,
        event_type,
        &chain_id.to_string(),
        payload,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Émission atomique d'un événement système durable + outbox sur n'importe quel agrégat"
)]
fn append_system_aggregate_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now_ms: TimestampMs,
    aggregate_type: &str,
    aggregate_id: Uuid,
    aggregate_revision: Revision,
    project_id: Option<ProjectId>,
    event_type: &str,
    causation_id: &str,
    payload: &Value,
) -> Result<(Uuid, EventCursor), StoreError> {
    let event_id = config.id_generator.new_uuid();
    let agg_rev_i64 = i64::try_from(aggregate_revision.as_u64().max(1)).map_err(|_| {
        StoreError::InvariantViolation("aggregate_revision hors plage i64".to_owned())
    })?;
    let ordinal: i64 = tx.query_row(
        "SELECT COALESCE(MAX(event_ordinal) + 1, 0)
           FROM events
          WHERE aggregate_type = ?1
            AND aggregate_id = ?2
            AND aggregate_revision = ?3",
        params![aggregate_type, aggregate_id.to_string(), agg_rev_i64],
        |r| r.get(0),
    )?;
    let payload_str = serde_json::to_string(payload)?;
    let payload_hash = canonical_sha256(payload)?.as_prefixed_str();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision,
            event_ordinal, event_type, schema_version, project_id, actor_ref, actor_id,
            occurred_at_ms, recorded_at_ms, payload_json, payload_state, payload_hash,
            sensitivity, causation_kind, causation_id, correlation_id
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, 'system:harness', 'system:harness', ?9, ?9, ?10, 'full', ?11, 'project', 'event', ?12, ?1)",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            aggregate_type,
            aggregate_id.to_string(),
            agg_rev_i64,
            ordinal,
            event_type,
            project_id.map(|p| p.to_string()),
            now_ms.as_i64(),
            payload_str,
            payload_hash,
            causation_id,
        ],
    )?;
    let seq_raw = tx.last_insert_rowid();
    let seq_u64 = u64::try_from(seq_raw)
        .map_err(|_| StoreError::InvariantViolation("sequence SQLite négative".to_owned()))?;
    insert_outbox_entries_tx(tx, config, daemon, now_ms, event_id)?;
    Ok((
        event_id,
        EventCursor::new(daemon.stream_id, Sequence::new(seq_u64)),
    ))
}

fn append_invocation_wakeup_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now_ms: TimestampMs,
    invocation_id: InvocationId,
    project_id: Option<ProjectId>,
    payload: &Value,
) -> Result<(Uuid, EventCursor), StoreError> {
    let event_id = config.id_generator.new_uuid();
    let ordinal: i64 = tx.query_row(
        "SELECT COALESCE(MAX(event_ordinal) + 1, 0)
           FROM events
          WHERE aggregate_type = 'invocation'
            AND aggregate_id = ?1
            AND aggregate_revision = 1",
        [invocation_id.to_string()],
        |r| r.get(0),
    )?;
    let payload_str = serde_json::to_string(payload)?;
    let payload_hash = canonical_sha256(payload)?.as_prefixed_str();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision,
            event_ordinal, event_type, schema_version, project_id, actor_ref, actor_id,
            occurred_at_ms, recorded_at_ms, payload_json, payload_state, payload_hash,
            sensitivity, causation_kind, causation_id, correlation_id
         ) VALUES(?1, ?2, 'invocation', ?3, 1, ?4, 'ManagerWakeupQueued', 1, ?5, 'system:manager-wakeup', 'system:manager-wakeup', ?6, ?6, ?7, 'full', ?8, 'project', 'external', ?3, ?1)",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            invocation_id.to_string(),
            ordinal,
            project_id.map(|p| p.to_string()),
            now_ms.as_i64(),
            payload_str,
            payload_hash,
        ],
    )?;
    let seq_raw = tx.last_insert_rowid();
    let seq_u64 = u64::try_from(seq_raw)
        .map_err(|_| StoreError::InvariantViolation("sequence SQLite négative".to_owned()))?;
    insert_outbox_entries_tx(tx, config, daemon, now_ms, event_id)?;
    Ok((
        event_id,
        EventCursor::new(daemon.stream_id, Sequence::new(seq_u64)),
    ))
}

fn insert_outbox_entries_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now_ms: TimestampMs,
    event_id: Uuid,
) -> Result<(), StoreError> {
    for destination in ["clients", "harness"] {
        tx.execute(
            "INSERT INTO outbox(
                event_id, destination, state, next_attempt_at_ms,
                authority_generation, consumer_version, delivery_key
             ) VALUES(?1, ?2, 'pending', ?3, ?4, ?5, ?6)",
            params![
                event_id.to_string(),
                destination,
                now_ms.as_i64(),
                daemon.authority_generation.to_string(),
                config.consumer_version,
                format!("{event_id}:{destination}"),
            ],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use unleash_domain::AgentState;
    use unleash_testkit::local_test_dir;

    use super::*;
    use crate::{PrepareObjectRequest, PublishObjectReferenceRequest};

    fn seed_wakeup_chain_fixture(
        store: &UnleashStore,
        agent_id: AgentId,
        inv_id: InvocationId,
        inv_state: &str,
    ) -> ProjectId {
        let project_id = ProjectId::from_u128(0x72b9_0001);
        let session_id = Uuid::from_u128(0x72b9_0002);
        let bytes = br#"{"fixture":"decisions-unit"}"#;
        let hash = Sha256Digest::from_bytes(bytes);
        let handle = store
            .prepare_object(PrepareObjectRequest {
                object_hash: hash,
                byte_length: bytes.len() as u64,
                media_type: "application/json".to_owned(),
                owner_kind: "evidence".to_owned(),
                owner_id: "decisions-unit".to_owned(),
            })
            .unwrap();
        store.write_prepared_object_bytes(&handle, bytes).unwrap();
        store
            .publish_object_reference(PublishObjectReferenceRequest {
                object_hash: hash,
                pin_id: handle.pin_id,
                object_generation: handle.object_generation,
                owner_kind: "evidence".to_owned(),
                owner_id: "decisions-unit".to_owned(),
                source_field: "bundle".to_owned(),
            })
            .unwrap();

        let state_owned = inv_state.to_owned();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let ts = now.as_i64();
                let pid = project_id.to_string();
                let aid = agent_id.to_string();
                let sid = session_id.to_string();
                let iid = inv_id.to_string();
                let trig_ev_id = Uuid::from_u128(0x72b9_0010).to_string();
                let chain_id = Uuid::from_u128(0x72b9_0020).to_string();
                let bundle_hash = Sha256Digest::from_bytes(b"unit-wakeup-bundle");

                tx.execute(
                    "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
                     VALUES(?1, 'Decisions Unit', 1, 'active', 1, ?2, ?2)",
                    params![pid, ts],
                )?;
                tx.execute(
                    "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                     VALUES('user:unit', 'user', 'uid:1000', 'active', ?1),
                           ('system:manager-wakeup', 'system', 'system:manager-wakeup', 'active', ?1)",
                    [ts],
                )?;
                tx.execute(
                    "INSERT INTO agents(agent_id, level, project_id, state, revision)
                     VALUES(?1, 'N+1', ?2, 'active', 1)",
                    params![aid, pid],
                )?;
                tx.execute(
                    "INSERT INTO sessions(session_id, agent_id, revision, state, created_at_ms)
                     VALUES(?1, ?2, 1, 'open', ?3)",
                    params![sid, aid, ts],
                )?;
                tx.execute(
                    "INSERT INTO context_manifests(manifest_id, session_id, base_session_revision, content_hash, schema_version, created_at_ms)
                     VALUES(?1, ?2, 0, ?3, 1, ?4)",
                    params![iid, sid, hash.as_prefixed_str(), ts],
                )?;
                tx.execute(
                    "INSERT INTO effective_bundles(bundle_hash, schema_version, role_version_id, requested_model_profile_version_id,
                        allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
                     VALUES(?1, 1, 'role.manager@1', 'model.manager@1', ?2, ?3, ?4, 0, ?2)",
                    params![bundle_hash.as_prefixed_str(), hash.as_prefixed_str(), iid, aid],
                )?;
                tx.execute(
                    "INSERT INTO decision_chains(decision_chain_id, subject_kind, subject_id, category, policy_version,
                        consecutive_turns, cumulative_turns, reserved_turns, state, revision)
                     VALUES(?1, 'agent', ?2, ?3, ?4, 0, 0, 0, 'open', 1)",
                    params![chain_id, aid, MANAGER_DECISION_CATEGORY, DECISION_CHAIN_POLICY_VERSION],
                )?;
                tx.execute(
                    "INSERT INTO events(event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
                        event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms,
                        payload_json, payload_state, payload_hash, sensitivity, causation_kind, causation_id, correlation_id)
                     SELECT ?1, stream_id, 'invocation', ?2, 1, 0, 'ManagerWakeupQueued', 1, ?3,
                        'system:manager-wakeup', 'system:manager-wakeup', ?4, ?4, ?5, 'full', ?6, 'project', 'external', ?2, ?1
                     FROM daemon_state WHERE singleton = 1",
                    params![
                        trig_ev_id,
                        iid,
                        pid,
                        ts,
                        json!({ "decision_chain_id": chain_id, "recipient_agent_id": aid }).to_string(),
                        hash.as_prefixed_str(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO invocations(invocation_id, agent_id, session_id, trigger_event_id, effective_bundle_hash,
                        context_manifest_id, state, admission_class, revision, created_at_ms, queued_at_ms)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?1, ?6, 'control', 1, ?7, ?7)",
                    params![iid, aid, sid, trig_ev_id, bundle_hash.as_prefixed_str(), state_owned, ts],
                )?;
                Ok(())
            })
            .unwrap();
        project_id
    }

    #[test]
    fn reserve_decision_chain_turn_tx_already_reserved_redelivery_is_idempotent() {
        let dir = local_test_dir("w2b-reserve-idempotent").unwrap();
        let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        let agent_id = AgentId::from_u128(0x72b9_1001);
        let inv_id = InvocationId::from_u128(0x72b9_1002);
        let _proj = seed_wakeup_chain_fixture(&store, agent_id, inv_id, "queued");
        let cfg = store.config().clone();

        let (first, second) = store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let first = reserve_decision_chain_turn_tx(tx, &cfg, now, inv_id)?.unwrap();
                let second = reserve_decision_chain_turn_tx(tx, &cfg, now, inv_id)?.unwrap();
                Ok((first, second))
            })
            .unwrap();

        match first {
            DecisionChainReservationOutcome::Reserved(chain) => {
                assert_eq!(chain.reserved_turns, 1);
                assert_eq!(chain.revision, Revision::new(2));
            }
            other => panic!("expected Reserved on first admission attempt, got {other:?}"),
        }
        match second {
            DecisionChainReservationOutcome::AlreadyReserved(chain) => {
                assert_eq!(chain.reserved_turns, 1);
                assert_eq!(chain.revision, Revision::new(2));
            }
            other => panic!("expected AlreadyReserved on redelivery, got {other:?}"),
        }
        store.shutdown().unwrap();
    }

    #[test]
    fn precheck_wakeup_skips_cas_allocation_when_agent_has_non_terminal_invocation() {
        let dir = local_test_dir("w2b-precheck-busy-agent").unwrap();
        let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        let agent_id = AgentId::from_u128(0x72b9_2001);
        let busy_inv = InvocationId::from_u128(0x72b9_2002);
        let project_id = seed_wakeup_chain_fixture(&store, agent_id, busy_inv, "running");

        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let ts = now.as_i64();
                let conv_id = Uuid::from_u128(0x72b9_2003).to_string();
                let msg_id = Uuid::from_u128(0x72b9_2004).to_string();
                let mb_id = Uuid::from_u128(0x72b9_2005).to_string();
                let trig_ev_id = Uuid::from_u128(0x72b9_0010).to_string();
                tx.execute(
                    "INSERT INTO conversations(conversation_id, project_id, subject_kind, subject_id, state, revision, created_at_ms, updated_at_ms)
                     VALUES(?1, ?2, 'agent', ?3, 'open', 1, ?4, ?4)",
                    params![conv_id, project_id.to_string(), agent_id.to_string(), ts],
                )?;
                tx.execute(
                    "INSERT INTO conversation_messages(message_id, conversation_id, sender_principal_id, recipient_agent_id,
                        audience, body_text, needs_processing, causation_event_id, created_at_ms)
                     VALUES(?1, ?2, 'user:unit', ?3, 'direct', 'busy agent wakeup', 1, ?4, ?5)",
                    params![msg_id, conv_id, agent_id.to_string(), trig_ev_id, ts],
                )?;
                tx.execute(
                    "INSERT INTO mailbox_items(mailbox_item_id, recipient_agent_id, event_id, visibility, wake_rule, state, revision)
                     VALUES(?1, ?2, ?3, 'direct', 'wake_eligible', 'pending', 0)",
                    params![mb_id, agent_id.to_string(), trig_ev_id],
                )?;
                Ok(())
            })
            .unwrap();

        let (needs_cas_before, pins_before, objects_before): (bool, i64, i64) = store
            .read_snapshot(|conn, _| {
                let msgs = load_pending_messages_tx(conn)?;
                let mbs = load_pending_mailbox_tx(conn)?;
                let needs = precheck_any_wakeup_enqueue_candidate(conn, &msgs, &mbs)?;
                let pins: i64 =
                    conn.query_row("SELECT COUNT(*) FROM object_pins", [], |r| r.get(0))?;
                let objs: i64 =
                    conn.query_row("SELECT COUNT(*) FROM object_records", [], |r| r.get(0))?;
                Ok((needs, pins, objs))
            })
            .unwrap();
        assert!(
            !needs_cas_before,
            "precheck must return false when all wakeup candidates target busy agent"
        );

        let batch = store.consume_pending_manager_wakeups().unwrap();
        assert!(batch.queued_invocations.is_empty());

        let (pins_after, objects_after): (i64, i64) = store
            .read_snapshot(|conn, _| {
                Ok((
                    conn.query_row("SELECT COUNT(*) FROM object_pins", [], |r| r.get(0))?,
                    conn.query_row("SELECT COUNT(*) FROM object_records", [], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!(pins_after, pins_before);
        assert_eq!(objects_after, objects_before);
        store.shutdown().unwrap();
    }

    fn make_baseline_delegation_snap(
        project_id: ProjectId,
        mission_id: MissionId,
        requested_level: &str,
        target_agent_id: AgentId,
        ancestor_chain: Vec<HierarchyAgentSnapshot>,
        owner: HierarchyAgentSnapshot,
    ) -> DirectDelegationSnapshot {
        let hash = Sha256Digest::from_bytes(b"baseline-evidence");
        DirectDelegationSnapshot {
            operator_decision: false,
            caller: CallerAuthority {
                actor_id: ActorId::new("uid:1000").unwrap(),
                role: CallerRole::HumanOperator,
            },
            caller_agent: None,
            target_agent_id,
            target_project_id: project_id,
            requested_level: requested_level.to_owned(),
            mission_id,
            mission_state: "active".to_owned(),
            mission_project_id: project_id,
            mission_owner_kind: "user".to_owned(),
            mission_owner_user_id: Some("uid:1000".to_owned()),
            mission_owner_agent_id: None,
            mission_leader_agent_id: None,
            prior_delegated_owner_agent_id: None,
            mission_owner_epoch: 0,
            mission_revision: Revision::new(1),
            requested_mission_revision: Revision::new(1),
            role_binding_ref: "binding:leader".to_owned(),
            scope_ref: "scope:default".to_owned(),
            ancestor_chain,
            proposed_owner: Some(owner),
            evidence: Some(DirectDelegationEvidenceSnapshot {
                evidence_id: "ev-1".to_owned(),
                kind: "observation".to_owned(),
                available: true,
                project_id: Some(project_id),
                mission_id: Some(mission_id),
                expected_digest: Some(hash),
                observed_digest: Some(hash),
            }),
            model_calls_forbidden: false,
            chain_stalled: false,
            chain_consecutive_turns: 0,
            chain_max_no_progress_turns: 8,
            objective: "Direct N+2 cap baseline".to_owned(),
            envelope_expected_revision: Revision::INITIAL,
        }
    }

    fn hierarchy_node_fixture(
        agent_id: AgentId,
        level: &str,
        project_id: Option<ProjectId>,
        organization_parent_id: Option<AgentId>,
    ) -> HierarchyAgentSnapshot {
        HierarchyAgentSnapshot {
            agent_id,
            level: level.to_owned(),
            state: format!("{}", AgentState::Active),
            revision: Revision::new(1),
            project_id,
            organization_parent_id,
        }
    }

    #[test]
    fn enforce_direct_delegation_baseline_matches_global_n2_cap_exemption() {
        let project_id = ProjectId::from_u128(0x72b9_3001);
        let mission_id = MissionId::from_u128(0x72b9_3002);
        let n2_global = AgentId::from_u128(0x72b9_3010);
        let n2_proj = AgentId::from_u128(0x72b9_3011);
        let n1_proj = AgentId::from_u128(0x72b9_3012);
        let n0_target = AgentId::from_u128(0x72b9_3013);

        let n2_global_node = hierarchy_node_fixture(n2_global, "N+2", None, None);
        let n2_proj_node =
            hierarchy_node_fixture(n2_proj, "N+2", Some(project_id), Some(n2_global));
        let n1_proj_node = hierarchy_node_fixture(n1_proj, "N+1", Some(project_id), Some(n2_proj));

        assert!(
            enforce_direct_delegation_baseline(&make_baseline_delegation_snap(
                project_id,
                mission_id,
                "N+2",
                n2_proj,
                vec![n2_global_node.clone()],
                n2_global_node.clone(),
            ))
            .is_ok()
        );
        assert!(
            enforce_direct_delegation_baseline(&make_baseline_delegation_snap(
                project_id,
                mission_id,
                "N",
                n0_target,
                vec![n1_proj_node, n2_proj_node.clone(), n2_global_node],
                n2_proj_node.clone(),
            ))
            .is_ok()
        );
        assert!(
            enforce_direct_delegation_baseline(&make_baseline_delegation_snap(
                project_id,
                mission_id,
                "N+2",
                AgentId::from_u128(0x72b9_3014),
                vec![n2_proj_node.clone()],
                n2_proj_node,
            ))
            .is_err()
        );
    }
}

#[cfg(test)]
#[path = "decisions/agent_role_binding_tests.rs"]
mod agent_role_binding_tests;

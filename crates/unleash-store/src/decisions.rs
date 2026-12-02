//! Persistance append-only des décisions métier F004/F017 (`domain_decisions`).
//!
//! Couvre les 5 opérations : `RecordGoalDecision`, `RecordMissionDecision`,
//! `RecordDeclassificationDecision`, `GetDecision` et `ListDecisions`.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AgentId, AgentLevel, AgentState, AuthorityGeneration, CommandId, DaemonMode,
    GoalId, InvocationId, MissionId, ProjectId, ReceiptId, RequestId, Revision, Sequence,
    Sha256Digest, TimestampMs,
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
use crate::policies_secrets::{
    AlertSeverity, CallerAuthority, CallerRole, NewAlertSpec, SubjectKind,
    ensure_subject_not_blocked_tx, record_alert_tx,
};
use crate::{CommitOutcome, SnapshotProjection, StoreError, UnleashStore};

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
        if req.reason.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "RecordGoalDecision exige un reason non vide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("RecordGoalDecision", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_record_goal_decision(tx, &config, now_ms, &req, command_digest)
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
        if req.reason.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "RecordMissionDecision exige un reason non vide".to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("RecordMissionDecision", &req)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_record_mission_decision(tx, &config, now_ms, &req, command_digest)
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
    reason = "Transaction atomique RecordGoalDecision : contrôles d'epoch, autorité, critères, transition et journalisation"
)]
fn tx_record_goal_decision(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &RecordGoalDecisionRequest,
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
        });
    }

    let goal = read_goal_conn(tx, req.goal_id)?;
    if matches!(goal.state.as_str(), "achieved" | "cancelled") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("goal {} déjà terminal ({})", req.goal_id, goal.state),
        });
    }
    if goal.revision != req.expected_revision || req.reviewed_revision != goal.revision {
        return Err(StoreError::RevisionConflict {
            current_revision: goal.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }
    if req.owner_epoch != goal.owner_epoch {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::OwnerEpochChanged),
            message: format!(
                "owner_epoch périmé pour goal {} : attendu {}, courant {}",
                req.goal_id, req.owner_epoch, goal.owner_epoch
            ),
        });
    }

    verify_closure_authority_tx(
        tx,
        goal.completion_policy,
        goal.owner_agent_id.map(|id| id.to_string()).as_deref(),
        &req.decided_by_principal_id,
        req.human_override,
    )?;

    if req.verdict == ClosureVerdict::Accept {
        ensure_no_unresolved_goal_actions_tx(tx, req.goal_id)?;
        ensure_goal_quiescent_tx(tx, req.goal_id)?;
        if !req.criteria_satisfied {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DoneNotMet),
                message: format!("critères de fin non satisfaits pour goal {}", req.goal_id),
            });
        }
    }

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

    tx.execute(
        "UPDATE goals SET state = ?1, revision = ?2 WHERE goal_id = ?3",
        params![
            next_state,
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            req.goal_id.to_string(),
        ],
    )?;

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

    let decision = read_decision_conn(tx, decision_id)?;
    Ok(DomainDecisionResult {
        receipt: committed.receipt,
        decision,
        resulting_subject_state: Some(next_state.to_owned()),
        replayed: false,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique RecordMissionDecision : contrôles d'epoch, autorité, critères, transition et journalisation"
)]
fn tx_record_mission_decision(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &RecordMissionDecisionRequest,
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
        });
    }

    let mission = read_mission_conn(tx, req.mission_id)?;
    if matches!(mission.state.as_str(), "succeeded" | "failed" | "cancelled") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!(
                "mission {} déjà terminale ({})",
                req.mission_id, mission.state
            ),
        });
    }
    if mission.revision != req.expected_revision || req.reviewed_revision != mission.revision {
        return Err(StoreError::RevisionConflict {
            current_revision: mission.revision,
            expected_revision: req.expected_revision,
            command_id: Some(req.command_id),
        });
    }

    let active_epoch: Option<i64> = tx.query_row(
        "SELECT MAX(assignment_epoch) FROM mission_assignments
          WHERE mission_id = ?1 AND state = 'active'",
        [req.mission_id.to_string()],
        |r| r.get(0),
    )?;
    let expected_epoch_i64: i64 = match active_epoch {
        Some(ep) => ep,
        None => tx.query_row(
            "SELECT COALESCE(MAX(assignment_epoch), 0) FROM mission_assignments
              WHERE mission_id = ?1",
            [req.mission_id.to_string()],
            |r| r.get(0),
        )?,
    };
    let expected_epoch = u64::try_from(expected_epoch_i64).unwrap_or(0);
    if expected_epoch != req.owner_epoch {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::OwnerEpochChanged),
            message: format!(
                "owner_epoch périmé pour mission {} : attendu {}, courant {expected_epoch}",
                req.mission_id, req.owner_epoch
            ),
        });
    }

    verify_closure_authority_tx(
        tx,
        mission.completion_policy,
        mission.owner_agent_id.map(|id| id.to_string()).as_deref(),
        &req.decided_by_principal_id,
        req.human_override,
    )?;

    if matches!(req.verdict, ClosureVerdict::Accept | ClosureVerdict::Fail) {
        ensure_no_unresolved_mission_actions_tx(tx, req.mission_id)?;
        ensure_mission_quiescent_tx(tx, req.mission_id)?;
    }
    if req.verdict == ClosureVerdict::Accept && !req.criteria_satisfied {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DoneNotMet),
            message: format!(
                "critères de fin non satisfaits pour mission {}",
                req.mission_id
            ),
        });
    }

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

    tx.execute(
        "UPDATE missions SET state = ?1, revision = ?2 WHERE mission_id = ?3",
        params![
            next_state,
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            req.mission_id.to_string(),
        ],
    )?;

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

    let decision = read_decision_conn(tx, decision_id)?;
    Ok(DomainDecisionResult {
        receipt: committed.receipt,
        decision,
        resulting_subject_state: Some(next_state.to_owned()),
        replayed: false,
    })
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
    })
}

fn verify_closure_authority_tx(
    tx: &Transaction<'_>,
    policy: CompletionPolicy,
    owner_agent_id: Option<&str>,
    decided_by_principal_id: &str,
    human_override: bool,
) -> Result<(), StoreError> {
    let principal_kind = require_active_principal_tx(tx, decided_by_principal_id)?;
    let allowed = match policy {
        CompletionPolicy::Human => principal_kind == "user",
        CompletionPolicy::Mechanical => {
            matches!(principal_kind.as_str(), "system" | "service")
                || (principal_kind == "user" && human_override)
        }
        CompletionPolicy::OwnerAgent => {
            if principal_kind == "user" && human_override {
                true
            } else if principal_kind == "agent" {
                owner_agent_id.is_some_and(|owner| {
                    decided_by_principal_id == owner
                        || decided_by_principal_id == format!("agent:{owner}")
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
                "principal '{decided_by_principal_id}' ({principal_kind}) non habilité pour completion_policy={}",
                policy.as_str()
            ),
        });
    }
    Ok(())
}

fn ensure_no_unresolved_goal_actions_tx(
    tx: &Transaction<'_>,
    goal_id: GoalId,
) -> Result<(), StoreError> {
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
    if let Some(action_str) = unresolved {
        let action_id: ActionId = action_str.parse()?;
        return Err(StoreError::ActionOutcomeUnknown {
            action_id,
            detail: format!(
                "action en état outcome_unknown bloque l'acceptation du goal {goal_id}"
            ),
        });
    }
    Ok(())
}

fn ensure_goal_quiescent_tx(tx: &Transaction<'_>, goal_id: GoalId) -> Result<(), StoreError> {
    let active_mission: Option<String> = tx
        .query_row(
            "SELECT mission_id FROM missions
              WHERE goal_id = ?1
                AND state NOT IN ('succeeded', 'failed', 'cancelled')
              LIMIT 1",
            [goal_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(mid) = active_mission {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DoneNotMet),
            message: format!("goal {goal_id} non quiescent : mission {mid} encore non terminale"),
        });
    }
    let active_run: Option<String> = tx
        .query_row(
            "SELECT r.run_id
               FROM workflow_runs r
               JOIN missions m ON m.mission_id = r.mission_id
              WHERE m.goal_id = ?1
                AND r.state NOT IN ('succeeded', 'failed', 'cancelled')
              LIMIT 1",
            [goal_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(rid) = active_run {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DoneNotMet),
            message: format!("goal {goal_id} non quiescent : run {rid} encore non terminal"),
        });
    }
    Ok(())
}

fn ensure_mission_quiescent_tx(
    tx: &Transaction<'_>,
    mission_id: MissionId,
) -> Result<(), StoreError> {
    let active_run: Option<String> = tx
        .query_row(
            "SELECT run_id FROM workflow_runs
              WHERE mission_id = ?1
                AND state NOT IN ('succeeded', 'failed', 'cancelled')
              LIMIT 1",
            [mission_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(rid) = active_run {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DoneNotMet),
            message: format!("mission {mission_id} non quiescente : run {rid} encore non terminal"),
        });
    }
    Ok(())
}

fn ensure_no_unresolved_mission_actions_tx(
    tx: &Transaction<'_>,
    mission_id: MissionId,
) -> Result<(), StoreError> {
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
    if let Some(action_str) = unresolved {
        let action_id: ActionId = action_str.parse()?;
        return Err(StoreError::ActionOutcomeUnknown {
            action_id,
            detail: format!(
                "action en état outcome_unknown bloque l'acceptation de la mission {mission_id}"
            ),
        });
    }
    Ok(())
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
    pub evidence_bundle_id: String,
    /// Révision attendue optionnelle de la mission cible.
    pub mission_revision: Option<Revision>,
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
    /// Vrai si le bundle existe et reste disponible (`availability = 'available'`).
    pub available: bool,
    /// Projet de rattachement du bundle lorsqu'il est connu.
    pub project_id: Option<ProjectId>,
    /// Mission de rattachement éventuelle du bundle.
    pub mission_id: Option<MissionId>,
    /// Empreinte attendue / référencée par le bundle.
    pub expected_digest: Option<Sha256Digest>,
    /// Empreinte réelle de l'objet CAS associé si vérifiée.
    pub observed_digest: Option<Sha256Digest>,
}

/// Snapshot transactionnel fourni par [`UnleashStore::create_agent_direct_delegation`]
/// au vérificateur hiérarchique pur (`unleash-harness`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectDelegationSnapshot {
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
    /// Révision courante persistée de la mission.
    pub mission_revision: Revision,
    /// Révision de mission attendue par le client si fournie.
    pub requested_mission_revision: Option<Revision>,
    /// Chaîne des ancêtres de bas en haut en partant de `organization_parent_id`.
    pub ancestor_chain: Vec<HierarchyAgentSnapshot>,
    /// Enregistrement du propriétaire proposé.
    pub proposed_owner: Option<HierarchyAgentSnapshot>,
    /// Métadonnées de disponibilité et portée du bundle de preuves.
    pub evidence: DirectDelegationEvidenceSnapshot,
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
    level: String,
    organization_parent_id: String,
    mission_id: MissionId,
    owner_agent_id: String,
    scope_ref: String,
    role_binding_ref: String,
    objective: String,
    evidence_bundle_id: String,
    #[serde(default)]
    mission_revision: Option<Revision>,
    #[serde(default)]
    scope_revision: Option<Revision>,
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
    Ok(DirectDelegationCoordinates {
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
        || coords.evidence_bundle_id.trim().is_empty()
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

    if let Some(expected_mission_rev) = coords.mission_revision
        && mission.revision != expected_mission_rev
    {
        return Err(StoreError::RevisionConflict {
            current_revision: mission.revision,
            expected_revision: expected_mission_rev,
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
    let evidence = load_delegation_evidence_tx(tx, &coords.evidence_bundle_id)?;
    if evidence.project_id.is_some() && evidence.project_id != Some(project_id) {
        return Err(StoreError::NotFound(
            "evidence bundle introuvable dans ce projet".to_owned(),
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
        mission_revision: mission.revision,
        requested_mission_revision: coords.mission_revision,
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
            coords.role_binding_ref,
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
        "role_binding_ref": coords.role_binding_ref,
        "scope_ref": coords.scope_ref,
        "scope_revision": scope_rev,
        "objective": coords.objective,
        "evidence_bundle_id": coords.evidence_bundle_id,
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
    if let Some((principal_id, _kind, state)) = existing {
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

fn read_hierarchy_agent_optional_tx(
    conn: &Connection,
    agent_id: AgentId,
) -> Result<Option<HierarchyAgentSnapshot>, StoreError> {
    let row: Option<(String, String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT level, state, project_id, organization_parent_id
               FROM agents
              WHERE agent_id = ?1",
            [agent_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    row.map(|(level, state, proj_opt, parent_opt)| {
        Ok(HierarchyAgentSnapshot {
            agent_id,
            level,
            state,
            project_id: proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?,
            organization_parent_id: parent_opt.map(|s| s.parse::<AgentId>()).transpose()?,
        })
    })
    .transpose()
}

fn load_ancestor_chain_tx(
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

fn load_delegation_evidence_tx(
    conn: &Connection,
    evidence_id: &str,
) -> Result<DirectDelegationEvidenceSnapshot, StoreError> {
    let row: Option<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    )> = conn
        .query_row(
            "SELECT e.availability,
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
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((availability, proj_opt, miss_opt, obj_hash_opt, obj_state)) = row else {
        return Err(StoreError::NotFound(format!(
            "evidence bundle '{evidence_id}' introuvable"
        )));
    };
    let digest = obj_hash_opt
        .map(|s| s.parse::<Sha256Digest>())
        .transpose()?;
    Ok(DirectDelegationEvidenceSnapshot {
        evidence_id: evidence_id.to_owned(),
        available: availability == "available" && obj_state == "live",
        project_id: proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?,
        mission_id: miss_opt.map(|s| s.parse::<MissionId>()).transpose()?,
        expected_digest: digest,
        observed_digest: digest,
    })
}

fn enforce_direct_delegation_baseline(snap: &DirectDelegationSnapshot) -> Result<(), StoreError> {
    if !snap.evidence.available {
        return Err(StoreError::EvidenceUnavailable(format!(
            "evidence bundle '{}' indisponible",
            snap.evidence.evidence_id
        )));
    }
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
    if parent.level == "N" || snap.ancestor_chain.len() >= 3 {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "quatrième niveau hiérarchique interdit (max 3 niveaux N+2/N+1/N)".to_owned(),
        });
    }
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

/// Résumé d'une passe de consommation de réveils managers (`consume_pending_manager_wakeups`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ManagerWakeupBatchSummary {
    /// Invocations `control` nouvellement mises en file.
    pub queued_invocations: Vec<InvocationId>,
    /// Dernier curseur d'événement durable émis (`ManagerWakeupQueued` ou `DecisionStalled`).
    pub latest_event_cursor: Option<EventCursor>,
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
            let Some((subject_kind, subject_id, effective_proj)) =
                resolve_message_chain_subject_conn(tx, mission_id, recipient_agent_id, project_id)?
            else {
                return Ok(MessageDecisionGateResult {
                    stalled: false,
                    stalled_event_cursor: None,
                });
            };
            let Some(chain) = read_decision_chain_conn(
                tx,
                &subject_kind,
                &subject_id,
                MANAGER_DECISION_CATEGORY,
            )?
            else {
                return Ok(MessageDecisionGateResult {
                    stalled: false,
                    stalled_event_cursor: None,
                });
            };
            if chain.state == "stalled"
                || chain.consecutive_turns.saturating_add(chain.reserved_turns)
                    >= chain.max_no_progress_turns
            {
                let cursor = stall_decision_chain_tx(tx, &config, now_ms, &chain, effective_proj)?;
                return Ok(MessageDecisionGateResult {
                    stalled: true,
                    stalled_event_cursor: cursor,
                });
            }
            Ok(MessageDecisionGateResult {
                stalled: false,
                stalled_event_cursor: None,
            })
        })
    }

    /// Enregistre le résultat d'un tour de décision (`cost_micros`, progression éventuelle),
    /// met à jour `decision_chains` et finalise l'invocation associée si demandé.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la chaîne est close ou la persistance échoue.
    pub fn record_decision_chain_turn_outcome(
        &self,
        req: DecisionChainTurnOutcomeRequest,
    ) -> Result<DecisionChainRecord, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_record_decision_chain_turn_outcome(tx, &config, now_ms, &req)
        })
    }

    /// Réarme une chaîne de décision suite à une révision humaine explicite (`ReviseMission` / `ReviseGoal`)
    /// sans jamais réinitialiser `cumulative_turns` ni `cumulative_cost_micros`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la mise à jour échoue.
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
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            let Some(chain) = read_decision_chain_conn(tx, &sk, &sid, MANAGER_DECISION_CATEGORY)?
            else {
                return Ok(None);
            };
            if chain.state == "closed" {
                return Ok(None);
            }
            let rev_event_id = if let Some(cur) = revision_cursor {
                tx.query_row(
                    "SELECT event_id FROM events WHERE stream_id = ?1 AND sequence = ?2",
                    params![
                        cur.stream_id.to_string(),
                        i64::try_from(cur.sequence.as_u64()).unwrap_or(i64::MAX)
                    ],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .map(|s| parse_uuid(&s))
                .transpose()?
            } else {
                None
            };
            let ev_id = rev_event_id.unwrap_or_else(|| config.id_generator.new_uuid());
            if chain.last_progress_event_id == Some(ev_id) {
                return Ok(None);
            }

            let next_rev = chain.revision.next();
            tx.execute(
                "UPDATE decision_chains
                    SET consecutive_turns = 0,
                        state = 'open',
                        last_progress_event_id = CASE
                            WHEN EXISTS(SELECT 1 FROM events WHERE event_id = ?1) THEN ?1
                            ELSE last_progress_event_id
                        END,
                        revision = ?2
                  WHERE decision_chain_id = ?3",
                params![
                    ev_id.to_string(),
                    i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
                    chain.decision_chain_id.to_string(),
                ],
            )?;
            resolve_stalled_alert_tx(tx, now_ms, chain.decision_chain_id)?;
            let updated = read_decision_chain_by_id_conn(tx, chain.decision_chain_id, project_id)?
                .ok_or_else(|| {
                    StoreError::InvariantViolation(
                        "chaîne de décision réarmée introuvable".to_owned(),
                    )
                })?;
            let (_, cursor) = append_decision_chain_event_tx(
                tx,
                &config,
                now_ms,
                chain.decision_chain_id,
                updated.revision,
                project_id,
                "DecisionChainRearmed",
                &json!({
                    "decision_chain_id": updated.decision_chain_id,
                    "subject_kind": updated.subject_kind,
                    "subject_id": updated.subject_id,
                    "consecutive_turns": updated.consecutive_turns,
                    "cumulative_turns": updated.cumulative_turns,
                    "reserved_turns": updated.reserved_turns,
                    "cumulative_cost_micros": updated.cumulative_cost_micros,
                    "last_progress_event_id": ev_id,
                    "state": updated.state,
                    "reason": reason_owned,
                }),
            )?;
            Ok(Some((updated, cursor)))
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
        let unit_revision = Revision::new(u64::try_from(rev_raw).unwrap_or(0));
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
            if still_queued != Some(i64::try_from(unit_revision.as_u64()).unwrap_or(i64::MAX)) {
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

    /// Consomme les messages humains et items mailbox en attente pour les managers (`N+1`/`N+2`),
    /// applique le contrôle de chaîne `decision_chains`, crée l'invocation `control` bornée
    /// (ou bloque sur `DecisionStalled`) et atteste son éligibilité dans le même pool global (`FUN-012`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'état ou le stockage est incohérent.
    pub fn consume_pending_manager_wakeups(&self) -> Result<ManagerWakeupBatchSummary, StoreError> {
        let has_work: bool = self.read_snapshot(|conn, _| {
            let pending: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM conversation_messages
                     WHERE needs_processing = 1 AND scheduled_invocation_id IS NULL
                 ) OR EXISTS(
                    SELECT 1 FROM mailbox_items WHERE state = 'pending'
                 )",
                [],
                |r| r.get(0),
            )?;
            Ok(pending)
        })?;
        if !has_work {
            return Ok(ManagerWakeupBatchSummary::default());
        }

        let manifest_bytes = br#"{"schema_version":1,"kind":"manager_wakeup","entries":[]}"#;
        let staged = stage_cas_bytes(
            self,
            manifest_bytes,
            "application/json",
            "evidence",
            "system:manager-wakeup",
            "manager_wakeup_manifest",
        )?;

        let config = self.config().clone();
        let staged_clone = staged.clone();
        let res = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            tx_consume_pending_manager_wakeups(tx, &config, now_ms, &staged_clone)
        });
        match res {
            Ok((summary, used_cas)) => {
                if !used_cas {
                    release_staged_pin(self, &staged);
                }
                Ok(summary)
            }
            Err(err) => {
                release_staged_pin(self, &staged);
                Err(err)
            }
        }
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

    let payload: Value = serde_json::from_str(&payload_raw).unwrap_or(Value::Null);
    let explicit_chain = payload
        .get("decision_chain_id")
        .and_then(Value::as_str)
        .map(parse_uuid)
        .transpose()?;

    if explicit_chain.is_none()
        && event_type != "ManagerWakeupQueued"
        && actor_ref == "test:admission-bench"
    {
        return Ok(None);
    }

    let proj_id = proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?;
    let chain = if let Some(chain_id) = explicit_chain {
        read_decision_chain_by_id_conn(tx, chain_id, proj_id)?
    } else if event_type == "ManagerWakeupQueued" {
        let agent_id: AgentId = agent_str.parse()?;
        let (sk, sid, resolved_proj) =
            resolve_message_chain_subject_conn(tx, None, Some(agent_id), proj_id)?
                .unwrap_or_else(|| ("agent".to_owned(), agent_str.clone(), proj_id));
        Some(ensure_open_decision_chain_tx(
            tx,
            config,
            &sk,
            &sid,
            MANAGER_DECISION_CATEGORY,
            resolved_proj,
        )?)
    } else {
        None
    };

    Ok(chain.map(|chain| ControlInvocationChainContext {
        agent_str,
        level,
        proj_id,
        chain,
    }))
}

/// Vérifie et réserve un tour sur la chaîne de décision avant l'admission d'une invocation
/// de contrôle manager (`admission::commit_selection`).
///
/// Retourne `Ok(None)` pour les invocations synthétiques hors chaîne (ex: bancs `admission_fixture`).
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

    if chain.state == "closed" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("chaîne de décision {} déjà close", chain.decision_chain_id),
        });
    }

    let already_reserved: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM events
             WHERE aggregate_type = 'decision_chain'
               AND aggregate_id = ?1
               AND event_type = 'DecisionChainTurnReserved'
               AND json_extract(payload_json, '$.invocation_id') = ?2
         ) AND NOT EXISTS(
            SELECT 1 FROM events
             WHERE aggregate_type = 'decision_chain'
               AND aggregate_id = ?1
               AND event_type = 'DecisionChainTurnFinished'
               AND json_extract(payload_json, '$.invocation_id') = ?2
         )",
        params![
            chain.decision_chain_id.to_string(),
            invocation_id.to_string()
        ],
        |r| r.get(0),
    )?;
    if already_reserved {
        return Ok(Some(DecisionChainReservationOutcome::AlreadyReserved(
            chain,
        )));
    }

    if chain.state == "stalled"
        || chain.consecutive_turns.saturating_add(chain.reserved_turns)
            >= chain.max_no_progress_turns
    {
        let _ = stall_decision_chain_tx(tx, config, now_ms, &chain, proj_id)?;
        let stalled =
            read_decision_chain_by_id_conn(tx, chain.decision_chain_id, proj_id)?.unwrap_or(chain);
        return Ok(Some(DecisionChainReservationOutcome::Stalled(stalled)));
    }

    let next_reserved = chain.reserved_turns.saturating_add(1);
    let next_rev = chain.revision.next();
    tx.execute(
        "UPDATE decision_chains
            SET reserved_turns = ?1, revision = ?2
          WHERE decision_chain_id = ?3 AND state = 'open'",
        params![
            i64::from(next_reserved),
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            chain.decision_chain_id.to_string(),
        ],
    )?;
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

struct PendingMessageRow {
    message_id: Uuid,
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

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct WakeupGroupKey {
    subject_kind: String,
    subject_id: String,
    recipient_agent_id: AgentId,
}

#[derive(Default)]
struct WakeupGroup {
    project_id: Option<ProjectId>,
    mission_id: Option<MissionId>,
    message_ids: Vec<Uuid>,
    mailbox_item_ids: Vec<Uuid>,
    source_event_ids: Vec<Uuid>,
}

#[expect(
    clippy::too_many_lines,
    reason = "Consommation transactionnelle atomique des réveils managers et attestation dans le pool global"
)]
fn tx_consume_pending_manager_wakeups(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    staged_manifest: &StagedCasObject,
) -> Result<(ManagerWakeupBatchSummary, bool), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if daemon.mode != DaemonMode::Ready {
        return Ok((ManagerWakeupBatchSummary::default(), false));
    }

    let pending_messages = load_pending_messages_tx(tx)?;
    let pending_mailbox = load_pending_mailbox_tx(tx)?;
    if pending_messages.is_empty() && pending_mailbox.is_empty() {
        return Ok((ManagerWakeupBatchSummary::default(), false));
    }

    let mut message_recipients_by_event: BTreeMap<Uuid, AgentId> = BTreeMap::new();
    for msg in &pending_messages {
        if let (Some(ev_id), Some(recipient)) = (msg.causation_event_id, msg.recipient_agent_id) {
            message_recipients_by_event.insert(ev_id, recipient);
        }
    }

    let mut groups: BTreeMap<WakeupGroupKey, WakeupGroup> = BTreeMap::new();
    let mut non_waking_messages = Vec::new();

    for msg in pending_messages {
        let resolved_mission = msg.mission_id.or_else(|| {
            if msg.subject_kind == "mission" {
                msg.subject_id.parse::<MissionId>().ok()
            } else {
                None
            }
        });
        let target_agent =
            resolve_wakeup_target_agent_tx(tx, msg.recipient_agent_id, resolved_mission)?;
        let Some(recipient_agent_id) = target_agent else {
            non_waking_messages.push(msg.message_id);
            continue;
        };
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
        let group = groups.entry(key).or_default();
        if group.project_id.is_none() {
            group.project_id = eff_proj;
        }
        if group.mission_id.is_none() {
            group.mission_id = resolved_mission;
        }
        group.message_ids.push(msg.message_id);
        if let Some(ev_id) = msg.causation_event_id {
            group.source_event_ids.push(ev_id);
        }
    }

    for mb in pending_mailbox {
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
        if mb
            .coalescing_key
            .as_deref()
            .is_some_and(|k| k == "ordinary_log")
        {
            mark_mailbox_state_tx(tx, mb.mailbox_item_id, "delivered")?;
            continue;
        }
        if let Some(primary) = message_recipients_by_event.get(&mb.event_id)
            && *primary == mb.recipient_agent_id
            && let Some((_, group)) = groups
                .iter_mut()
                .find(|(k, _)| k.recipient_agent_id == mb.recipient_agent_id)
        {
            group.mailbox_item_ids.push(mb.mailbox_item_id);
            continue;
        }
        let payload_val: Value = serde_json::from_str(&mb.payload_raw).unwrap_or(Value::Null);
        let parsed_mid = payload_val
            .get("mission_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<MissionId>().ok());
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
        let group = groups.entry(key).or_default();
        if group.project_id.is_none() {
            group.project_id = eff_proj;
        }
        if group.mission_id.is_none() {
            group.mission_id = parsed_mid;
        }
        group.mailbox_item_ids.push(mb.mailbox_item_id);
        group.source_event_ids.push(mb.event_id);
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

    for (key, group) in groups {
        let forbidden = if let Some(mid) = group.mission_id {
            mission_has_forbidden_active_run_tx(tx, mid)?
        } else {
            false
        };
        if forbidden {
            clear_group_messages_and_mailbox_tx(tx, &group, None)?;
            continue;
        }

        let agent_active_inv: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM invocations
                 WHERE agent_id = ?1 AND state NOT IN ('completed', 'failed', 'cancelled')
             )",
            [key.recipient_agent_id.to_string()],
            |r| r.get(0),
        )?;
        if agent_active_inv {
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
        if chain.state == "stalled"
            || chain.consecutive_turns.saturating_add(chain.reserved_turns)
                >= chain.max_no_progress_turns
        {
            if let Some(cursor) =
                stall_decision_chain_tx(tx, config, now_ms, &chain, group.project_id)?
            {
                summary.latest_event_cursor = Some(cursor);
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
        if agent_info.state == "dormant" {
            tx.execute(
                "UPDATE agents SET state = 'eligible', revision = revision + 1
                  WHERE agent_id = ?1 AND state = 'dormant'",
                [key.recipient_agent_id.to_string()],
            )?;
        }

        let session_id =
            ensure_open_session_for_agent_tx(tx, config, now_ms, key.recipient_agent_id)?;
        let manifest_hash = if let Some(h) = manifest_hash_opt {
            h
        } else {
            ensure_wakeup_observer_principal_tx(tx, now_ms)?;
            let h = publish_staged_cas_tx(tx, config, now_ms, staged_manifest)?;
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
                "coalesced_event_ids": group.source_event_ids,
            }),
        )?;
        summary.latest_event_cursor = Some(trigger_cursor);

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

    Ok((summary, cas_published))
}

fn load_pending_messages_tx(conn: &Connection) -> Result<Vec<PendingMessageRow>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT cm.message_id, c.project_id, c.mission_id, c.subject_kind, c.subject_id,
                cm.recipient_agent_id, cm.causation_event_id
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
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (msg_id, proj, miss, sk, sid, rec, cause) = row?;
        out.push(PendingMessageRow {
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
    tx.execute(
        "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES(?1, 'system', ?1, 'active', ?2)",
        params![MANAGER_WAKEUP_OBSERVER_PRINCIPAL, now_ms.as_i64()],
    )?;
    Ok(())
}

fn read_admission_source_revision_conn(conn: &Connection) -> Result<Revision, StoreError> {
    let val: i64 = conn.query_row(
        "SELECT revision FROM admission_source_clock WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    Ok(Revision::new(u64::try_from(val).unwrap_or(0)))
}

fn resolve_message_chain_subject_conn(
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
        let mission_row: Option<(String, String)> = conn
            .query_row(
                "SELECT mission_id, project_id FROM missions
                  WHERE state NOT IN ('succeeded', 'failed', 'cancelled')
                    AND (leader_agent_id = ?1 OR owner_agent_id = ?1)
                  ORDER BY mission_id ASC
                  LIMIT 1",
                [aid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((mid_str, proj_str)) = mission_row {
            let proj = proj_str.parse::<ProjectId>()?;
            return Ok(Some(("mission".to_owned(), mid_str, Some(proj))));
        }
        return Ok(Some(("agent".to_owned(), aid.to_string(), project_id)));
    }
    Ok(None)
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
    let candidate_json = if let Some(pid) = project_id {
        let proj_extra: Option<String> = conn
            .query_row(
                "SELECT extra_typed_json FROM settings WHERE scope_kind = 'project' AND scope_id = ?1",
                [pid.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        proj_extra.and_then(|raw| extract_max_turns_value(&raw).transpose())
    } else {
        None
    };
    if let Some(parsed) = candidate_json {
        return parsed;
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
    let parsed: Value = serde_json::from_str(extra_json).unwrap_or(Value::Null);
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
    let proj_opt = if subject_kind == "mission" {
        subject_id
            .parse::<MissionId>()
            .ok()
            .and_then(|mid| read_mission_conn(conn, mid).ok())
            .map(|m| m.project_id)
    } else if subject_kind == "goal" {
        subject_id
            .parse::<GoalId>()
            .ok()
            .and_then(|gid| read_goal_conn(conn, gid).ok())
            .map(|g| g.project_id)
    } else {
        None
    };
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
    row.map(|raw| hydrate_decision_chain_record(conn, raw, project_id))
        .transpose()
}

fn hydrate_decision_chain_record(
    conn: &Connection,
    raw: RawDecisionChainRow,
    project_id: Option<ProjectId>,
) -> Result<DecisionChainRecord, StoreError> {
    let chain_id = parse_uuid(&raw.decision_chain_id)?;
    let cumulative_cost_raw: i64 = conn.query_row(
        "SELECT COALESCE(
            (SELECT CAST(json_extract(payload_json, '$.cumulative_cost_micros') AS INTEGER)
               FROM events
              WHERE aggregate_type = 'decision_chain'
                AND aggregate_id = ?1
                AND json_extract(payload_json, '$.cumulative_cost_micros') IS NOT NULL
              ORDER BY sequence DESC
              LIMIT 1),
            0
         )",
        [chain_id.to_string()],
        |r| r.get(0),
    )?;
    let max_turns = read_max_no_progress_turns_conn(conn, project_id)?;
    Ok(DecisionChainRecord {
        decision_chain_id: chain_id,
        subject_kind: raw.subject_kind,
        subject_id: raw.subject_id,
        category: raw.category,
        parent_chain_id: raw.parent_chain_id.as_deref().map(parse_uuid).transpose()?,
        policy_version: raw.policy_version,
        consecutive_turns: u32::try_from(raw.consecutive_turns).unwrap_or(u32::MAX),
        cumulative_turns: u32::try_from(raw.cumulative_turns).unwrap_or(u32::MAX),
        reserved_turns: u32::try_from(raw.reserved_turns).unwrap_or(u32::MAX),
        cumulative_cost_micros: u64::try_from(cumulative_cost_raw).unwrap_or(0),
        last_progress_event_id: raw
            .last_progress_event_id
            .as_deref()
            .map(parse_uuid)
            .transpose()?,
        state: raw.state,
        revision: Revision::new(u64::try_from(raw.revision).unwrap_or(0)),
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
) -> Result<Option<EventCursor>, StoreError> {
    let newly_stalled = chain.state != "stalled";
    let target_rev = if newly_stalled {
        let next = chain.revision.next();
        tx.execute(
            "UPDATE decision_chains SET state = 'stalled', revision = ?1 WHERE decision_chain_id = ?2",
            params![
                i64::try_from(next.as_u64()).unwrap_or(i64::MAX),
                chain.decision_chain_id.to_string(),
            ],
        )?;
        next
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

#[expect(
    clippy::too_many_lines,
    reason = "Règlement atomique d'un tour sur chaîne avec finalisation optionnelle de l'invocation"
)]
fn tx_record_decision_chain_turn_outcome(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &DecisionChainTurnOutcomeRequest,
) -> Result<DecisionChainRecord, StoreError> {
    if req.finalize_invocation_as_completed {
        finalize_control_invocation_tx(tx, now_ms, req.invocation_id)?;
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

    let already_settled: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM events
             WHERE aggregate_type = 'decision_chain'
               AND aggregate_id = ?1
               AND event_type = 'DecisionChainTurnFinished'
               AND json_extract(payload_json, '$.invocation_id') = ?2
         )",
        params![
            chain.decision_chain_id.to_string(),
            req.invocation_id.to_string()
        ],
        |r| r.get(0),
    )?;
    if already_settled {
        return Ok(chain);
    }

    let was_reserved: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM events
             WHERE aggregate_type = 'decision_chain'
               AND aggregate_id = ?1
               AND event_type = 'DecisionChainTurnReserved'
               AND json_extract(payload_json, '$.invocation_id') = ?2
         )",
        params![
            chain.decision_chain_id.to_string(),
            req.invocation_id.to_string()
        ],
        |r| r.get(0),
    )?;

    let next_reserved = if was_reserved {
        chain.reserved_turns.saturating_sub(1)
    } else {
        chain.reserved_turns
    };
    let next_cumulative = chain.cumulative_turns.saturating_add(1);
    let next_cost = chain.cumulative_cost_micros.saturating_add(req.cost_micros);

    let admissible_fresh = req.progress_event_id.filter(|ev_id| {
        req.progress_kind
            .is_some_and(DecisionChainProgressKind::is_admissible)
            && chain.last_progress_event_id != Some(*ev_id)
    });

    let (next_consecutive, next_progress_event_id, next_state) =
        if let Some(ev_id) = admissible_fresh {
            let rearmed_state = if chain.state == "stalled"
                && req.progress_kind == Some(DecisionChainProgressKind::HumanMandateRevision)
            {
                resolve_stalled_alert_tx(tx, now_ms, chain.decision_chain_id)?;
                "open".to_owned()
            } else {
                chain.state.clone()
            };
            (0_u32, Some(ev_id), rearmed_state)
        } else {
            (
                chain.consecutive_turns.saturating_add(1),
                chain.last_progress_event_id,
                chain.state.clone(),
            )
        };

    let progress_in_events = next_progress_event_id.and_then(|id| {
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE event_id = ?1)",
                [id.to_string()],
                |r| r.get(0),
            )
            .unwrap_or(false);
        exists.then(|| id.to_string())
    });

    let next_rev = chain.revision.next();
    tx.execute(
        "UPDATE decision_chains
            SET consecutive_turns = ?1,
                cumulative_turns = ?2,
                reserved_turns = ?3,
                last_progress_event_id = ?4,
                state = ?5,
                revision = ?6
          WHERE decision_chain_id = ?7",
        params![
            i64::from(next_consecutive),
            i64::from(next_cumulative),
            i64::from(next_reserved),
            progress_in_events,
            next_state,
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            chain.decision_chain_id.to_string(),
        ],
    )?;

    let (_, _) = append_decision_chain_event_tx(
        tx,
        config,
        now_ms,
        chain.decision_chain_id,
        next_rev,
        req.project_id,
        "DecisionChainTurnFinished",
        &json!({
            "decision_chain_id": chain.decision_chain_id,
            "invocation_id": req.invocation_id,
            "consecutive_turns": next_consecutive,
            "cumulative_turns": next_cumulative,
            "reserved_turns": next_reserved,
            "cost_micros": req.cost_micros,
            "cumulative_cost_micros": next_cost,
            "progress_event_id": req.progress_event_id,
            "progressed": admissible_fresh.is_some(),
            "state": next_state,
        }),
    )?;

    let mut updated = read_decision_chain_by_id_conn(tx, chain.decision_chain_id, req.project_id)?
        .unwrap_or(chain);
    updated.cumulative_cost_micros = next_cost;
    Ok(updated)
}

fn finalize_control_invocation_tx(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    invocation_id: InvocationId,
) -> Result<(), StoreError> {
    let inv_str = invocation_id.to_string();
    tx.execute(
        "UPDATE invocation_attempts
            SET state = 'ended',
                ended_at_ms = COALESCE(ended_at_ms, ?1)
          WHERE invocation_id = ?2
            AND state IN ('admitted', 'running', 'checkpointing', 'reconciling')",
        params![now_ms.as_i64(), inv_str],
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
    tx.execute(
        "UPDATE invocations
            SET state = 'completed',
                wait_reason = NULL,
                terminal_at_ms = COALESCE(terminal_at_ms, ?1),
                revision = revision + 1
          WHERE invocation_id = ?2
            AND state NOT IN ('completed', 'failed', 'cancelled')",
        params![now_ms.as_i64(), inv_str],
    )?;
    Ok(())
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
    let event_id = config.id_generator.new_uuid();
    let agg_rev_i64 = i64::try_from(aggregate_revision.as_u64().max(1)).unwrap_or(i64::MAX);
    let ordinal: i64 = tx.query_row(
        "SELECT COALESCE(MAX(event_ordinal) + 1, 0)
           FROM events
          WHERE aggregate_type = 'decision_chain'
            AND aggregate_id = ?1
            AND aggregate_revision = ?2",
        params![chain_id.to_string(), agg_rev_i64],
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
         ) VALUES(?1, ?2, 'decision_chain', ?3, ?4, ?5, ?6, 1, ?7, 'system:harness', 'system:harness', ?8, ?8, ?9, 'full', ?10, 'project', 'event', ?3, ?1)",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            chain_id.to_string(),
            agg_rev_i64,
            ordinal,
            event_type,
            project_id.map(|p| p.to_string()),
            now_ms.as_i64(),
            payload_str,
            payload_hash,
        ],
    )?;
    let seq_raw = tx.last_insert_rowid();
    let seq = Sequence::new(u64::try_from(seq_raw).unwrap_or(0));
    insert_outbox_entries_tx(tx, config, &daemon, now_ms, event_id)?;
    Ok((event_id, EventCursor::new(daemon.stream_id, seq)))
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
    let seq = Sequence::new(u64::try_from(seq_raw).unwrap_or(0));
    insert_outbox_entries_tx(tx, config, daemon, now_ms, event_id)?;
    Ok((event_id, EventCursor::new(daemon.stream_id, seq)))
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

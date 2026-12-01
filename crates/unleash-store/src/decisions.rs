//! Persistance append-only des décisions métier F004/F017 (`domain_decisions`).
//!
//! Couvre les 5 opérations : `RecordGoalDecision`, `RecordMissionDecision`,
//! `RecordDeclassificationDecision`, `GetDecision` et `ListDecisions`.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, GoalId, MissionId, ProjectId, ReceiptId,
    RequestId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{CommandReceipt, ReasonCode, ReceiptState, Sensitivity};
use uuid::Uuid;

use crate::config::{StoreConfig, WriteCriticality};
use crate::conversations::{
    CompletionPolicy, TxCommandMeta, bounded_limit, check_command_replay_tx,
    commit_event_and_receipt_tx, compute_next_offset, compute_request_command_digest,
    parse_prefixed_uuid, parse_uuid, read_goal_conn, read_mission_conn,
    require_active_principal_tx,
};
use crate::{SnapshotProjection, StoreError, UnleashStore};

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

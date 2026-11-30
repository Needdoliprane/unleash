//! Enregistrement durable et séparation stricte entre `claim`, `observation` et `judgment` (`REQ-AGENT-007`).
//!
//! Un `claim` produit par un worker ne vaut jamais preuve d'effet ou d'état ; une
//! `observation` ne peut provenir que d'un producteur `service` ou `system` actif ; un
//! `judgment` de clôture contractuelle exige des observations durables disponibles sur le
//! même snapshot exact, jamais une réécriture du claim ni une fabrication d'observation.

use rusqlite::{OptionalExtension, Transaction, params};
use unleash_domain::{ActionId, RunId, Sha256Digest, TimestampMs};
use unleash_protocol::ReasonCode;
use uuid::Uuid;

use crate::{StoreError, UnleashStore, WriteCriticality};

/// Déclaration (`claim`) émise par un worker ou un producteur applicatif.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerClaimRecord {
    /// Identifiant durable de l'entrée `evidence`.
    pub evidence_id: Uuid,
    /// Run éventuellement rattaché au claim.
    pub run_id: Option<RunId>,
    /// Action éventuellement citée par le claim.
    pub action_id: Option<ActionId>,
    /// Référence exacte du snapshot sur lequel porte le claim.
    pub snapshot_ref: String,
    /// Empreinte SHA-256 de l'objet durable contenant le détail du claim.
    pub object_hash: Sha256Digest,
    /// Principal producteur du claim.
    pub producer_id: String,
    /// Horodatage d'observation/production (ms UTC).
    pub observed_at_ms: TimestampMs,
    /// Version de schéma du document de preuve (`>= 1`).
    pub schema_version: u32,
}

/// Observation durable (`observation`) émise exclusivement par un producteur fiable (`service`/`system`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedObservationRecord {
    /// Identifiant durable de l'entrée `evidence`.
    pub evidence_id: Uuid,
    /// Run éventuellement rattaché à l'observation.
    pub run_id: Option<RunId>,
    /// Action éventuellement observée (reçu durable d'exécution).
    pub action_id: Option<ActionId>,
    /// Référence exacte du snapshot observé.
    pub snapshot_ref: String,
    /// Empreinte SHA-256 de l'objet durable de l'observation.
    pub object_hash: Sha256Digest,
    /// Principal producteur fiable (`principal_kind IN ('service', 'system')`).
    pub producer_id: String,
    /// Horodatage d'observation (ms UTC).
    pub observed_at_ms: TimestampMs,
    /// Version de schéma du document d'observation (`>= 1`).
    pub schema_version: u32,
}

/// Demande de jugement contractuel (`judgment`) évaluant un claim face à des observations durables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractualClosureRequest {
    /// Identifiant durable attribué au jugement.
    pub judgment_evidence_id: Uuid,
    /// Run attendu lorsqu'un contexte de run est requis.
    pub run_id: Option<RunId>,
    /// Référence exacte de snapshot que doivent partager le claim et chaque observation.
    pub expected_snapshot_ref: String,
    /// Identifiant du claim évalué.
    pub claim_id: Uuid,
    /// Reçus d'observation durables fondant le jugement.
    pub observation_ids: Vec<Uuid>,
    /// Vrai lorsque le contrat exige au moins une observation durable.
    pub require_observation: bool,
    /// Empreinte SHA-256 de l'objet durable portant le jugement.
    pub object_hash: Sha256Digest,
    /// Principal actif produisant le jugement.
    pub judge_principal_id: String,
    /// Horodatage du jugement (ms UTC).
    pub judged_at_ms: TimestampMs,
    /// Version de schéma du document de jugement (`>= 1`).
    pub schema_version: u32,
}

/// Résultat durable d'un jugement contractuel accepté.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractualClosureJudgment {
    /// Identifiant durable du jugement enregistré (`kind = 'judgment'`).
    pub judgment_evidence_id: Uuid,
    /// Claim évalué (conservé intact sous `kind = 'claim'`).
    pub claim_id: Uuid,
    /// Observations exactes vérifiées pour fonder le jugement.
    pub observation_ids: Vec<Uuid>,
    /// Snapshot exact vérifié entre claim, observations et jugement.
    pub snapshot_ref: String,
    /// Vrai si le même jugement exact existait déjà (rejeu idempotent).
    pub replayed: bool,
}

struct StoredEvidence {
    kind: String,
    action_id: Option<String>,
    run_id: Option<String>,
    snapshot_ref: Option<String>,
    object_hash: String,
    producer_id: String,
    availability: String,
    object_state: Option<String>,
}

impl UnleashStore {
    /// Enregistre durablement un `claim` distinct de toute observation ou jugement (`REQ-AGENT-007`).
    ///
    /// # Errors
    /// Refuse un argument vide, un producteur inactif, un objet absent ou non `live`, ou un conflit
    /// d'identité sur un `evidence_id` existant.
    pub fn record_worker_claim(&self, claim: WorkerClaimRecord) -> Result<(), StoreError> {
        validate_evidence_fields(
            &claim.snapshot_ref,
            &claim.producer_id,
            claim.schema_version,
        )?;
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            let _ = load_active_principal_kind(tx, &claim.producer_id)?;
            require_live_object(tx, claim.object_hash)?;
            let run_text = claim.run_id.map(|id| id.to_string());
            let action_text = claim.action_id.map(|id| id.to_string());
            let hash_text = claim.object_hash.to_string();
            if let Some(existing) = load_evidence_row(tx, claim.evidence_id)? {
                if existing.kind == "claim"
                    && existing.run_id == run_text
                    && existing.action_id == action_text
                    && existing.snapshot_ref.as_deref() == Some(claim.snapshot_ref.as_str())
                    && existing.object_hash == hash_text
                    && existing.producer_id == claim.producer_id
                    && existing.availability == "available"
                {
                    return Ok(());
                }
                return Err(contract_err(
                    ReasonCode::ContractRejected,
                    "existing evidence_id conflicts with worker claim",
                ));
            }
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'claim', ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 'available')",
                params![
                    claim.evidence_id.to_string(),
                    action_text,
                    run_text,
                    claim.snapshot_ref,
                    hash_text,
                    claim.producer_id,
                    claim.observed_at_ms.as_i64(),
                    i64::from(claim.schema_version),
                ],
            )?;
            Ok(())
        })
    }

    /// Enregistre durablement une `observation` produite par un principal `service` ou `system` (`REQ-AGENT-007`).
    ///
    /// # Errors
    /// Refuse tout producteur `user` ou `agent` (`EvidenceUnavailable`), tout producteur inactif,
    /// tout objet non `live`, ou tout conflit sur un `evidence_id` existant.
    pub fn record_trusted_observation(
        &self,
        observation: TrustedObservationRecord,
    ) -> Result<(), StoreError> {
        validate_evidence_fields(
            &observation.snapshot_ref,
            &observation.producer_id,
            observation.schema_version,
        )?;
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            let producer_kind = load_active_principal_kind(tx, &observation.producer_id)?;
            if !is_trusted_observer_kind(&producer_kind) {
                return Err(contract_err(
                    ReasonCode::EvidenceUnavailable,
                    format!(
                        "principal '{}' ({producer_kind}) cannot emit a trusted observation",
                        observation.producer_id
                    ),
                ));
            }
            require_live_object(tx, observation.object_hash)?;
            let run_text = observation.run_id.map(|id| id.to_string());
            let action_text = observation.action_id.map(|id| id.to_string());
            let hash_text = observation.object_hash.to_string();
            if let Some(existing) = load_evidence_row(tx, observation.evidence_id)? {
                if existing.kind == "observation"
                    && existing.run_id == run_text
                    && existing.action_id == action_text
                    && existing.snapshot_ref.as_deref() == Some(observation.snapshot_ref.as_str())
                    && existing.object_hash == hash_text
                    && existing.producer_id == observation.producer_id
                    && existing.availability == "available"
                {
                    return Ok(());
                }
                return Err(contract_err(
                    ReasonCode::ContractRejected,
                    "existing evidence_id conflicts with trusted observation",
                ));
            }
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'observation', ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 'available')",
                params![
                    observation.evidence_id.to_string(),
                    action_text,
                    run_text,
                    observation.snapshot_ref,
                    hash_text,
                    observation.producer_id,
                    observation.observed_at_ms.as_i64(),
                    i64::from(observation.schema_version),
                ],
            )?;
            Ok(())
        })
    }

    /// Enregistre un `judgment` de clôture contractuelle uniquement si le claim et les observations
    /// durables satisfont le snapshot exact et les règles de provenance (`REQ-AGENT-007`).
    ///
    /// # Errors
    /// Refuse avec [`ReasonCode::EvidenceUnavailable`] un claim sans observation requise, une
    /// référence non-observation ou indisponible, un producteur non fiable ou une action en
    /// `outcome_unknown` ; refuse avec [`ReasonCode::EvidenceSnapshotMismatch`] un reçu d'un autre
    /// snapshot ou run ; refuse avec [`ReasonCode::ClaimContradicted`] une observation dont l'action
    /// a échoué (`observed_failure`/`denied`/`cancelled`).
    pub fn record_contractual_closure_judgment(
        &self,
        request: ContractualClosureRequest,
    ) -> Result<ContractualClosureJudgment, StoreError> {
        validate_evidence_fields(
            &request.expected_snapshot_ref,
            &request.judge_principal_id,
            request.schema_version,
        )?;
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            commit_contractual_closure_tx(tx, request)
        })
    }
}

fn commit_contractual_closure_tx(
    tx: &Transaction<'_>,
    request: ContractualClosureRequest,
) -> Result<ContractualClosureJudgment, StoreError> {
    let _ = load_active_principal_kind(tx, &request.judge_principal_id)?;
    require_live_object(tx, request.object_hash)?;
    let run_text = request.run_id.map(|id| id.to_string());
    let hash_text = request.object_hash.to_string();

    if let Some(existing) = load_evidence_row(tx, request.judgment_evidence_id)? {
        if existing.kind == "judgment"
            && existing.run_id == run_text
            && existing.snapshot_ref.as_deref() == Some(request.expected_snapshot_ref.as_str())
            && existing.object_hash == hash_text
            && existing.producer_id == request.judge_principal_id
            && existing.availability == "available"
        {
            return Ok(ContractualClosureJudgment {
                judgment_evidence_id: request.judgment_evidence_id,
                claim_id: request.claim_id,
                observation_ids: request.observation_ids,
                snapshot_ref: request.expected_snapshot_ref,
                replayed: true,
            });
        }
        return Err(contract_err(
            ReasonCode::ContractRejected,
            "existing evidence_id conflicts with contractual judgment",
        ));
    }

    verify_claim_for_closure(
        tx,
        request.claim_id,
        &request.expected_snapshot_ref,
        run_text.as_deref(),
    )?;

    if request.require_observation && request.observation_ids.is_empty() {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            "contractual closure requires at least one durable observation receipt",
        ));
    }

    for &observation_id in &request.observation_ids {
        verify_observation_for_closure(
            tx,
            observation_id,
            &request.expected_snapshot_ref,
            run_text.as_deref(),
        )?;
    }

    tx.execute(
        "INSERT INTO evidence(
            evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
            producer_id, observed_at_ms, schema_version, supersedes_id, availability
         ) VALUES(?1, 'judgment', NULL, ?2, ?3, ?4, ?5, ?6, ?7, NULL, 'available')",
        params![
            request.judgment_evidence_id.to_string(),
            run_text,
            request.expected_snapshot_ref,
            hash_text,
            request.judge_principal_id,
            request.judged_at_ms.as_i64(),
            i64::from(request.schema_version),
        ],
    )?;

    Ok(ContractualClosureJudgment {
        judgment_evidence_id: request.judgment_evidence_id,
        claim_id: request.claim_id,
        observation_ids: request.observation_ids,
        snapshot_ref: request.expected_snapshot_ref,
        replayed: false,
    })
}

fn verify_claim_for_closure(
    tx: &Transaction<'_>,
    claim_id: Uuid,
    expected_snapshot_ref: &str,
    expected_run: Option<&str>,
) -> Result<(), StoreError> {
    let Some(claim) = load_evidence_row(tx, claim_id)? else {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("worker claim {claim_id} is missing"),
        ));
    };
    if claim.kind != "claim"
        || claim.availability != "available"
        || claim.object_state.as_deref() != Some("live")
    {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("evidence {claim_id} is not an available claim"),
        ));
    }
    if claim.snapshot_ref.as_deref() != Some(expected_snapshot_ref) {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!("claim {claim_id} does not match expected snapshot '{expected_snapshot_ref}'"),
        ));
    }
    if let Some(run_id) = expected_run
        && claim.run_id.as_deref() != Some(run_id)
    {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!("claim {claim_id} belongs to another run"),
        ));
    }
    Ok(())
}

fn verify_observation_for_closure(
    tx: &Transaction<'_>,
    observation_id: Uuid,
    expected_snapshot_ref: &str,
    expected_run: Option<&str>,
) -> Result<(), StoreError> {
    let Some(observation) = load_evidence_row(tx, observation_id)? else {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("observation receipt {observation_id} is missing"),
        ));
    };
    if observation.kind != "observation"
        || observation.availability != "available"
        || observation.object_state.as_deref() != Some("live")
    {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("evidence {observation_id} is not an available durable observation"),
        ));
    }
    let producer_kind = load_active_principal_kind(tx, &observation.producer_id)?;
    if !is_trusted_observer_kind(&producer_kind) {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("observation {observation_id} producer is not a trusted service/system"),
        ));
    }
    if observation.snapshot_ref.as_deref() != Some(expected_snapshot_ref) {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!(
                "observation {observation_id} does not match snapshot '{expected_snapshot_ref}'"
            ),
        ));
    }
    if let Some(run_id) = expected_run
        && observation.run_id.as_deref() != Some(run_id)
    {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!("observation {observation_id} belongs to another run"),
        ));
    }
    if let Some(action_id) = observation.action_id.as_deref() {
        verify_observed_action_state(tx, action_id)?;
    }
    Ok(())
}

fn verify_observed_action_state(tx: &Transaction<'_>, action_id: &str) -> Result<(), StoreError> {
    let state: Option<String> = tx
        .query_row(
            "SELECT state FROM actions WHERE action_id = ?1",
            [action_id],
            |row| row.get(0),
        )
        .optional()?;
    match state.as_deref() {
        Some("observed_success") => Ok(()),
        Some("observed_failure" | "denied" | "cancelled") => Err(contract_err(
            ReasonCode::ClaimContradicted,
            format!("observed action {action_id} did not succeed"),
        )),
        Some("outcome_unknown") => Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("observed action {action_id} has unresolved outcome_unknown state"),
        )),
        Some(other) => Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("observed action {action_id} is not durably finalized (state '{other}')"),
        )),
        None => Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("observed action {action_id} is missing"),
        )),
    }
}

fn load_evidence_row(
    tx: &Transaction<'_>,
    evidence_id: Uuid,
) -> Result<Option<StoredEvidence>, StoreError> {
    tx.query_row(
        "SELECT e.kind, e.action_id, e.run_id, e.snapshot_ref, e.object_hash,
                e.producer_id, e.availability, o.state
           FROM evidence e
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
          WHERE e.evidence_id = ?1",
        [evidence_id.to_string()],
        |row| {
            Ok(StoredEvidence {
                kind: row.get(0)?,
                action_id: row.get(1)?,
                run_id: row.get(2)?,
                snapshot_ref: row.get(3)?,
                object_hash: row.get(4)?,
                producer_id: row.get(5)?,
                availability: row.get(6)?,
                object_state: row.get(7)?,
            })
        },
    )
    .optional()
    .map_err(StoreError::from)
}

fn load_active_principal_kind(
    tx: &Transaction<'_>,
    principal_id: &str,
) -> Result<String, StoreError> {
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT principal_kind, state FROM principals WHERE principal_id = ?1",
            [principal_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match row {
        Some((kind, state)) if state == "active" => Ok(kind),
        _ => Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("principal '{principal_id}' is missing or inactive"),
        )),
    }
}

fn require_live_object(tx: &Transaction<'_>, hash: Sha256Digest) -> Result<(), StoreError> {
    let live: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live')",
        [hash.to_string()],
        |row| row.get(0),
    )?;
    if !live {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("evidence object {hash} is not live"),
        ));
    }
    Ok(())
}

fn validate_evidence_fields(
    snapshot_ref: &str,
    producer_id: &str,
    schema_version: u32,
) -> Result<(), StoreError> {
    if snapshot_ref.trim().is_empty() || producer_id.trim().is_empty() || schema_version == 0 {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message:
                "evidence requires non-empty snapshot_ref, producer_id and schema_version >= 1"
                    .to_owned(),
        });
    }
    Ok(())
}

fn is_trusted_observer_kind(kind: &str) -> bool {
    matches!(kind, "service" | "system")
}

fn contract_err(reason: ReasonCode, message: impl Into<String>) -> StoreError {
    StoreError::ContractViolation {
        reason: Some(reason),
        message: message.into(),
    }
}

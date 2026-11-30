//! Enregistrement durable et séparation stricte entre `claim`, `observation` et `judgment` (`REQ-AGENT-007`).
//!
//! Un `claim` produit par un worker ne vaut jamais preuve d'effet ou d'état ; une
//! `observation` ne peut provenir que d'un producteur `service` ou `system` actif ; un
//! `judgment` de clôture contractuelle ne peut jamais être émis par un `agent` ni par le
//! producteur du claim, et exige des observations durables disponibles sur le même snapshot
//! et la même lignée de run exacts.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{ActionId, RunId, Sha256Digest, TimestampMs};
use unleash_protocol::{ReasonCode, canonical_sha256};
use uuid::Uuid;

use crate::{
    StoreConfig, StoreError, UnleashStore, WriteCriticality, commands::read_daemon_state_tx,
};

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
    /// Principal actif (`user`, `service` ou `system`) produisant le jugement.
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

struct VerifiedClaim {
    run_id: Option<String>,
    action_id: Option<String>,
    producer_id: String,
}

struct VerifiedObservation {
    action_id: Option<String>,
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
                    && existing.object_state.as_deref() == Some("live")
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
                    && existing.object_state.as_deref() == Some("live")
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
    /// durables satisfont le snapshot exact, la cohérence de run et les règles de provenance (`REQ-AGENT-007`).
    ///
    /// # Errors
    /// Refuse un juge `agent` (`EvidenceUnavailable`) ou auto-certifié (`ContractRejected`), un claim
    /// sans observation requise ou sans reçu pour son `action_id` (`EvidenceUnavailable`), une
    /// divergence de snapshot ou de run (`EvidenceSnapshotMismatch`), une action en échec
    /// (`ClaimContradicted`), une observation remplacée (`StaleEvidence`) ou un rejeu divergent
    /// (`ContractRejected`).
    pub fn record_contractual_closure_judgment(
        &self,
        request: ContractualClosureRequest,
    ) -> Result<ContractualClosureJudgment, StoreError> {
        validate_evidence_fields(
            &request.expected_snapshot_ref,
            &request.judge_principal_id,
            request.schema_version,
        )?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            commit_contractual_closure_tx(tx, &config, now, request)
        })
    }
}

fn closure_inputs_payload(request: &ContractualClosureRequest) -> Value {
    json!({
        "judgment_evidence_id": request.judgment_evidence_id,
        "run_id": request.run_id,
        "expected_snapshot_ref": request.expected_snapshot_ref,
        "claim_id": request.claim_id,
        "observation_ids": request.observation_ids,
        "require_observation": request.require_observation,
        "object_hash": request.object_hash,
        "judge_principal_id": request.judge_principal_id,
        "schema_version": request.schema_version,
    })
}

fn check_judgment_replay(
    tx: &Transaction<'_>,
    request: &ContractualClosureRequest,
    run_text: Option<&str>,
    hash_text: &str,
    payload_hash: &str,
) -> Result<Option<ContractualClosureJudgment>, StoreError> {
    let Some(existing) = load_evidence_row(tx, request.judgment_evidence_id)? else {
        return Ok(None);
    };
    let stored_hash: Option<String> = tx
        .query_row(
            "SELECT payload_hash FROM events
              WHERE aggregate_type = 'evidence'
                AND aggregate_id = ?1
                AND aggregate_revision = 1
                AND event_ordinal = 0
                AND event_type = 'ContractualJudgmentRecorded'",
            [request.judgment_evidence_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if existing.kind == "judgment"
        && existing.run_id.as_deref() == run_text
        && existing.snapshot_ref.as_deref() == Some(request.expected_snapshot_ref.as_str())
        && existing.object_hash == hash_text
        && existing.producer_id == request.judge_principal_id
        && existing.availability == "available"
        && existing.object_state.as_deref() == Some("live")
        && stored_hash.as_deref() == Some(payload_hash)
    {
        return Ok(Some(ContractualClosureJudgment {
            judgment_evidence_id: request.judgment_evidence_id,
            claim_id: request.claim_id,
            observation_ids: request.observation_ids.clone(),
            snapshot_ref: request.expected_snapshot_ref.clone(),
            replayed: true,
        }));
    }
    Err(contract_err(
        ReasonCode::ContractRejected,
        "existing judgment_evidence_id conflicts with contractual closure inputs",
    ))
}

fn commit_contractual_closure_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: ContractualClosureRequest,
) -> Result<ContractualClosureJudgment, StoreError> {
    let judge_kind = load_active_principal_kind(tx, &request.judge_principal_id)?;
    if !is_allowed_judge_kind(&judge_kind) {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!(
                "principal '{}' ({judge_kind}) cannot emit a contractual judgment",
                request.judge_principal_id
            ),
        ));
    }
    require_live_object(tx, request.object_hash)?;
    let run_text = request.run_id.map(|id| id.to_string());
    let hash_text = request.object_hash.to_string();
    let payload = closure_inputs_payload(&request);
    let payload_hash = canonical_sha256(&payload)?.to_string();

    if let Some(replayed) = check_judgment_replay(
        tx,
        &request,
        run_text.as_deref(),
        &hash_text,
        &payload_hash,
    )? {
        return Ok(replayed);
    }

    let claim = verify_claim_for_closure(
        tx,
        request.claim_id,
        &request.expected_snapshot_ref,
        run_text.as_deref(),
    )?;
    if request.judge_principal_id == claim.producer_id {
        return Err(contract_err(
            ReasonCode::ContractRejected,
            "claim producer cannot self-certify its own contractual judgment",
        ));
    }
    let expected_run = run_text.as_deref().or(claim.run_id.as_deref());
    verify_closure_observations_tx(tx, &request, &claim, expected_run)?;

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
    append_judgment_event(tx, config, now, &request, &payload, &payload_hash)?;

    Ok(ContractualClosureJudgment {
        judgment_evidence_id: request.judgment_evidence_id,
        claim_id: request.claim_id,
        observation_ids: request.observation_ids,
        snapshot_ref: request.expected_snapshot_ref,
        replayed: false,
    })
}

fn verify_closure_observations_tx(
    tx: &Transaction<'_>,
    request: &ContractualClosureRequest,
    claim: &VerifiedClaim,
    expected_run: Option<&str>,
) -> Result<(), StoreError> {
    if let Some(claim_action_id) = claim.action_id.as_deref() {
        verify_observed_action_state(tx, claim_action_id)?;
        verify_no_contradicting_action_observations(
            tx,
            claim_action_id,
            &request.expected_snapshot_ref,
            expected_run,
        )?;
    }
    if request.require_observation && request.observation_ids.is_empty() {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            "contractual closure requires at least one durable observation receipt",
        ));
    }
    let mut matched_claim_action = false;
    for &observation_id in &request.observation_ids {
        let verified = verify_observation_for_closure(
            tx,
            observation_id,
            &request.expected_snapshot_ref,
            expected_run,
        )?;
        if claim.action_id.is_some() && verified.action_id == claim.action_id {
            matched_claim_action = true;
        }
    }
    if let Some(claim_action_id) = claim.action_id.as_deref()
        && !matched_claim_action
    {
        return Err(contract_err(
            ReasonCode::EvidenceUnavailable,
            format!("claim action {claim_action_id} has no matching durable observation receipt"),
        ));
    }
    Ok(())
}

fn append_judgment_event(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &ContractualClosureRequest,
    payload: &Value,
    payload_hash: &str,
) -> Result<(), StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let event_id = config.id_generator.new_uuid();
    let judgment_id = request.judgment_evidence_id.to_string();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision,
            event_ordinal, event_type, schema_version, project_id, actor_ref, actor_id,
            occurred_at_ms, recorded_at_ms, payload_json, payload_state, payload_hash,
            sensitivity, command_actor_id, command_id, causation_kind, causation_id,
            causation_receipt_id, correlation_id
         ) VALUES(
            ?1, ?2, 'evidence', ?3, 1, 0, 'ContractualJudgmentRecorded', 1, NULL, ?4, ?4,
            ?5, ?6, ?7, 'full', ?8, 'restricted', NULL, NULL, 'external', ?3, NULL, ?9
         )",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            judgment_id,
            request.judge_principal_id,
            request.judged_at_ms.as_i64(),
            now.as_i64(),
            serde_json::to_string(payload)?,
            payload_hash,
            request.claim_id.to_string(),
        ],
    )?;
    Ok(())
}

fn verify_claim_for_closure(
    tx: &Transaction<'_>,
    claim_id: Uuid,
    expected_snapshot_ref: &str,
    expected_run: Option<&str>,
) -> Result<VerifiedClaim, StoreError> {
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
    Ok(VerifiedClaim {
        run_id: claim.run_id,
        action_id: claim.action_id,
        producer_id: claim.producer_id,
    })
}

fn verify_no_contradicting_action_observations(
    tx: &Transaction<'_>,
    action_id: &str,
    expected_snapshot_ref: &str,
    expected_run: Option<&str>,
) -> Result<(), StoreError> {
    let mut stmt = tx.prepare(
        "SELECT e.run_id, e.snapshot_ref
           FROM evidence e
           JOIN principals p ON p.principal_id = e.producer_id
          WHERE e.kind = 'observation'
            AND e.action_id = ?1
            AND e.availability = 'available'
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND p.state = 'active'
            AND p.principal_kind IN ('service', 'system')",
    )?;
    let rows = stmt
        .query_map([action_id], |row| {
            let run: Option<String> = row.get(0)?;
            let snap: Option<String> = row.get(1)?;
            Ok((run, snap))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (run_id, snapshot_ref) in rows {
        if snapshot_ref.as_deref() != Some(expected_snapshot_ref)
            || run_id.as_deref() != expected_run
        {
            return Err(contract_err(
                ReasonCode::EvidenceSnapshotMismatch,
                format!(
                    "durable observation on action {action_id} contradicts expected snapshot/run"
                ),
            ));
        }
    }
    Ok(())
}

fn verify_observation_for_closure(
    tx: &Transaction<'_>,
    observation_id: Uuid,
    expected_snapshot_ref: &str,
    expected_run: Option<&str>,
) -> Result<VerifiedObservation, StoreError> {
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
    let superseded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM evidence WHERE supersedes_id = ?1)",
        [observation_id.to_string()],
        |row| row.get(0),
    )?;
    if superseded {
        return Err(contract_err(
            ReasonCode::StaleEvidence,
            format!("observation {observation_id} has been superseded"),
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
    if observation.run_id.as_deref() != expected_run {
        return Err(contract_err(
            ReasonCode::EvidenceSnapshotMismatch,
            format!("observation {observation_id} belongs to another run"),
        ));
    }
    if let Some(action_id) = observation.action_id.as_deref() {
        verify_observed_action_state(tx, action_id)?;
    }
    Ok(VerifiedObservation {
        action_id: observation.action_id,
    })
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

fn is_allowed_judge_kind(kind: &str) -> bool {
    matches!(kind, "user" | "service" | "system")
}

fn contract_err(reason: ReasonCode, message: impl Into<String>) -> StoreError {
    StoreError::ContractViolation {
        reason: Some(reason),
        message: message.into(),
    }
}

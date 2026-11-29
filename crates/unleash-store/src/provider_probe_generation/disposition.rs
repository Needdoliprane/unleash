//! Commit a definitive local preparation refusal before managed generation dispatch.

use std::sync::{Arc, atomic::Ordering};

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{ActionState, Revision, Sequence, Sha256Digest, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, EventCursor, canonical_sha256,
    provider_probe::{
        OllamaChatPlacement, OllamaChatPreparationRefusal, OllamaChatPreparationRefusalReason,
    },
};

use super::authorizing::{read_bound_record, verify_live_generation};
use super::dispatch::ManagedOllamaTransport;
use super::placement::{
    AdmittedOllamaChatInputs, ManagedGenerationAdmission, admitted_chat_inputs_at_state,
};
use super::unavailable;
use crate::{
    AdmissionCommit, BrokerActionSnapshot, BrokerAuthorizationCause, BrokerAuthorizationDecision,
    BrokerAuthorizationOutcome, BrokerEvaluation, BrokerIntent, BrokerPhase, BrokerPhaseRequest,
    CallerAuthority, DaemonStateRow, ExecutionContinuation, PreparedProviderProbe, StoreConfig,
    StoreCutpoint, StoreError, UnleashStore, WriteCriticality,
};

const EVENT: &str = "ProviderProbeGenerationPreparationRefused";

/// Retained only by the first holder of the exact staged admission.
pub(super) struct OriginalGenerationAdmission {
    command: CommandEnvelope,
    caller: CallerAuthority,
    commit: AdmissionCommit,
    probe: PreparedProviderProbe,
    placement: OllamaChatPlacement,
    transport: ManagedOllamaTransport,
}

impl OriginalGenerationAdmission {
    pub(super) fn new(
        command: &CommandEnvelope,
        caller: &CallerAuthority,
        commit: &AdmissionCommit,
        inputs: &AdmittedOllamaChatInputs,
    ) -> Result<Self, StoreError> {
        Ok(Self {
            command: command.clone(),
            caller: caller.clone(),
            commit: commit.clone(),
            probe: inputs.probe.clone(),
            placement: inputs.transport_placement.clone(),
            transport: inputs
                .managed_transport
                .ok_or_else(|| unavailable("transport refusé sans placement managé"))?,
        })
    }

    fn matches(&self, inputs: &AdmittedOllamaChatInputs) -> bool {
        inputs.probe == self.probe
            && inputs.transport_placement == self.placement
            && inputs.managed_transport == Some(self.transport)
            && Sha256Digest::from_bytes(&inputs.body) == self.probe.payload_digest()
    }

    fn continuation(&self) -> ExecutionContinuation {
        let lease = &self.commit.lease;
        ExecutionContinuation {
            reservation_id: self.commit.reservation_id,
            unit: self.commit.unit,
            unit_revision: self.commit.revision,
            lease_id: lease.lease_id,
            authority_generation: lease.authority_generation,
            daemon_epoch: lease.daemon_epoch,
            fence: lease.fence,
            boot_identity: lease.boot_identity.clone(),
        }
    }
}

/// Binding supplied by the trusted request constructor after a definitive local rejection.
/// It can only refer to the original admission and the exact decision it received.
pub struct ManagedGenerationPreparationRefusal {
    original: Arc<OriginalGenerationAdmission>,
    decision: Arc<BrokerAuthorizationDecision>,
    proof: OllamaChatPreparationRefusal,
}

impl std::fmt::Debug for ManagedGenerationPreparationRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManagedGenerationPreparationRefusal")
            .field("action_id", &self.decision.action_id)
            .field("evaluation_id", &self.decision.evaluation_id)
            .finish_non_exhaustive()
    }
}

impl ManagedGenerationAdmission {
    /// Bind an already attested refusal from the trusted pre-dispatch constructor.
    ///
    /// This internal port belongs to the original admission holder. The constructor must
    /// establish a definitive rejection while it has no transport authority. Reading a
    /// receipt, an admission snapshot or a generic transport error cannot establish it.
    ///
    /// # Errors
    /// Refuses a decision or preparation input that differs from the original admission.
    pub fn bind_definitive_preparation_refusal(
        &self,
        decision: BrokerAuthorizationDecision,
        proof: OllamaChatPreparationRefusal,
    ) -> Result<ManagedGenerationPreparationRefusal, StoreError> {
        let original = &self.original;
        let commit = &original.commit;
        if !original.matches(&self.inputs)
            || self.commit.unit != commit.unit
            || self.commit.revision != commit.revision
            || self.commit.event_cursor != commit.event_cursor
            || self.commit.reservation_id != commit.reservation_id
            || self.commit.attempt_id != commit.attempt_id
            || self.commit.lease != commit.lease
            || decision.action_id != original.probe.context.action_id
            || decision.payload_digest != original.probe.payload_digest()
            || proof.action_id() != decision.action_id
            || proof.evaluation_id() != decision.evaluation_id
            || proof.decision_digest() != canonical_sha256(&decision)?
            || proof.request_digest() != original.transport.request_digest
        {
            return Err(unavailable("refus de préparation divergent de l'admission"));
        }
        Ok(ManagedGenerationPreparationRefusal {
            original: Arc::clone(original),
            decision: Arc::new(decision),
            proof,
        })
    }
}

fn preparation_proof_digest(
    proof: &OllamaChatPreparationRefusal,
) -> Result<Sha256Digest, StoreError> {
    let OllamaChatPreparationRefusalReason::InvalidUserPrompt = proof.reason() else {
        return Err(unavailable("motif de refus de préparation inconnu"));
    };
    Ok(canonical_sha256(&json!({
        "action_id": proof.action_id(),
        "evaluation_id": proof.evaluation_id(),
        "decision_digest": proof.decision_digest(),
        "request_digest": proof.request_digest(),
        "reason": "invalid_user_prompt",
    }))?)
}

fn integer(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| unavailable("entier de disposition hors plage SQLite"))
}

fn read_authorization(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    original: &OriginalGenerationAdmission,
    decision: &BrokerAuthorizationDecision,
) -> Result<(BrokerActionSnapshot, BrokerIntent, Revision), StoreError> {
    let context = &original.probe.context;
    let action_id = context.action_id;
    let lease = &original.commit.lease;
    if context.authority_generation != daemon.authority_generation
        || context.daemon_epoch != daemon.daemon_epoch
        || lease.boot_identity != daemon.boot_identity
        || original.commit.event_cursor.stream_id != daemon.stream_id
    {
        return Err(unavailable(
            "disposition de génération d'une autre incarnation",
        ));
    }
    crate::provider_probe_connect_disposition::no_dispatch(tx, action_id)?;
    let action = crate::broker_writer::inspect_action_conn(tx, action_id)?
        .ok_or_else(|| unavailable("action de disposition de génération absente"))?;
    let intent = crate::broker_writer::read_intent(tx, action_id)?;
    crate::broker_writer::validate_manifest(&intent)?;
    if action.evaluation_id != decision.evaluation_id
        || decision.action_id != action_id
        || action.intent_digest != intent.intent_digest
        || action.fence != intent.lineage_fence
        || intent.principal_id != context.principal_id
        || intent.project_id != context.project_id
        || intent.payload_digest != original.probe.payload_digest()
        || intent.payload_digest != decision.payload_digest
    {
        return Err(unavailable(
            "autorisation de disposition de génération divergente",
        ));
    }
    let request = BrokerPhaseRequest {
        authority_generation: daemon.authority_generation,
        expected_revision: Revision::INITIAL.next(),
        evaluation: BrokerEvaluation {
            evaluation_id: decision.evaluation_id,
            previous_evaluation_id: None,
        },
        phase: BrokerPhase::Authorization {
            action_id,
            intent_digest: intent.intent_digest,
            outcome: BrokerAuthorizationOutcome::Authorized {
                decision: decision.clone(),
            },
            cause: BrokerAuthorizationCause::Evaluation,
        },
    };
    let authorized = crate::broker_writer::lookup_phase_record(tx, daemon, &request)?
        .ok_or_else(|| unavailable("décision Authorized de génération absente"))?;
    if authorized.revision != request.expected_revision.next()
        || authorized.event_cursor != action.last_event_cursor
    {
        return Err(unavailable("révision de décision de génération divergente"));
    }
    Ok((action, intent, authorized.revision))
}

fn payload(
    original: &OriginalGenerationAdmission,
    decision: &BrokerAuthorizationDecision,
    proof_digest: Sha256Digest,
    authorized_revision: Revision,
    intent: &BrokerIntent,
    continuation: &ExecutionContinuation,
) -> Result<Value, StoreError> {
    let digest = canonical_sha256(&json!({
        "schema_version": 1,
        "context_digest": original.probe.context_digest,
        "admission_cursor": original.commit.event_cursor,
        "continuation": continuation,
        "placement_digest": original.placement.evidence_digest,
        "admission_digest": original.placement.admission_digest,
        "request_digest": original.transport.request_digest,
        "intent_digest": intent.intent_digest,
        "authorization_revision": authorized_revision,
        "decision": decision,
        "preparation_proof_digest": proof_digest,
    }))?;
    Ok(json!({
        "schema_version": 1,
        "probe_id": original.probe.context.probe_id,
        "action_id": intent.action_id,
        "evaluation_id": decision.evaluation_id,
        "intent_digest": intent.intent_digest,
        "request_digest": original.transport.request_digest,
        "disposition_digest": digest,
        "reservation_id": continuation.reservation_id,
        "lease_id": continuation.lease_id,
        "fence": continuation.fence,
    }))
}

fn replay(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    action: &BrokerActionSnapshot,
    intent: &BrokerIntent,
    revision: Revision,
    payload: &Value,
) -> Result<Option<EventCursor>, StoreError> {
    let prior: Option<(String, String, i64, i64)> = tx
        .query_row(
            "SELECT payload_hash,stream_id,sequence,aggregate_revision FROM events
             WHERE aggregate_type='action' AND aggregate_id=?1 AND event_type=?2
               AND schema_version=1 AND actor_id=?3 AND project_id IS ?4
               AND causation_kind='action' AND causation_id=?1 AND correlation_id=?1",
            params![
                action.action_id.to_string(),
                EVENT,
                intent.principal_id.as_str(),
                intent.project_id.map(|id| id.to_string()),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    prior
        .map(|(digest, stream, sequence, stored_revision)| {
            if digest != canonical_sha256(payload)?.as_prefixed_str()
                || stream != daemon.stream_id.to_string()
                || stored_revision != integer(revision.as_u64())?
                || action.revision != revision
                || action.state != ActionState::Denied
            {
                return Err(unavailable("rejeu divergent du refus de génération"));
            }
            cursor(daemon, sequence)
        })
        .transpose()
}

fn cursor(daemon: &DaemonStateRow, sequence: i64) -> Result<EventCursor, StoreError> {
    let sequence = u64::try_from(sequence)
        .map_err(|_| unavailable("séquence du refus de préparation corrompue"))?;
    Ok(EventCursor::new(daemon.stream_id, Sequence::new(sequence)))
}

fn verify_live(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    original: &OriginalGenerationAdmission,
    decision: &BrokerAuthorizationDecision,
) -> Result<TimestampMs, StoreError> {
    let record = read_bound_record(tx, daemon, &original.command, &original.caller)?;
    if record != original.probe {
        return Err(unavailable("contexte du refus de préparation divergent"));
    }
    verify_live_generation(
        tx,
        daemon,
        now,
        &original.command,
        &original.caller,
        &record,
    )?;
    let current = admitted_chat_inputs_at_state(
        tx,
        config,
        now,
        &original.commit,
        true,
        ActionState::Authorized,
    )?;
    let checked_at = config.clock.now_ms();
    if !original.matches(&current)
        || config.clock_uncertain.load(Ordering::Acquire)
        || checked_at < now
        || checked_at >= current.transport_placement.valid_until_ms
        || decision.expiry.is_some_and(|expiry| checked_at >= expiry)
    {
        return Err(unavailable("refus de préparation divergent ou expiré"));
    }
    Ok(checked_at)
}

fn dispose(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    original: &OriginalGenerationAdmission,
    decision: &BrokerAuthorizationDecision,
    proof_digest: Sha256Digest,
) -> Result<EventCursor, StoreError> {
    let daemon = crate::commands::read_daemon_state_conn(tx)?;
    let (action, intent, authorized_revision) =
        read_authorization(tx, &daemon, original, decision)?;
    let revision = authorized_revision.next();
    let continuation = original.continuation();
    let payload = payload(
        original,
        decision,
        proof_digest,
        authorized_revision,
        &intent,
        &continuation,
    )?;
    if let Some(prior) = replay(tx, &daemon, &action, &intent, revision, &payload)? {
        return Ok(prior);
    }
    if action.state != ActionState::Authorized || action.revision != authorized_revision {
        return Err(unavailable(
            "action de génération hors disposition préalable",
        ));
    }
    crate::provider_probes::validate_intent(tx, &daemon, &intent)?;
    let checked_at = verify_live(tx, config, &daemon, now, original, decision)?;
    let changed = tx.execute(
        "UPDATE actions SET state='denied',revision=?2
         WHERE action_id=?1 AND revision=?3 AND state='authorized'",
        params![
            intent.action_id.to_string(),
            integer(revision.as_u64())?,
            integer(authorized_revision.as_u64())?,
        ],
    )?;
    if changed != 1 {
        return Err(unavailable("CAS du refus de génération divergent"));
    }
    let (_, sequence) = crate::broker_writer::append_phase_event_tx(
        tx, config, &daemon, checked_at, &intent, revision, EVENT, &payload,
    )?;
    crate::provider_probe_connect_observation::finish_probe_execution(
        tx,
        checked_at,
        original.probe.context.probe_id,
        daemon.authority_generation,
        daemon.daemon_epoch,
        &continuation,
    )?;
    config.cutpoints.hit(StoreCutpoint::C1BeforeCommandCommit)?;
    cursor(&daemon, sequence)
}

impl UnleashStore {
    /// Commit one exact pre-dispatch refusal and release only its original held resources.
    /// An identical retry retrieves the committed cursor, including after payload tombstoning.
    ///
    /// # Errors
    /// Refuses mismatched proof, stale authority, pending approval or any dispatch marker.
    pub fn commit_managed_generation_preparation_refusal(
        &self,
        admission: &ManagedGenerationAdmission,
        decision: &BrokerAuthorizationDecision,
        refusal: &ManagedGenerationPreparationRefusal,
    ) -> Result<EventCursor, StoreError> {
        if !Arc::ptr_eq(&admission.original, &refusal.original)
            || decision != refusal.decision.as_ref()
        {
            return Err(unavailable(
                "preuve de refus d'une autre préparation de génération",
            ));
        }
        let original = Arc::clone(&refusal.original);
        let decision = Arc::clone(&refusal.decision);
        let proof_digest = preparation_proof_digest(&refusal.proof)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            dispose(tx, &config, now, &original, &decision, proof_digest)
        })
    }
}

#[cfg(test)]
mod tests;

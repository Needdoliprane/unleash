// SPDX-License-Identifier: Apache-2.0
//! Commit a definitive pre-dispatch refusal for managed or remote generation probes.

use std::sync::{Arc, atomic::Ordering};

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActionState, ProviderProbeId, Revision, Sequence, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, EventCursor, canonical_sha256,
    provider_probe::{
        OllamaChatPlacement, OllamaChatPreparationRefusal, OllamaChatPreparationRefusalReason,
    },
};

use super::authorizing::{read_bound_record, verify_live_generation};
use super::dispatch::ManagedOllamaTransport;
use super::placement::{
    AdmittedOllamaChatInputs, ManagedGenerationAdmission, RemoteGenerationAdmission,
    admitted_chat_inputs_at_state, refresh_waiting_remote_probes,
};
use super::unavailable;
use crate::{
    AdmissionCommit, AdmissionUnit, BrokerActionSnapshot, BrokerAuthorizationCause,
    BrokerAuthorizationDecision, BrokerAuthorizationOutcome, BrokerEvaluation, BrokerIntent,
    BrokerPhase, BrokerPhaseRequest, CallerAuthority, DaemonStateRow, ExecutionContinuation,
    PreparedProviderProbe, StoreConfig, StoreCutpoint, StoreError, UnleashStore, WriteCriticality,
};

const EVENT: &str = "ProviderProbeGenerationPreparationRefused";
const REMOTE_PRE_DISPATCH_EVENT: &str = "ProviderProbeGenerationPreDispatchRefused";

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

    /// Engage un refus pré-dispatch lié à une admission distante exacte et libère place, bail et
    /// réservation budgétaire dans la même transaction du writer (REQ-MODEL-006, REQ-MODEL-016).
    ///
    /// Un rejeu exact restitue le curseur déjà engagé. Dès qu'un marqueur de dispatch existe, le
    /// writer refuse cette disposition afin de préserver `OutcomeUnknown`.
    ///
    /// # Errors
    /// Refuse une preuve divergente, une autorité périmée, une attente d'approbation ou tout
    /// marqueur de dispatch ou d'observation déjà engagé.
    pub fn commit_remote_generation_pre_dispatch_refusal(
        &self,
        admission: &RemoteGenerationAdmission,
        refusal: &RemoteGenerationPreDispatchRefusal,
    ) -> Result<EventCursor, StoreError> {
        let inputs = &admission.inputs;
        if !admission_commits_match(&admission.commit, &refusal.commit)
            || refusal.probe_id != inputs.probe.context.probe_id
            || refusal.action_id != inputs.probe.context.action_id
            || refusal.context_digest != inputs.probe.context_digest
            || refusal.placement_digest != inputs.transport_placement.evidence_digest
            || refusal.admission_digest != inputs.transport_placement.admission_digest
            || refusal.request_digest != inputs.transport.request_digest
        {
            return Err(unavailable(
                "refus pré-dispatch d'une autre admission distante",
            ));
        }
        let commit = admission.commit.as_ref().clone();
        let refusal = refusal.clone();
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            dispose_remote_pre_dispatch(
                tx,
                &config,
                now,
                &commit,
                refusal.reason,
                Some(&refusal),
                true,
            )
        })
    }

    /// Libère une admission distante déjà engagée avant tout dispatch lorsque la relecture de ses
    /// entrées a échoué (par exemple mandat ou secret révoqué entre admission et autorisation).
    ///
    /// # Errors
    /// Refuse une autorité périmée, une sonde non distante, une attente d'approbation ou tout
    /// marqueur de dispatch ou d'observation déjà engagé.
    pub fn dispose_remote_generation_admission_without_dispatch(
        &self,
        admission: &AdmissionCommit,
        reason: RemoteGenerationPreDispatchRefusalReason,
    ) -> Result<EventCursor, StoreError> {
        let commit = admission.clone();
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            dispose_remote_pre_dispatch(tx, &config, now, &commit, reason, None, true)
        })
    }

    /// Libère une admission locale (`user_managed + local_only`) déjà engagée avant tout dispatch
    /// lorsqu'une relecture ou autorisation échoue avant écriture du marqueur de dispatch.
    ///
    /// # Errors
    /// Refuse une autorité périmée, une attente d'approbation ou tout marqueur déjà engagé.
    pub fn dispose_local_generation_admission_without_dispatch(
        &self,
        admission: &AdmissionCommit,
        reason: RemoteGenerationPreDispatchRefusalReason,
    ) -> Result<EventCursor, StoreError> {
        let commit = admission.clone();
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            dispose_remote_pre_dispatch(tx, &config, now, &commit, reason, None, false)
        })
    }
}

/// Motif fermé d'un refus pré-dispatch d'une sonde de génération distante admise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteGenerationPreDispatchRefusalReason {
    /// Relecture de l'admission ou de l'intention `Authorizing` refusée (mandat ou secret
    /// révoqué, échéance expirée ou divergence de contexte).
    AdmissionInvalidated,
    /// Autorisation du courtier refusée avant tout dispatch.
    AuthorizationRefused,
    /// Requête native ou liaison de transport refusée avant tout marqueur de dispatch.
    PreparationRefused,
    /// Marqueur de dispatch refusé par le writer avant tout échange.
    DispatchRefused,
}

/// Refus pré-dispatch lié à une admission distante exacte, prêt à être engagé par le writer.
#[derive(Clone)]
pub struct RemoteGenerationPreDispatchRefusal {
    commit: Box<AdmissionCommit>,
    probe_id: ProviderProbeId,
    action_id: ActionId,
    context_digest: Sha256Digest,
    placement_digest: Sha256Digest,
    admission_digest: Sha256Digest,
    request_digest: Sha256Digest,
    reason: RemoteGenerationPreDispatchRefusalReason,
}

impl std::fmt::Debug for RemoteGenerationPreDispatchRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteGenerationPreDispatchRefusal")
            .field("probe_id", &self.probe_id)
            .field("action_id", &self.action_id)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl RemoteGenerationPreDispatchRefusal {
    /// Motif fermé de ce refus pré-dispatch.
    #[must_use]
    pub const fn reason(&self) -> RemoteGenerationPreDispatchRefusalReason {
        self.reason
    }
}

fn admission_commits_match(left: &AdmissionCommit, right: &AdmissionCommit) -> bool {
    left.unit == right.unit
        && left.revision == right.revision
        && left.event_cursor == right.event_cursor
        && left.reservation_id == right.reservation_id
        && left.attempt_id == right.attempt_id
        && left.lease == right.lease
}

impl RemoteGenerationAdmission {
    /// Lie un refus pré-dispatch à cette admission distante exacte, sans effet réseau.
    ///
    /// Ce port ne libère rien par lui-même : seul le writer vérifie l'absence totale de
    /// marqueur de dispatch avant de libérer place, bail et réservation budgétaire.
    ///
    /// # Errors
    /// Refuse une admission dont l'unité ou le corps diverge des entrées figées.
    pub fn bind_pre_dispatch_refusal(
        &self,
        reason: RemoteGenerationPreDispatchRefusalReason,
    ) -> Result<RemoteGenerationPreDispatchRefusal, StoreError> {
        let probe_id = self.inputs.probe.context.probe_id;
        if self.commit.unit != AdmissionUnit::Probe(probe_id)
            || Sha256Digest::from_bytes(&self.inputs.body) != self.inputs.probe.payload_digest()
        {
            return Err(unavailable(
                "refus pré-dispatch divergent de l'admission distante",
            ));
        }
        Ok(RemoteGenerationPreDispatchRefusal {
            commit: self.commit.clone(),
            probe_id,
            action_id: self.inputs.probe.context.action_id,
            context_digest: self.inputs.probe.context_digest,
            placement_digest: self.inputs.transport_placement.evidence_digest,
            admission_digest: self.inputs.transport_placement.admission_digest,
            request_digest: self.inputs.transport.request_digest,
            reason,
        })
    }
}

struct RemotePreDispatchContext<'a> {
    record: &'a PreparedProviderProbe,
    action: &'a BrokerActionSnapshot,
    intent: &'a BrokerIntent,
    commit: &'a AdmissionCommit,
    continuation: &'a ExecutionContinuation,
}

fn remote_continuation(commit: &AdmissionCommit) -> ExecutionContinuation {
    let lease = &commit.lease;
    ExecutionContinuation {
        reservation_id: commit.reservation_id,
        unit: commit.unit,
        unit_revision: commit.revision,
        lease_id: lease.lease_id,
        authority_generation: lease.authority_generation,
        daemon_epoch: lease.daemon_epoch,
        fence: lease.fence,
        boot_identity: lease.boot_identity.clone(),
    }
}

fn verify_remote_admitted_event(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    probe_id: ProviderProbeId,
    action_id: ActionId,
    commit: &AdmissionCommit,
    expected_admission_digest: Option<Sha256Digest>,
) -> Result<(), StoreError> {
    let payload_hash: Option<String> = tx
        .query_row(
            "SELECT e.payload_hash FROM events e
             JOIN provider_probe_contexts c ON c.probe_id=e.aggregate_id
             WHERE e.stream_id=?1 AND e.sequence=?2 AND e.aggregate_id=?3
               AND e.aggregate_revision=?4 AND e.aggregate_type='provider_probe'
               AND e.event_type='ProviderProbeAdmitted' AND e.actor_id='system:scheduler'
               AND c.action_id=?5",
            params![
                daemon.stream_id.to_string(),
                integer(commit.event_cursor.sequence.as_u64())?,
                probe_id.to_string(),
                integer(commit.revision.as_u64())?,
                action_id.to_string(),
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload_hash) = payload_hash else {
        return Err(unavailable("admission distante d'origine introuvable"));
    };
    if let Some(expected) = expected_admission_digest
        && payload_hash != expected.to_string()
    {
        return Err(unavailable("empreinte d'admission distante divergente"));
    }
    Ok(())
}

fn remote_pre_dispatch_payload(
    ctx: &RemotePreDispatchContext<'_>,
    reason: RemoteGenerationPreDispatchRefusalReason,
    binding: Option<&RemoteGenerationPreDispatchRefusal>,
) -> Result<Value, StoreError> {
    let digest = canonical_sha256(&json!({
        "schema_version": 1,
        "context_digest": ctx.record.context_digest,
        "admission_cursor": ctx.commit.event_cursor,
        "continuation": ctx.continuation,
        "intent_digest": ctx.intent.intent_digest,
        "evaluation_id": ctx.action.evaluation_id,
        "reason": reason,
        "placement_digest": binding.map(|item| item.placement_digest),
        "admission_digest": binding.map(|item| item.admission_digest),
        "request_digest": binding.map(|item| item.request_digest),
    }))?;
    Ok(json!({
        "schema_version": 1,
        "probe_id": ctx.record.context.probe_id,
        "action_id": ctx.intent.action_id,
        "evaluation_id": ctx.action.evaluation_id,
        "intent_digest": ctx.intent.intent_digest,
        "reason": reason,
        "disposition_digest": digest,
        "reservation_id": ctx.continuation.reservation_id,
        "lease_id": ctx.continuation.lease_id,
        "fence": ctx.continuation.fence,
    }))
}

fn replay_remote_pre_dispatch(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    action: &BrokerActionSnapshot,
    intent: &BrokerIntent,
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
                REMOTE_PRE_DISPATCH_EVENT,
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
                || stored_revision != integer(action.revision.as_u64())?
                || action.state != ActionState::Denied
            {
                return Err(unavailable("rejeu divergent du refus pré-dispatch distant"));
            }
            cursor(daemon, sequence)
        })
        .transpose()
}

struct VerifiedRemotePreDispatch {
    daemon: DaemonStateRow,
    record: PreparedProviderProbe,
    action: BrokerActionSnapshot,
    intent: BrokerIntent,
}

fn validate_remote_pre_dispatch_inputs(
    tx: &Transaction<'_>,
    commit: &AdmissionCommit,
    binding: Option<&RemoteGenerationPreDispatchRefusal>,
    expect_remote: bool,
) -> Result<VerifiedRemotePreDispatch, StoreError> {
    let AdmissionUnit::Probe(probe_id) = commit.unit else {
        return Err(unavailable("disposition pré-dispatch distante hors sonde"));
    };
    let daemon = crate::commands::read_daemon_state_conn(tx)?;
    let record = crate::provider_probes::read_context(tx, probe_id)?
        .ok_or_else(|| unavailable("contexte de sonde distante absent"))?;
    let context = &record.context;
    if expect_remote && context.remote_endpoint.is_none()
        || !expect_remote && context.remote_endpoint.is_some()
    {
        return Err(unavailable("disposition pré-dispatch d'un autre mode"));
    }
    let lease = &commit.lease;
    if context.authority_generation != daemon.authority_generation
        || context.daemon_epoch != daemon.daemon_epoch
        || lease.authority_generation != daemon.authority_generation
        || lease.daemon_epoch != daemon.daemon_epoch
        || lease.boot_identity != daemon.boot_identity
        || commit.event_cursor.stream_id != daemon.stream_id
    {
        return Err(unavailable(
            "disposition pré-dispatch distante d'une autre incarnation",
        ));
    }
    if let Some(bound) = binding
        && (bound.probe_id != probe_id
            || bound.action_id != context.action_id
            || bound.context_digest != record.context_digest)
    {
        return Err(unavailable("lien de refus pré-dispatch distant divergent"));
    }
    verify_remote_admitted_event(
        tx,
        &daemon,
        probe_id,
        context.action_id,
        commit,
        binding.map(|item| item.admission_digest),
    )?;
    // Barrière absolue : dès qu'un marqueur de dispatch existe, OutcomeUnknown prévaut.
    crate::provider_probe_connect_disposition::no_dispatch(tx, context.action_id)?;
    let action = crate::broker_writer::inspect_action_conn(tx, context.action_id)?
        .ok_or_else(|| unavailable("action de disposition distante absente"))?;
    let intent = crate::broker_writer::read_intent(tx, context.action_id)?;
    crate::broker_writer::validate_manifest(&intent)?;
    if action.intent_digest != intent.intent_digest
        || action.fence != intent.lineage_fence
        || intent.principal_id != context.principal_id
        || intent.project_id != context.project_id
        || intent.payload_digest != record.payload_digest()
    {
        return Err(unavailable("intention de disposition distante divergente"));
    }
    Ok(VerifiedRemotePreDispatch {
        daemon,
        record,
        action,
        intent,
    })
}

fn dispose_remote_pre_dispatch(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    commit: &AdmissionCommit,
    reason: RemoteGenerationPreDispatchRefusalReason,
    binding: Option<&RemoteGenerationPreDispatchRefusal>,
    expect_remote: bool,
) -> Result<EventCursor, StoreError> {
    let verified = validate_remote_pre_dispatch_inputs(tx, commit, binding, expect_remote)?;
    let (daemon, record, action, intent) = (
        verified.daemon,
        verified.record,
        verified.action,
        verified.intent,
    );
    let probe_id = record.context.probe_id;
    let continuation = remote_continuation(commit);
    let ctx = RemotePreDispatchContext {
        record: &record,
        action: &action,
        intent: &intent,
        commit,
        continuation: &continuation,
    };
    let payload = remote_pre_dispatch_payload(&ctx, reason, binding)?;
    if let Some(prior) = replay_remote_pre_dispatch(tx, &daemon, &action, &intent, &payload)? {
        return Ok(prior);
    }
    if config.clock_uncertain.load(Ordering::Acquire) {
        return Err(unavailable(
            "horloge incertaine avant disposition pré-dispatch",
        ));
    }
    if !matches!(
        action.state,
        ActionState::Authorizing | ActionState::Authorized | ActionState::Denied
    ) {
        return Err(unavailable(
            "action de génération distante hors disposition pré-dispatch",
        ));
    }
    crate::provider_probe_connect_observation::validate_probe_continuation(
        tx,
        &daemon,
        now,
        probe_id,
        &continuation,
        false,
    )?;
    let next_revision = Revision::new(
        action
            .revision
            .as_u64()
            .checked_add(1)
            .ok_or_else(|| unavailable("révision de disposition distante débordée"))?,
    );
    let changed = tx.execute(
        "UPDATE actions SET state='denied',revision=?2
         WHERE action_id=?1 AND revision=?3 AND state IN ('authorizing','authorized','denied')",
        params![
            intent.action_id.to_string(),
            integer(next_revision.as_u64())?,
            integer(action.revision.as_u64())?,
        ],
    )?;
    if changed != 1 {
        return Err(unavailable("CAS du refus pré-dispatch distant divergent"));
    }
    let (_, sequence) = crate::broker_writer::append_phase_event_tx(
        tx,
        config,
        &daemon,
        now,
        &intent,
        next_revision,
        REMOTE_PRE_DISPATCH_EVENT,
        &payload,
    )?;
    crate::provider_probe_connect_observation::finish_probe_execution(
        tx,
        now,
        probe_id,
        continuation.authority_generation,
        continuation.daemon_epoch,
        &continuation,
    )?;
    let held_budget: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM budget_reservations WHERE action_id=?1 AND state='held')",
        [intent.action_id.to_string()],
        |row| row.get(0),
    )?;
    if held_budget {
        crate::budgets::tx_release_action_budget(tx, intent.action_id)?;
    }
    refresh_waiting_remote_probes(tx, config, now)?;
    config.cutpoints.hit(StoreCutpoint::C1BeforeCommandCommit)?;
    cursor(&daemon, sequence)
}

#[cfg(test)]
mod tests;

//! The original claim gates durable broker phases and the existing V008 scheduler.

use super::owner::{AdoptedFact, TransportOwner};
use crate::broker_activity::BrokerActivityGuard;
use crate::execution_scheduler::{ExecutionSchedulingInputs, schedule_execution};
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use unleash_action_broker::{
    BoxFuture, BrokerJournalEntry, BrokerJournalError, BrokerJournalPort, ObservationCause,
};
use unleash_domain::{ActionState, PoolId, Revision, Sha256Digest};
use unleash_protocol::EventCursor;
use unleash_store::{
    AdmissionOutcome, AdmissionUnit, BrokerPhaseRequest, ExecutionAdmissionSnapshot,
    ExecutionContinuation, StoreError, UnleashStore,
};

pub(super) type FactSlot = Mutex<Option<AdoptedFact>>;

pub(super) struct ConnectJournal {
    runtime: Weak<DaemonRuntimeState>,
    pub(super) claim: Arc<TransportOwner>,
    pub(super) continuation: Arc<Mutex<Option<ExecutionContinuation>>>,
    pub(super) fact: Arc<FactSlot>,
    pub(super) activity: Arc<BrokerActivityGuard>,
}

impl ConnectJournal {
    pub(super) fn new(
        runtime: &Arc<DaemonRuntimeState>,
        claim: Arc<TransportOwner>,
        activity: Arc<BrokerActivityGuard>,
    ) -> Self {
        Self {
            runtime: Arc::downgrade(runtime),
            claim,
            continuation: Arc::new(Mutex::new(None)),
            fact: Arc::new(Mutex::new(None)),
            activity,
        }
    }

    pub(super) async fn dispose_known_refusal(&self, state: &Arc<DaemonRuntimeState>) {
        let Ok(slot) = self.continuation.lock().map(|slot| slot.clone()) else {
            return;
        };
        let Some(continuation) = slot else {
            return;
        };
        let store = Arc::clone(&state.store);
        let claim = Arc::clone(&self.claim);
        let activity = Arc::clone(&self.activity);
        let result = tokio::task::spawn_blocking(move || {
            let _activity = activity;
            claim.dispose_without_dispatch(&store, &continuation)
        })
        .await;
        match result {
            Ok(Ok(committed)) => {
                publish_committed_events_ordered(
                    state,
                    committed.event_cursor.stream_id,
                    committed.event_cursor.sequence.as_u64(),
                    1,
                    &[],
                )
                .await;
            }
            Ok(Err(error)) => tracing::debug!(
                stage="pre_dispatch_disposition",code=%error.error_code(),
                reason=?error.reason_code(),refusal=closed_disposition_refusal(&error),
                "Connect disposition not committed"
            ),
            Err(_) => tracing::warn!(
                stage = "pre_dispatch_disposition_task",
                "Connect disposition not acknowledged"
            ),
        }
        // Any unproven condition, task error or marker keeps the durable slot.
    }

    async fn await_admission(
        &self,
        state: &Arc<DaemonRuntimeState>,
    ) -> Result<(), BrokerJournalError> {
        let remaining = self
            .claim
            .context()
            .deadline
            .as_i64()
            .checked_sub(state.store.config().clock.now_ms().as_i64())
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or(BrokerJournalError)?;
        // Subscribe before reading durable inputs; a wakeup is never permission.
        let mut changes = state.subscriptions.observe_internal();
        let mut draining = state.drain_started_tx.subscribe();
        let eligibility_doc = Arc::new(Mutex::new(None));
        let mut consecutive_conflicts = 0_u8;
        tokio::time::timeout(Duration::from_millis(remaining), async {
            loop {
                if *state.drain_started_tx.borrow() {
                    return Err(BrokerJournalError);
                }
                let store = Arc::clone(&state.store);
                let claim = Arc::clone(&self.claim);
                let slot = Arc::clone(&self.continuation);
                let activity = Arc::clone(&self.activity);
                let doc = Arc::clone(&eligibility_doc);
                let step = tokio::task::spawn_blocking(move || {
                    let _activity = activity;
                    attempt_admission(&store, &claim, &slot, &doc)
                })
                .await
                .map_err(|_| BrokerJournalError)?
                .map_err(|_| BrokerJournalError)?;
                match step {
                    AdmissionStep::AlreadyAdmitted => return Ok(()),
                    AdmissionStep::Admitted(cursor) => {
                        publish_committed_events_ordered(
                            state,
                            cursor.stream_id,
                            cursor.sequence.as_u64(),
                            1,
                            &[],
                        )
                        .await;
                        return Ok(());
                    }
                    AdmissionStep::Continue(cursor) => {
                        consecutive_conflicts = 0;
                        if let Some(cursor) = cursor {
                            publish_committed_events_ordered(
                                state,
                                cursor.stream_id,
                                cursor.sequence.as_u64(),
                                1,
                                &[],
                            )
                            .await;
                        }
                    }
                    AdmissionStep::RetryImmediately => {
                        // A concurrent admission-clock advance (e.g. a sibling connect
                        // probe releasing capacity) may produce no further wakeup if
                        // its event already committed; re-observe immediately (REQ-MODEL-013).
                        consecutive_conflicts = consecutive_conflicts.saturating_add(1);
                        if consecutive_conflicts <= 4 {
                            tokio::task::yield_now().await;
                        } else if wait_for_retry_or_drain(&mut draining, Duration::from_millis(5))
                            .await
                        {
                            return Err(BrokerJournalError);
                        }
                    }
                    AdmissionStep::RetryAfterBackoff => {
                        consecutive_conflicts = 0;
                        if wait_for_retry_or_drain(&mut draining, Duration::from_millis(5)).await {
                            return Err(BrokerJournalError);
                        }
                    }
                    AdmissionStep::WaitForChange => {
                        consecutive_conflicts = 0;
                        // The stop coordinator first waits for broker activity and only
                        // then publishes stop events. An outbox-only wait would keep
                        // this original owner alive until its deadline, blocking drain.
                        tokio::select! {
                            biased;
                            _ = draining.changed() => return Err(BrokerJournalError),
                            notification = changes.changed() => {
                                if notification.is_err() {
                                    if *state.drain_started_tx.borrow() {
                                        return Err(BrokerJournalError);
                                    }
                                    changes = state.subscriptions.observe_internal();
                                }
                            }
                        }
                    }
                }
            }
        })
        .await
        .map_err(|_| BrokerJournalError)?
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AdmissionStep {
    AlreadyAdmitted,
    Admitted(EventCursor),
    Continue(Option<EventCursor>),
    WaitForChange,
    RetryImmediately,
    RetryAfterBackoff,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SnapshotStage {
    BeforeEligibilityRecord,
    BeforeScheduleExecution,
}

const fn is_transient_conflict(error: &StoreError) -> bool {
    matches!(error, StoreError::RevisionConflict { .. })
}

const fn is_transient_busy(error: &StoreError) -> bool {
    matches!(
        error,
        StoreError::StorageBusy(_)
            | StoreError::Backpressure { .. }
            | StoreError::ReadTimeout { .. }
    )
}

async fn wait_for_retry_or_drain(
    draining: &mut tokio::sync::watch::Receiver<bool>,
    delay: Duration,
) -> bool {
    if *draining.borrow() {
        return true;
    }
    tokio::select! {
        biased;
        _ = draining.changed() => true,
        () = tokio::time::sleep(delay) => *draining.borrow(),
    }
}

fn attempt_admission(
    store: &UnleashStore,
    claim: &TransportOwner,
    slot: &Mutex<Option<ExecutionContinuation>>,
    eligibility_doc: &Mutex<Option<Sha256Digest>>,
) -> Result<AdmissionStep, StoreError> {
    attempt_admission_inner(store, claim, slot, eligibility_doc, |_, _| Ok(()))
}

fn attempt_admission_inner(
    store: &UnleashStore,
    claim: &TransportOwner,
    slot: &Mutex<Option<ExecutionContinuation>>,
    eligibility_doc: &Mutex<Option<Sha256Digest>>,
    mut on_snapshot: impl FnMut(&UnleashStore, SnapshotStage) -> Result<(), StoreError>,
) -> Result<AdmissionStep, StoreError> {
    if let Some(current) = slot.lock().map_err(|_| unavailable())?.clone() {
        claim.validate_continuation(store, current)?;
        return Ok(AdmissionStep::AlreadyAdmitted);
    }
    let pool = store.global_execution_pool_id()?;
    let mut snapshot = store.execution_admission_snapshot(pool)?;
    let probe_id = claim.context().probe_id;
    let candidate = snapshot
        .queued
        .iter()
        .find(|row| row.unit == AdmissionUnit::Probe(probe_id))
        .ok_or_else(unavailable)?;
    if candidate.eligibility_evidence.is_none()
        && let Some(step) = record_probe_eligibility(
            store,
            claim,
            pool,
            &mut snapshot,
            eligibility_doc,
            &mut on_snapshot,
        )?
    {
        return Ok(step);
    }
    let mut inputs = ExecutionSchedulingInputs::default();
    // Connect reserves no monetary amount or model call. Other producers must
    // supply their own plans; they stay ineligible here unless their plan is
    // known, rather than fabricated.
    inputs
        .budgets
        .insert(AdmissionUnit::Probe(probe_id), vec![]);
    on_snapshot(store, SnapshotStage::BeforeScheduleExecution)?;
    let outcome = match schedule_execution(store, pool, snapshot.token, inputs) {
        Ok((outcome, _)) => outcome,
        // The unresolved-server bound is inside the same V008 transaction. Wait
        // for a durable change, never dispatch or synthesize another reservation.
        Err(StoreError::CapacityBlocked(_)) => {
            tracing::debug!(
                stage = "v008_capacity_blocked",
                probe_id = %probe_id,
                "Connect awaits existing capacity"
            );
            return Ok(AdmissionStep::WaitForChange);
        }
        Err(error) if is_transient_conflict(&error) => {
            tracing::debug!(
                stage = "v008_admission_revision_conflict",
                probe_id = %probe_id,
                "Connect retries admission after concurrent state change"
            );
            return Ok(AdmissionStep::RetryImmediately);
        }
        Err(error) if is_transient_busy(&error) => return Ok(AdmissionStep::RetryAfterBackoff),
        Err(error) => return Err(error),
    };
    match outcome {
        AdmissionOutcome::Admitted(commit) if commit.unit == AdmissionUnit::Probe(probe_id) => {
            let continuation = ExecutionContinuation {
                reservation_id: commit.reservation_id,
                unit: commit.unit,
                unit_revision: commit.revision,
                lease_id: commit.lease.lease_id,
                authority_generation: commit.lease.authority_generation,
                daemon_epoch: commit.lease.daemon_epoch,
                fence: commit.lease.fence,
                boot_identity: commit.lease.boot_identity.clone(),
            };
            claim.validate_continuation(store, continuation.clone())?;
            *slot.lock().map_err(|_| unavailable())? = Some(continuation);
            Ok(AdmissionStep::Admitted(commit.event_cursor))
        }
        AdmissionOutcome::Admitted(commit) => {
            Ok(AdmissionStep::Continue(Some(commit.event_cursor)))
        }
        AdmissionOutcome::Unchanged => Ok(AdmissionStep::WaitForChange),
    }
}

fn record_probe_eligibility(
    store: &UnleashStore,
    claim: &TransportOwner,
    pool: PoolId,
    snapshot: &mut ExecutionAdmissionSnapshot,
    eligibility_doc: &Mutex<Option<Sha256Digest>>,
    on_snapshot: &mut impl FnMut(&UnleashStore, SnapshotStage) -> Result<(), StoreError>,
) -> Result<Option<AdmissionStep>, StoreError> {
    let probe_id = claim.context().probe_id;
    let doc_existed = eligibility_doc.lock().map_err(|_| unavailable())?.is_some();
    let hash = ensure_eligibility_document(store, claim, eligibility_doc)?;
    if !doc_existed {
        // Publishing a brand-new eligibility object can advance `admission_source_clock`.
        *snapshot = store.execution_admission_snapshot(pool)?;
    }
    let candidate = snapshot
        .queued
        .iter()
        .find(|row| row.unit == AdmissionUnit::Probe(probe_id))
        .ok_or_else(unavailable)?;
    if candidate.eligibility_evidence.is_some() {
        return Ok(None);
    }
    on_snapshot(store, SnapshotStage::BeforeEligibilityRecord)?;
    match store.record_admission_eligibility(unleash_store::AdmissionEligibilityObservation {
        evidence_id: store.config().id_generator.new_uuid(),
        observer_principal_id: observer_principal(claim).into(),
        object_hash: hash,
        unit: candidate.unit,
        unit_revision: candidate.revision,
        source_revision: snapshot.source_revision,
        authority_generation: snapshot.authority_generation,
        daemon_epoch: snapshot.daemon_epoch,
        valid_until: claim.context().deadline,
        urgency: unleash_store::AdmissionUrgency::Ordinary,
    }) {
        Ok(()) => {
            *snapshot = store.execution_admission_snapshot(pool)?;
            Ok(None)
        }
        Err(error) if is_transient_conflict(&error) => Ok(Some(AdmissionStep::RetryImmediately)),
        Err(error) if is_transient_busy(&error) => Ok(Some(AdmissionStep::RetryAfterBackoff)),
        Err(error) => Err(error),
    }
}

fn closed_disposition_refusal(error: &StoreError) -> &'static str {
    match error {
        StoreError::EvidenceUnavailable(message) => match message.as_str() {
            "disposition interdite après marqueur ou observation" => "marker_or_observation",
            "réservation ou bail natif non exact" => "continuation",
            "autorisation de disposition incohérente" => "authorization_binding",
            "action de disposition d'un autre faisceau" => "action_binding",
            "rejeu divergent de disposition sans dispatch" => "replay_binding",
            "action encore autorisable, réessayable, ambiguë ou en attente" => {
                "no_definitive_refusal"
            }
            _ => "unqualified_fact",
        },
        StoreError::Json(_) => "phase_codec",
        StoreError::InvariantViolation(_) => "storage_constraint",
        _ => "typed_writer_error",
    }
}

fn unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("orchestrateur connect indisponible".into())
}

const fn observer_principal(claim: &TransportOwner) -> &'static str {
    eligibility_metadata(claim).3
}

const fn eligibility_metadata(
    claim: &TransportOwner,
) -> (&'static str, &'static str, &'static str, &'static str) {
    match claim {
        TransportOwner::Connect(_) => (
            "daemon_provider_connect_preflight",
            "provider_probe_connect_eligibility",
            "loopback_only_tcp_tls_no_http_no_secret_no_model",
            unleash_store::CONNECT_OBSERVER_PRINCIPAL,
        ),
        TransportOwner::Inventory(_) => (
            "daemon_provider_inventory_preflight",
            "provider_probe_inventory_eligibility",
            "loopback_only_ollama_tags_no_secret_no_model",
            unleash_store::INVENTORY_OBSERVER_PRINCIPAL,
        ),
    }
}

fn ensure_eligibility_document(
    store: &UnleashStore,
    claim: &TransportOwner,
    eligibility_doc: &Mutex<Option<Sha256Digest>>,
) -> Result<Sha256Digest, StoreError> {
    if let Some(hash) = *eligibility_doc.lock().map_err(|_| unavailable())? {
        return Ok(hash);
    }
    let c = claim.context();
    let bytes = store.read_verified_object_bytes(c.configuration_digest)?;
    if Sha256Digest::from_bytes(&bytes) != c.configuration_digest {
        return Err(unavailable());
    }
    let (producer, kind, transport, _) = eligibility_metadata(claim);
    let value = serde_json::json!({
        "schema_version": 1,
        "producer": producer,
        "probe_id": c.probe_id,
        "receipt_id": c.receipt_id,
        "action_id": c.action_id,
        "claim_id": claim.claim_id(),
        "context_digest": claim.context_digest(),
        "configuration_digest": c.configuration_digest,
        "mandate_digest": c.mandate_digest,
        "policy_digest": c.policy_digest,
        "transport": transport,
        "authority_generation": c.authority_generation,
        "daemon_epoch": c.daemon_epoch,
    });
    let hash = super::observation::publish_document(store, &value, kind, "eligibility")?;
    *eligibility_doc.lock().map_err(|_| unavailable())? = Some(hash);
    Ok(hash)
}

fn project(
    entry: &BrokerJournalEntry,
    verb: &str,
) -> Result<
    (
        unleash_store::BrokerEvaluation,
        unleash_store::BrokerIntent,
        unleash_store::BrokerPhase,
    ),
    BrokerJournalError,
> {
    if let BrokerJournalEntry::Observation {
        intent,
        receipt,
        cause: ObservationCause::Execution,
        ..
    } = entry
        && intent.verb == verb
        && receipt.state == ActionState::OutcomeUnknown
        && receipt.output_digest.is_none()
        && receipt.remote_audit_ref.is_none()
    {
        let mut safe = entry.clone();
        if let BrokerJournalEntry::Observation { reason, .. } = &mut safe {
            *reason = None;
        }
        return crate::broker_journal::project(&safe);
    }
    crate::broker_journal::project(entry)
}

impl BrokerJournalPort for ConnectJournal {
    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            let state = self.runtime.upgrade().ok_or(BrokerJournalError)?;
            let (evaluation, intent, phase) =
                project(entry, self.claim.verb()).inspect_err(|_| {
                    tracing::warn!(stage = "broker_projection", "Connect journal refused");
                })?;
            let phase_name = match &phase {
                unleash_store::BrokerPhase::Authorizing { .. } => "authorizing",
                unleash_store::BrokerPhase::Authorization { .. } => "authorization",
                unleash_store::BrokerPhase::Dispatch { .. } => "dispatch",
                unleash_store::BrokerPhase::Observation { .. } => "observation",
            };
            if intent.action_id != self.claim.context().action_id
                || intent
                    .manifest
                    .get("verb")
                    .and_then(serde_json::Value::as_str)
                    != Some(self.claim.verb())
            {
                return Err(BrokerJournalError);
            }
            let authorizing = matches!(&phase, unleash_store::BrokerPhase::Authorizing { .. });
            let store = Arc::clone(&state.store);
            let claim = Arc::clone(&self.claim);
            let continuation = Arc::clone(&self.continuation);
            let fact = Arc::clone(&self.fact);
            let activity = Arc::clone(&self.activity);
            let action = intent.action_id;
            let result = tokio::task::spawn_blocking(move || {
                let _activity = activity;
                let expected_revision = store
                    .inspect_broker_action(action)?
                    .map_or(Revision::INITIAL, |s| s.revision);
                let observation = matches!(&phase, unleash_store::BrokerPhase::Observation { .. });
                let request = BrokerPhaseRequest {
                    authority_generation: intent.lineage_fence.authority_generation,
                    expected_revision,
                    evaluation,
                    phase,
                };
                if observation {
                    let continuation = continuation
                        .lock()
                        .map_err(|_| unavailable())?
                        .clone()
                        .ok_or_else(unavailable)?;
                    let fact = fact.lock().map_err(|_| unavailable())?.clone();
                    claim.commit_observation(&store, request, continuation, fact)
                } else {
                    claim.commit_phase(&store, request)
                }
            })
            .await;
            let cursor = if let Ok(Ok(commit)) = &result {
                Some(commit.event_cursor)
            } else {
                let store = Arc::clone(&state.store);
                tokio::task::spawn_blocking(move || store.inspect_broker_action(action))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
                    .map(|s| s.last_event_cursor)
            };
            if let Some(cursor) = cursor
                && cursor.stream_id == state.stream_id
            {
                publish_committed_events_ordered(
                    &state,
                    cursor.stream_id,
                    cursor.sequence.as_u64(),
                    1,
                    &[],
                )
                .await;
            }
            result
                .map_err(|_| {tracing::warn!(phase=phase_name,stage="phase_writer_task","Connect journal refused");BrokerJournalError})?
                .map_err(|error| {tracing::warn!(phase=phase_name,stage="phase_writer",probe_id=%self.claim.context().probe_id,code=%error.error_code(),reason=?error.reason_code(),refusal=closed_refusal(&error),"Connect journal refused");BrokerJournalError})?;
            if authorizing {
                self.await_admission(&state).await.inspect_err(|_| {
                    tracing::warn!(stage = "v008_gate", "Connect journal refused");
                })?;
            }
            Ok(())
        })
    }
}

// Diagnostic classification only. Never emit a raw writer/provider error message
// or use this label to make an authority/transition decision.
fn closed_refusal(error: &StoreError) -> &'static str {
    let StoreError::InvalidArgument { message, .. } = error else {
        return "typed_writer_error";
    };
    match message.as_str() {
        "manifeste broker ou digest invalide" => "manifest_shape_or_digest",
        "autorité broker divergente du manifeste" => "manifest_authority",
        "principal broker divergent" => "manifest_principal",
        "cause durable broker absente ou non attribuée" => "receipt_cause",
        "intention connect divergente du contexte authentique" => "connect_intent_binding",
        "préparation connect périmée ou divergente" => "connect_preparation_binding",
        "révision du scope broker périmée" => "scope_revision",
        "identité connect incohérente" => "connect_identity",
        _ => "unclassified_invalid_argument",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, Ordering};
    use unleash_action_broker::AuthorizationEvaluation;
    use unleash_domain::{
        ActorId, AuthorityGeneration, AuthorizationEvaluationId, CommandId, DataLocality, Fence,
        LineageFence, MicrosAmount, ProviderProbeId, ReceiptId, RequestId, TimestampMs,
    };
    use unleash_protocol::{
        CommandEnvelope, ProtocolVersion, ProviderTestLimits, ProviderTestPhase, ReceiptState,
        canonicalize_to_vec,
    };
    use unleash_store::{
        AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
        ExecutionPoolParams, PolicyIsolationMode, PolicyScopeKind, PrepareObjectRequest,
        ProviderProbeMandateChange, ProviderProbeMandateIssue, ProviderProfileConfiguration,
        ProviderProfilePreparation, PublishObjectReferenceRequest, StoreConfig,
    };
    use unleash_testkit::local_test_dir;
    use uuid::Uuid;

    struct ClaimedConnectFixture {
        _dir: tempfile::TempDir,
        store: UnleashStore,
        claim: TransportOwner,
        pool: PoolId,
    }

    fn test_envelope(
        actor: &ActorId,
        authority: AuthorityGeneration,
        id: u128,
        aggregate: Uuid,
        kind: &str,
        value: &Value,
    ) -> CommandEnvelope {
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(id),
            command_id: CommandId::from_u128(id),
            authority_generation: authority,
            actor_ref: Some(actor.to_string()),
            project_id: None,
            aggregate_id: aggregate,
            expected_revision: Revision::INITIAL,
            command_type: kind.to_owned(),
            payload: value.as_object().unwrap().clone(),
        }
    }

    fn test_commit_request(
        actor: &ActorId,
        envelope: CommandEnvelope,
        target_aggregate: AggregateKind,
        mutation: CommandMutation,
    ) -> CommitCommandRequest {
        CommitCommandRequest {
            actor_id: actor.clone(),
            envelope,
            target_aggregate,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation,
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        }
    }

    fn commit_test_profile(
        store: &UnleashStore,
        actor: &ActorId,
        caller: &CallerAuthority,
        authority: AuthorityGeneration,
        profile_id: Uuid,
    ) {
        let configuration = ProviderProfileConfiguration {
            schema_version: 1,
            profile_id,
            profile_version: 1,
            project_id: None,
            payload: serde_json::from_value(json!({
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:18080/v1",
                "model": "synthetic-connect-unit",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": {
                    "max_inflight": 1,
                    "connect_timeout_ms": 20_000,
                    "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180_000,
                    "first_token_timeout_ms": 60_000,
                    "generation_timeout_ms": 60_000
                },
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"}
            }))
            .unwrap(),
            secret_binding: None,
            catalog_binding: None,
        };
        let bytes = canonicalize_to_vec(&configuration).unwrap();
        let config_hash = Sha256Digest::from_bytes(&bytes);
        let prepared = store
            .prepare_object(PrepareObjectRequest {
                object_hash: config_hash,
                byte_length: u64::try_from(bytes.len()).unwrap(),
                media_type: "application/json".into(),
                owner_kind: "connect_admission_unit".into(),
                owner_id: profile_id.to_string(),
            })
            .unwrap();
        store
            .write_prepared_object_bytes(&prepared, &bytes)
            .unwrap();
        store
            .publish_owned_object_reference(PublishObjectReferenceRequest {
                pin_id: prepared.pin_id,
                object_hash: config_hash,
                object_generation: prepared.object_generation,
                owner_kind: "connect_admission_unit".into(),
                owner_id: profile_id.to_string(),
                source_field: "configuration".into(),
            })
            .unwrap();
        let wire = test_envelope(
            actor,
            authority,
            1,
            profile_id,
            "SetProviderProfile",
            &serde_json::to_value(&configuration.payload).unwrap(),
        );
        store
            .commit_command(test_commit_request(
                actor,
                wire,
                AggregateKind::ProviderProfile,
                CommandMutation::SetProviderProfile {
                    caller: caller.clone(),
                    preparation: Box::new(ProviderProfilePreparation {
                        configuration,
                        content_object_hash: config_hash,
                    }),
                },
            ))
            .unwrap();
    }

    fn commit_test_mandate(
        store: &UnleashStore,
        actor: &ActorId,
        caller: &CallerAuthority,
        authority: AuthorityGeneration,
        profile_id: Uuid,
    ) -> ReceiptId {
        let mandate = ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
            principal_id: actor.clone(),
            profile_id,
            profile_version: 1,
            phase: ProviderTestPhase::Connect,
            locality: DataLocality::LocalOnly,
            capability_set: vec![],
            limits: ProviderTestLimits::new(10_000, 0, 0, MicrosAmount::ZERO),
            expires_at_ms: TimestampMs::new(store.config().clock.now_ms().as_i64() + 60_000),
        });
        let wire = test_envelope(
            actor,
            authority,
            2,
            authority.as_uuid(),
            "SetPolicy",
            &json!({
                "scope_kind": "global",
                "scope_id": "global",
                "isolation_mode": "standard",
                "policy_version": "connect-unit-v1",
                "reason": "connect admission race unit test",
                "provider_probe_mandate": mandate
            }),
        );
        store
            .commit_command(test_commit_request(
                actor,
                wire,
                AggregateKind::SecurityPolicy,
                CommandMutation::SetPolicyWithProviderProbeMandate {
                    scope_kind: PolicyScopeKind::Global,
                    scope_id: "global".into(),
                    isolation_mode: PolicyIsolationMode::Standard,
                    policy_version: "connect-unit-v1".into(),
                    reason: "connect admission race unit test".into(),
                    caller: caller.clone(),
                    mandate,
                },
            ))
            .unwrap()
            .receipt()
            .receipt_id
    }

    fn setup_claimed_connect_probe(tag: &str) -> ClaimedConnectFixture {
        let dir = local_test_dir(tag).unwrap();
        let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        store.initialize_daemon_principals().unwrap();
        let pool = store
            .configure_execution_pool(ExecutionPoolParams::default())
            .unwrap()
            .pool_id;
        let actor = ActorId::new("user:connect-admission-unit").unwrap();
        store
            .register_principal(actor.as_str(), "user", actor.as_str())
            .unwrap();
        let caller = CallerAuthority {
            actor_id: actor.clone(),
            role: CallerRole::HumanOperator,
        };
        let authority = store.active_authority_generation().unwrap();
        let profile_id = Uuid::from_u128(0xf012_aa01);
        commit_test_profile(&store, &actor, &caller, authority, profile_id);
        let mandate_receipt = commit_test_mandate(&store, &actor, &caller, authority, profile_id);
        let probe_wire = test_envelope(
            &actor,
            authority,
            3,
            Uuid::from_u128(0xf012_bb01),
            "TestProviderProfile",
            &json!({
                "profile_id": profile_id,
                "profile_version": 1,
                "phase": "connect",
                "capability_set": [],
                "limits": {
                    "timeout_ms": 10_000,
                    "max_calls": 0,
                    "max_output_tokens": 0,
                    "max_cost_usd_micros": 0
                },
                "locality": "local_only",
                "mandate_ref": mandate_receipt
            }),
        );
        let prep = store
            .prepare_provider_probe_connect(&probe_wire, &caller)
            .unwrap();
        let mut req = test_commit_request(
            &actor,
            probe_wire.clone(),
            AggregateKind::ProviderProbe,
            CommandMutation::PrepareProviderProbeConnect {
                caller: caller.clone(),
                preparation: Box::new(prep),
            },
        );
        req.result_ref = Some(format!("provider-probe:{}", probe_wire.aggregate_id));
        let probe_receipt = store.commit_command(req).unwrap().receipt().receipt_id;
        let claim = TransportOwner::claim(&store, probe_wire, caller, probe_receipt)
            .unwrap()
            .unwrap();
        let context = claim.context();
        let control_fence = LineageFence::new(
            context.authority_generation,
            context.daemon_epoch,
            Fence::ZERO,
        );
        let auth = super::super::runtime::claim_authority(&claim);
        let intent = super::super::runtime::claim_intent(&claim, &auth, control_fence).unwrap();
        let entry = BrokerJournalEntry::Authorizing {
            evaluation: AuthorizationEvaluation {
                evaluation_id: AuthorizationEvaluationId::from_uuid(
                    store.config().id_generator.new_uuid(),
                ),
                previous_evaluation_id: None,
            },
            intent,
        };
        let (evaluation, _, phase) = project(&entry, claim.verb()).unwrap();
        claim
            .commit_phase(
                &store,
                BrokerPhaseRequest {
                    authority_generation: context.authority_generation,
                    expected_revision: Revision::INITIAL,
                    evaluation,
                    phase,
                },
            )
            .unwrap();
        ClaimedConnectFixture {
            _dir: dir,
            store,
            claim,
            pool,
        }
    }

    #[test]
    fn record_eligibility_returns_revision_conflict_on_stale_source_revision() {
        let fixture = setup_claimed_connect_probe("connect-stale-elig");
        let slot = Mutex::new(None);
        let doc = Mutex::new(None);
        let hash = ensure_eligibility_document(&fixture.store, &fixture.claim, &doc).unwrap();
        let stale = fixture
            .store
            .execution_admission_snapshot(fixture.pool)
            .unwrap();
        let candidate = stale
            .queued
            .iter()
            .find(|row| row.unit == AdmissionUnit::Probe(fixture.claim.context().probe_id))
            .unwrap();
        fixture
            .store
            .register_principal("concurrent:bump", "user", "concurrent:bump")
            .unwrap();
        let error = fixture
            .store
            .record_admission_eligibility(unleash_store::AdmissionEligibilityObservation {
                evidence_id: fixture.store.config().id_generator.new_uuid(),
                observer_principal_id: observer_principal(&fixture.claim).into(),
                object_hash: hash,
                unit: candidate.unit,
                unit_revision: candidate.revision,
                source_revision: stale.source_revision,
                authority_generation: stale.authority_generation,
                daemon_epoch: stale.daemon_epoch,
                valid_until: fixture.claim.context().deadline,
                urgency: unleash_store::AdmissionUrgency::Ordinary,
            })
            .unwrap_err();
        assert!(matches!(error, StoreError::RevisionConflict { .. }));
        let step = attempt_admission(&fixture.store, &fixture.claim, &slot, &doc).unwrap();
        assert!(matches!(step, AdmissionStep::Admitted(_)));
        assert!(slot.lock().unwrap().is_some());
    }

    #[test]
    fn attempt_admission_retries_after_eligibility_revision_conflict() {
        let fixture = setup_claimed_connect_probe("connect-elig-toctou");
        let slot = Mutex::new(None);
        let doc = Mutex::new(None);
        let injected = AtomicBool::new(false);
        let step = attempt_admission_inner(
            &fixture.store,
            &fixture.claim,
            &slot,
            &doc,
            |store, stage| {
                if stage == SnapshotStage::BeforeEligibilityRecord
                    && !injected.swap(true, Ordering::SeqCst)
                {
                    store.register_principal("concurrent:elig-race", "user", "concurrent:race")?;
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(step, AdmissionStep::RetryImmediately);
        assert!(slot.lock().unwrap().is_none());

        let next = attempt_admission(&fixture.store, &fixture.claim, &slot, &doc).unwrap();
        assert!(matches!(next, AdmissionStep::Admitted(_)));
        assert!(slot.lock().unwrap().is_some());
        let expected_probe = ProviderProbeId::from_uuid(fixture.claim.context().probe_id.as_uuid());
        assert_eq!(
            slot.lock().unwrap().as_ref().unwrap().unit,
            AdmissionUnit::Probe(expected_probe)
        );
    }

    #[test]
    fn attempt_admission_retries_after_schedule_revision_conflict() {
        let fixture = setup_claimed_connect_probe("connect-sched-toctou");
        let slot = Mutex::new(None);
        let doc = Mutex::new(None);
        let injected = AtomicBool::new(false);
        let step = attempt_admission_inner(
            &fixture.store,
            &fixture.claim,
            &slot,
            &doc,
            |store, stage| {
                if stage == SnapshotStage::BeforeScheduleExecution
                    && !injected.swap(true, Ordering::SeqCst)
                {
                    store.register_principal(
                        "concurrent:sched-race",
                        "user",
                        "concurrent:sched-race",
                    )?;
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(step, AdmissionStep::RetryImmediately);
        assert!(slot.lock().unwrap().is_none());

        let next = attempt_admission(&fixture.store, &fixture.claim, &slot, &doc).unwrap();
        assert!(matches!(next, AdmissionStep::Admitted(_)));
        assert!(slot.lock().unwrap().is_some());
    }
}

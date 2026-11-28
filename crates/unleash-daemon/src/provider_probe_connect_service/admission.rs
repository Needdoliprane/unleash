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
use unleash_domain::{ActionState, Revision};
use unleash_store::{
    AdmissionOutcome, AdmissionUnit, BrokerPhaseRequest, ExecutionContinuation, StoreError,
    UnleashStore,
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
            .ok_or(BrokerJournalError::Unconfirmed)?;
        // Subscribe before reading durable inputs; a wakeup is never permission.
        let mut changes = state.subscriptions.observe_internal();
        let mut draining = state.drain_started_tx.subscribe();
        tokio::time::timeout(Duration::from_millis(remaining), async {
            loop {
                if *state.drain_started_tx.borrow() {
                    return Err(BrokerJournalError::Unconfirmed);
                }
                let store = Arc::clone(&state.store);
                let claim = Arc::clone(&self.claim);
                let slot = Arc::clone(&self.continuation);
                let activity = Arc::clone(&self.activity);
                let result = tokio::task::spawn_blocking(move || {
                    let _activity = activity;
                    if let Some(current) = slot.lock().map_err(|_| unavailable())?.clone() {
                        claim.validate_continuation(&store, current)?;
                        return Ok(None);
                    }
                    observe_eligibility(&store, &claim)?;
                    let pool = store.global_execution_pool_id()?;
                    let snapshot = store.execution_admission_snapshot(pool)?;
                    let mut inputs = ExecutionSchedulingInputs::default();
                    // Connect reserves no monetary amount or model call. Other
                    // producers must supply their own plans; they stay ineligible
                    // here unless their plan is known, rather than fabricated.
                    inputs
                        .budgets
                        .insert(AdmissionUnit::Probe(claim.context().probe_id), vec![]);
                    let (outcome, _) =
                        match schedule_execution(&store, pool, snapshot.token, inputs) {
                            Ok(result) => result,
                            // The unresolved-server bound is inside the same V008
                            // transaction. Wait for a durable change, never dispatch
                            // or synthesize another capacity reservation.
                            Err(StoreError::CapacityBlocked(_)) => {
                                tracing::debug!(
                                    stage = "v008_capacity_blocked",
                                    probe_id = %claim.context().probe_id,
                                    "Connect awaits existing capacity"
                                );
                                return Ok(None);
                            }
                            Err(error) => return Err(error),
                        };
                    if let AdmissionOutcome::Admitted(commit) = &outcome {
                        if commit.unit == AdmissionUnit::Probe(claim.context().probe_id) {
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
                            claim.validate_continuation(&store, continuation.clone())?;
                            *slot.lock().map_err(|_| unavailable())? = Some(continuation);
                        }
                        return Ok(Some(commit.event_cursor));
                    }
                    Ok(None)
                })
                .await
                .map_err(|_| BrokerJournalError::Unconfirmed)?
                .map_err(|_| BrokerJournalError::Unconfirmed)?;
                if let Some(cursor) = result {
                    publish_committed_events_ordered(
                        state,
                        cursor.stream_id,
                        cursor.sequence.as_u64(),
                        1,
                        &[],
                    )
                    .await;
                }
                if self
                    .continuation
                    .lock()
                    .map_err(|_| BrokerJournalError::Unconfirmed)?
                    .is_some()
                {
                    return Ok(());
                }
                // The stop coordinator first waits for broker activity and only
                // then publishes stop events. An outbox-only wait would keep
                // this original owner alive until its deadline, blocking drain.
                tokio::select! {
                    biased;
                    _=draining.changed()=>return Err(BrokerJournalError::Unconfirmed),
                    notification=changes.changed()=>notification.map_err(|()|BrokerJournalError::Unconfirmed)?,
                }
            }
        })
        .await
        .map_err(|_| BrokerJournalError::Unconfirmed)?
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

fn observe_eligibility(store: &UnleashStore, claim: &TransportOwner) -> Result<(), StoreError> {
    let c = claim.context();
    let bytes = store.read_verified_object_bytes(c.configuration_digest)?;
    if unleash_domain::Sha256Digest::from_bytes(&bytes) != c.configuration_digest {
        return Err(unavailable());
    }
    let (producer, kind, transport, observer) = match claim {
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
    };
    let value = serde_json::json!({"schema_version":1,"producer":producer,"probe_id":c.probe_id,
        "receipt_id":c.receipt_id,"action_id":c.action_id,"claim_id":claim.claim_id(),"context_digest":claim.context_digest(),
        "configuration_digest":c.configuration_digest,"mandate_digest":c.mandate_digest,"policy_digest":c.policy_digest,
        "transport":transport,"authority_generation":c.authority_generation,"daemon_epoch":c.daemon_epoch});
    let hash = super::observation::publish_document(store, &value, kind, "eligibility")?;
    let snapshot = store.execution_admission_snapshot(store.global_execution_pool_id()?)?;
    let candidate = snapshot
        .queued
        .iter()
        .find(|row| row.unit == AdmissionUnit::Probe(c.probe_id))
        .ok_or_else(unavailable)?;
    store.record_admission_eligibility(unleash_store::AdmissionEligibilityObservation {
        evidence_id: store.config().id_generator.new_uuid(),
        observer_principal_id: observer.into(),
        object_hash: hash,
        unit: candidate.unit,
        unit_revision: candidate.revision,
        source_revision: snapshot.source_revision,
        authority_generation: snapshot.authority_generation,
        daemon_epoch: snapshot.daemon_epoch,
        valid_until: c.deadline,
        urgency: unleash_store::AdmissionUrgency::Ordinary,
    })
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
            let state = self
                .runtime
                .upgrade()
                .ok_or(BrokerJournalError::Unconfirmed)?;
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
                return Err(BrokerJournalError::Unconfirmed);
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
                .map_err(|_| {tracing::warn!(phase=phase_name,stage="phase_writer_task","Connect journal refused");BrokerJournalError::Unconfirmed})?
                .map_err(|error| {tracing::warn!(phase=phase_name,stage="phase_writer",probe_id=%self.claim.context().probe_id,code=%error.error_code(),reason=?error.reason_code(),refusal=closed_refusal(&error),"Connect journal refused");BrokerJournalError::Unconfirmed})?;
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

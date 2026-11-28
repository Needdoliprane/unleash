//! Admit a staged probe and journal its decision, dispatch and execution observation.

use super::publish_generation_cursor;
use crate::broker_activity::BrokerActivityGuard;
use crate::ipc::DaemonRuntimeState;
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::sync::OwnedSemaphorePermit;
#[cfg(test)]
use tokio::sync::watch;
use unleash_action_broker::guard_port::{
    DEFAULT_EVALUATE_TIMEOUT_MS, DEFAULT_HEALTH_CHECK_INTERVAL_MS,
};
use unleash_action_broker::journal::PendingAuthorization;
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, AuthorityLayer, AuthorizationDecision,
    AuthorizationEvaluation, AuthorizationOutcome, BoxFuture, BrokerConfig, BrokerJournalEntry,
    BrokerJournalError, BrokerJournalPort, EffectiveAuthority, EffectsClass, GuardMode,
    HostIsolationProbe, InitialEffectivePolicy, IsolationMode, LocalAuthorityFallbackPolicy,
    NONE_ACCEPTED_PROFILE_ID, NormalizedResourceRef, ObservationCause, PlatformKeyringSecretStore,
    ScopeKind, StrictNoneAcceptedObligationChecker, SystemClockAndTimer,
    compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActionState, AuthorityGeneration, AuthorizationEvaluationId, ClockPort, DispatchId,
    LineageFence, Revision, Sha256Digest,
};
use unleash_model_router::{
    ollama::OllamaOutcome,
    ollama_transport::{
        FrozenOllamaChatRequest, OllamaChatError, OllamaChatExecution, OllamaChatObservation,
        OllamaChatObservationPort, execute_managed,
    },
    transport::BrokerDispatch,
};
use unleash_protocol::{
    CommandEnvelope, EventCursor,
    provider_probe::{OllamaChatPreparationError, OllamaChatPreparationRefusal},
};
use unleash_store::{
    BrokerEvaluation, BrokerIntent, BrokerPhase, BrokerPhaseRequest, CallerAuthority,
    GuardPolicyMode, GuardTransport, ManagedGenerationAdmission, ManagedGenerationAuthorizing,
    ManagedGenerationDispatchPermit, ManagedGenerationObservation, PROVIDER_PROBE_VERB,
    PolicyIsolationMode, StoreError, UnleashStore,
};
use uuid::Uuid;

const OLLAMA_CHAT_OUTCOME_UNKNOWN: &str = "ollama_chat_outcome_unknown";

#[derive(Debug, thiserror::Error)]
pub(super) enum GenerationDecisionError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Broker(#[from] ActionBrokerError),
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Placement(#[from] super::ProviderServiceLaunchError),
    #[error("generation action {action_id} awaits approval (evaluation {evaluation_id})")]
    ApprovalRequired {
        action_id: ActionId,
        evaluation_id: AuthorizationEvaluationId,
    },
    #[error("generation preparation refused for {action_id} (evaluation {evaluation_id})")]
    PreparationRefused {
        action_id: ActionId,
        evaluation_id: AuthorizationEvaluationId,
    },
    #[error(transparent)]
    Transport(#[from] OllamaChatError),
}

pub(super) enum GenerationPreparationError {
    Definitive(OllamaChatPreparationRefusal),
    Indeterminate(OllamaChatError),
}

impl From<OllamaChatPreparationError> for GenerationPreparationError {
    fn from(error: OllamaChatPreparationError) -> Self {
        match error {
            OllamaChatPreparationError::Definitive(proof) => Self::Definitive(proof),
            OllamaChatPreparationError::DigestUnavailable => {
                Self::Indeterminate(OllamaChatError::DigestUnavailable)
            }
            _ => Self::Indeterminate(OllamaChatError::InvalidRequest),
        }
    }
}

pub(super) struct GenerationAuthorization {
    pub(super) broker: ActionBroker,
    pub(super) authority: EffectiveAuthority,
    pub(super) outcome: AuthorizationOutcome,
    pub(super) transport: Arc<GenerationTransportHandoff>,
}

#[derive(Clone)]
pub(super) struct GenerationGuards {
    _mutation_permit: Option<Arc<OwnedSemaphorePermit>>,
    _activity: Arc<BrokerActivityGuard>,
}

#[derive(Clone)]
pub(super) struct GenerationActivity {
    state: Option<Arc<DaemonRuntimeState>>,
    guards: Option<GenerationGuards>,
}

#[cfg(test)]
impl From<Arc<BrokerActivityGuard>> for GenerationActivity {
    fn from(guard: Arc<BrokerActivityGuard>) -> Self {
        Self {
            state: None,
            guards: Some(GenerationGuards {
                _mutation_permit: None,
                _activity: guard,
            }),
        }
    }
}

impl GenerationActivity {
    pub(super) fn published(
        state: Arc<DaemonRuntimeState>,
        guard: Arc<BrokerActivityGuard>,
        mutation_permit: Arc<OwnedSemaphorePermit>,
    ) -> Self {
        Self {
            state: Some(state),
            guards: Some(GenerationGuards {
                _mutation_permit: Some(mutation_permit),
                _activity: guard,
            }),
        }
    }

    #[cfg(test)]
    const fn standalone() -> Self {
        Self {
            state: None,
            guards: None,
        }
    }

    /// Keep both guards alive if the blocking operation outlives its waiting future.
    pub(super) fn writer_guards(&self) -> Option<GenerationGuards> {
        self.guards.clone()
    }

    async fn publish(&self, cursor: EventCursor) {
        if let Some(state) = &self.state {
            publish_generation_cursor(state, cursor).await;
        }
    }
}

/// Continue the placement reported by the caller under its broker activity guard.
/// A drain starting during placement leaves any staged proof available for recovery.
///
/// # Errors
/// Propagates scheduler, broker and transport errors from the continuation.
#[cfg(test)]
pub(super) async fn continue_after_placement(
    store: &Arc<UnleashStore>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    placement: Option<Uuid>,
    drain_started: &watch::Receiver<bool>,
    activity: impl Into<GenerationActivity>,
    execute: impl for<'a> FnOnce(
        &'a ManagedGenerationAdmission,
        BrokerDispatch<'a>,
        Arc<GenerationTransportHandoff>,
    ) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>>
    + Send,
) -> Result<Option<OllamaChatExecution>, GenerationDecisionError> {
    let Some(evidence) = placement else {
        return Ok(None);
    };
    if *drain_started.borrow() {
        return Ok(None);
    }
    continue_staged_generation_with_activity(
        store,
        command,
        caller,
        evidence,
        activity.into(),
        execute,
    )
    .await
}

/// Continue an exact staged placement with the transport for the admitted probe.
///
/// An unchanged admission leaves the proof staged. The transport receives the authorized
/// broker binding once and must commit dispatch through that broker before the exchange.
///
/// # Errors
/// Distinguishes a pending human approval from scheduler, broker and transport errors.
///
/// # Cancellation safety
/// An admission committed before cancellation keeps its reservation for recovery.
#[cfg(test)]
pub(super) async fn continue_staged_generation(
    store: &Arc<UnleashStore>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    evidence: Uuid,
    execute: impl for<'a> FnOnce(
        &'a ManagedGenerationAdmission,
        BrokerDispatch<'a>,
        Arc<GenerationTransportHandoff>,
    ) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>>
    + Send,
) -> Result<Option<OllamaChatExecution>, GenerationDecisionError> {
    continue_staged_generation_with_activity(
        store,
        command,
        caller,
        evidence,
        GenerationActivity::standalone(),
        execute,
    )
    .await
}

#[cfg(test)]
async fn continue_staged_generation_with_activity(
    store: &Arc<UnleashStore>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    evidence: Uuid,
    activity: GenerationActivity,
    execute: impl for<'a> FnOnce(
        &'a ManagedGenerationAdmission,
        BrokerDispatch<'a>,
        Arc<GenerationTransportHandoff>,
    ) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>>
    + Send,
) -> Result<Option<OllamaChatExecution>, GenerationDecisionError> {
    continue_with_preparation(
        store,
        command,
        caller,
        evidence,
        activity,
        |_, _| Ok(()),
        |(), admission, dispatch, handoff| execute(admission, dispatch, handoff),
    )
    .await
}

/// Prepare the request with its original admission and decision before giving the executor
/// any broker dispatch access. Only a definitive proof can close an undispatched probe.
#[cfg(test)]
pub(super) async fn continue_staged_generation_with_preparation(
    store: &Arc<UnleashStore>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    evidence: Uuid,
    prepare: impl FnOnce(
        &ManagedGenerationAdmission,
        &AuthorizationDecision,
    ) -> Result<FrozenOllamaChatRequest, GenerationPreparationError>
    + Send,
    execute: impl for<'a> FnOnce(
        FrozenOllamaChatRequest,
        &'a ManagedGenerationAdmission,
        BrokerDispatch<'a>,
        Arc<GenerationTransportHandoff>,
    ) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>>
    + Send,
) -> Result<Option<OllamaChatExecution>, GenerationDecisionError> {
    continue_with_preparation(
        store,
        command,
        caller,
        evidence,
        GenerationActivity::standalone(),
        prepare,
        execute,
    )
    .await
}

pub(super) async fn continue_with_preparation<Prepared: Send>(
    store: &Arc<UnleashStore>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    evidence: Uuid,
    activity: GenerationActivity,
    prepare: impl FnOnce(
        &ManagedGenerationAdmission,
        &AuthorizationDecision,
    ) -> Result<Prepared, GenerationPreparationError>
    + Send,
    execute: impl for<'a> FnOnce(
        Prepared,
        &'a ManagedGenerationAdmission,
        BrokerDispatch<'a>,
        Arc<GenerationTransportHandoff>,
    ) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>>
    + Send,
) -> Result<Option<OllamaChatExecution>, GenerationDecisionError> {
    let writer = Arc::clone(store);
    let command = command.clone();
    let caller = caller.clone();
    let writer_guards = activity.writer_guards();
    let (admission, _) = tokio::task::spawn_blocking(move || {
        let _guards = writer_guards;
        crate::execution_scheduler::schedule_managed_generation(
            &writer, &command, &caller, evidence,
        )
    })
    .await??;
    let Some(admission) = admission else {
        return Ok(None);
    };
    activity.publish(admission.commit.event_cursor).await;
    let admission = Arc::new(admission);
    let GenerationAuthorization {
        broker,
        authority,
        outcome,
        transport,
    } = authorize_admitted_generation_with_activity(store, &admission, activity.clone()).await?;
    let decision = match outcome {
        AuthorizationOutcome::Authorized(decision) => decision,
        AuthorizationOutcome::ApprovalRequired {
            action_id,
            evaluation_id,
            ..
        } => {
            return Err(GenerationDecisionError::ApprovalRequired {
                action_id,
                evaluation_id,
            });
        }
    };
    let request = match prepare(&admission, &decision) {
        Ok(request) => request,
        Err(GenerationPreparationError::Definitive(proof)) => {
            record_preparation_refusal(store, admission, &decision, &activity, proof).await?;
            return Err(GenerationDecisionError::PreparationRefused {
                action_id: decision.action_id,
                evaluation_id: decision.evaluation_id,
            });
        }
        Err(GenerationPreparationError::Indeterminate(error)) => return Err(error.into()),
    };
    let secrets = PlatformKeyringSecretStore::new(Arc::new(
        unleash_platform::UnavailableOsKeyring::new("Secrets interdits pour la génération managée"),
    ));
    let dispatch = BrokerDispatch {
        broker: &broker,
        action: decision.action_id,
        decision: &decision.decision_ref,
        fence: transport.fence,
        authority: &authority,
        clock: Arc::clone(&transport.clock),
        secrets: &secrets,
    };
    Ok(Some(
        execute(request, &admission, dispatch, transport).await?,
    ))
}

pub(super) fn execute_native_generation<'a>(
    request: FrozenOllamaChatRequest,
    _admission: &'a ManagedGenerationAdmission,
    dispatch: BrokerDispatch<'a>,
    handoff: Arc<GenerationTransportHandoff>,
) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>> {
    Box::pin(async move {
        let claim = Arc::clone(&handoff);
        execute_managed(request, dispatch, handoff.as_ref(), move |permit| {
            claim.claim_dispatch(
                permit.action_id(),
                permit.dispatch_id(),
                permit.request_digest(),
            )
        })
        .await
    })
}

async fn record_preparation_refusal(
    store: &Arc<UnleashStore>,
    admission: Arc<ManagedGenerationAdmission>,
    authorized: &AuthorizationDecision,
    activity: &GenerationActivity,
    proof: OllamaChatPreparationRefusal,
) -> Result<(), GenerationDecisionError> {
    let decision = crate::broker_journal::decision(authorized)
        .map_err(|_| StoreError::EvidenceUnavailable("décision de préparation illisible".into()))?;
    let refusal = admission.bind_definitive_preparation_refusal(decision.clone(), proof)?;
    let store = Arc::clone(store);
    let writer_guards = activity.writer_guards();
    let cursor = tokio::task::spawn_blocking(move || {
        let _guards = writer_guards;
        store.commit_managed_generation_preparation_refusal(&admission, &decision, &refusal)
    })
    .await??;
    activity.publish(cursor).await;
    Ok(())
}

#[cfg(test)]
pub(super) async fn authorize_admitted_generation(
    store: &Arc<UnleashStore>,
    admission: &Arc<ManagedGenerationAdmission>,
) -> Result<GenerationAuthorization, GenerationDecisionError> {
    authorize_admitted_generation_with_activity(store, admission, GenerationActivity::standalone())
        .await
}

async fn authorize_admitted_generation_with_activity(
    store: &Arc<UnleashStore>,
    admission: &Arc<ManagedGenerationAdmission>,
    activity: GenerationActivity,
) -> Result<GenerationAuthorization, GenerationDecisionError> {
    let reader = Arc::clone(store);
    let handoff = Arc::clone(admission);
    let reader_guards = activity.writer_guards();
    let original = tokio::task::spawn_blocking(move || {
        let _guards = reader_guards;
        reader.read_managed_generation_authorizing(&handoff)
    })
    .await??;
    let intent: ActionIntent = serde_json::from_value(serde_json::Value::Object(
        original.intent().manifest.clone(),
    ))
    .map_err(|_| StoreError::EvidenceUnavailable("intention de génération illisible".into()))?;
    let policy = initial_policy(&original)?;
    let authority = effective_authority(&original, &intent, policy.isolation_mode)?;
    let evaluation = original.evaluation();
    let transport = Arc::new(GenerationTransportHandoff {
        fence: intent.lineage_fence,
        clock: Arc::clone(&store.config().clock),
        clock_uncertain: Arc::clone(&store.config().clock_uncertain),
        continuation: Mutex::new(GenerationContinuation::default()),
    });
    let journal = Arc::new(GenerationDecisionJournal {
        store: Arc::clone(store),
        original: Arc::new(original),
        admission: Arc::clone(admission),
        transport: Arc::clone(&transport),
        activity,
        pending: PendingAuthorization {
            evaluation: AuthorizationEvaluation {
                evaluation_id: evaluation.evaluation_id,
                previous_evaluation_id: evaluation.previous_evaluation_id,
            },
            intent: intent.clone(),
        },
    });
    let timer = Arc::new(SystemClockAndTimer::new());
    let broker = ActionBroker::new_with_policy_snapshot(
        store.config().clock.clone(),
        timer.clone(),
        timer,
        store.config().id_generator.clone(),
        Arc::new(HostIsolationProbe),
        Arc::new(StrictNoneAcceptedObligationChecker),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig {
            current_fence: policy.lineage_fence,
            evaluate_timeout: Duration::from_millis(DEFAULT_EVALUATE_TIMEOUT_MS),
            health_check_interval: Duration::from_millis(DEFAULT_HEALTH_CHECK_INTERVAL_MS),
            cache_max_entries: 1,
            cache_ttl: Duration::ZERO,
            canaries_to_redact: vec![],
        },
        journal,
        policy,
    )?;
    let outcome = broker.authorize_action(intent, &authority).await?;
    Ok(GenerationAuthorization {
        broker,
        authority,
        outcome,
        transport,
    })
}

fn initial_policy(
    original: &ManagedGenerationAuthorizing,
) -> Result<InitialEffectivePolicy, ActionBrokerError> {
    let policy = original.policy();
    let intent = original.intent();
    if let Some(guard) = &policy.guard_config
        && (guard.guard_mode != GuardPolicyMode::BrokerOnly
            || guard.endpoint.is_some()
            || guard.transport != GuardTransport::None
            || guard.secret_ref_id.is_some()
            || guard.fallback_policy_ref.is_some()
            || guard.guard_mapping_profile != NONE_ACCEPTED_PROFILE_ID)
    {
        return Err(ActionBrokerError::GuardUnavailable {
            reason: "Managed generation requires a qualified Guard port".into(),
        });
    }
    Ok(InitialEffectivePolicy {
        project_id: intent.project_id,
        policy_revision: intent.policy_revision,
        scope_revision: intent.scope_revision,
        policy_digest: original.probe().context.security_policy_digest,
        isolation_mode: match policy.effective_isolation_mode {
            PolicyIsolationMode::Standard => IsolationMode::Standard,
            PolicyIsolationMode::Strict => IsolationMode::Strict,
        },
        guard_mode: GuardMode::BrokerOnly,
        lineage_fence: intent.lineage_fence,
    })
}

fn effective_authority(
    original: &ManagedGenerationAuthorizing,
    intent: &ActionIntent,
    isolation_mode: IsolationMode,
) -> Result<EffectiveAuthority, StoreError> {
    // The Store bound these resources to the exact profile and managed placement.
    let [
        NormalizedResourceRef::ModelTarget { .. },
        NormalizedResourceRef::NetworkEndpoint { host, .. },
    ] = intent.resource_refs.as_slice()
    else {
        return Err(StoreError::EvidenceUnavailable(
            "destination de génération managée absente".into(),
        ));
    };
    let context = &original.probe().context;
    Ok(compute_effective_authority(
        context.project_id,
        context.policy_revision,
        context.scope_revision,
        &[AuthorityLayer {
            layer_name: "provider_generation_mandate".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([PROVIDER_PROBE_VERB.into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![]),
            allowed_network_hosts: Some(BTreeSet::from([host.clone()])),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: context.preparation.model_policy,
            data_locality: context.preparation.locality,
            isolation_mode,
            require_action_isolation: isolation_mode == IsolationMode::Strict,
            max_scope_kind: if context.project_id.is_some() {
                ScopeKind::Project
            } else {
                ScopeKind::Global
            },
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    ))
}

struct GenerationDecisionJournal {
    store: Arc<UnleashStore>,
    original: Arc<ManagedGenerationAuthorizing>,
    admission: Arc<ManagedGenerationAdmission>,
    transport: Arc<GenerationTransportHandoff>,
    activity: GenerationActivity,
    pending: PendingAuthorization,
}

#[derive(Default)]
struct GenerationContinuation {
    decision_revision: Option<Revision>,
    dispatch: Option<GenerationDispatch>,
}

enum GenerationDispatch {
    Committed(ManagedGenerationDispatchPermit),
    Claimed {
        permit: ManagedGenerationDispatchPermit,
        native: Option<ManagedGenerationObservation>,
    },
}

pub(super) struct GenerationTransportHandoff {
    fence: LineageFence,
    clock: Arc<dyn ClockPort>,
    clock_uncertain: Arc<AtomicBool>,
    continuation: Mutex<GenerationContinuation>,
}

impl GenerationTransportHandoff {
    /// Consume the permission to send, keeping the original permit for the journal.
    /// The router callback supplies these fields from `ManagedOllamaDispatch`.
    pub(super) fn claim_dispatch(
        &self,
        action_id: ActionId,
        dispatch_id: DispatchId,
        request_digest: Sha256Digest,
    ) -> Result<(), OllamaChatError> {
        let mut continuation = self
            .continuation
            .lock()
            .map_err(|_| OllamaChatError::Unavailable)?;
        match continuation.dispatch.take() {
            Some(GenerationDispatch::Committed(permit))
                if matches_dispatch_permit(&permit, action_id, dispatch_id, request_digest)
                    && !self.clock_uncertain.load(Ordering::Acquire)
                    && self.clock.now_ms() < permit.expires_at() =>
            {
                continuation.dispatch = Some(GenerationDispatch::Claimed {
                    permit,
                    native: None,
                });
                Ok(())
            }
            other => {
                continuation.dispatch = other;
                Err(OllamaChatError::Unavailable)
            }
        }
    }
}

fn matches_dispatch_permit(
    permit: &ManagedGenerationDispatchPermit,
    action_id: ActionId,
    dispatch_id: DispatchId,
    request_digest: Sha256Digest,
) -> bool {
    permit.commit().action_id == action_id
        && permit.dispatch_id() == dispatch_id
        && permit.transport_digest() == request_digest
}

impl OllamaChatObservationPort for GenerationTransportHandoff {
    fn persist<'a>(
        &'a self,
        observation: &'a OllamaChatObservation,
        _outcome: &'a OllamaOutcome,
    ) -> BoxFuture<'a, Result<(), OllamaChatError>> {
        Box::pin(async move {
            let mut continuation = self
                .continuation
                .lock()
                .map_err(|_| OllamaChatError::Unavailable)?;
            let Some(GenerationDispatch::Claimed { permit, native }) =
                continuation.dispatch.as_mut()
            else {
                return Err(OllamaChatError::Unavailable);
            };
            if native.is_some()
                || !matches_dispatch_permit(
                    permit,
                    observation.action_id,
                    observation.dispatch_id,
                    observation.request_digest,
                )
            {
                return Err(OllamaChatError::Unavailable);
            }
            *native = Some(ManagedGenerationObservation {
                schema_version: 1,
                action_id: observation.action_id,
                dispatch_id: observation.dispatch_id,
                request_digest: observation.request_digest,
                response_digest: observation.response_digest,
                outcome_digest: observation.outcome_digest,
                observed_at_ms: observation.observed_at_ms,
            });
            Ok(())
        })
    }
}

fn project_generation_entry(
    entry: &BrokerJournalEntry,
) -> Result<(BrokerEvaluation, BrokerIntent, BrokerPhase), BrokerJournalError> {
    let BrokerJournalEntry::Observation {
        evaluation,
        observation_revision,
        cause: ObservationCause::Execution,
        intent,
        receipt,
        reason: Some(reason),
    } = entry
    else {
        return crate::broker_journal::project(entry);
    };
    if receipt.state != ActionState::OutcomeUnknown
        || receipt.output_digest.is_some()
        || receipt.remote_audit_ref.is_some()
        || receipt.remote_audit_unavailable
        || reason.as_str() != OLLAMA_CHAT_OUTCOME_UNKNOWN
    {
        return Err(BrokerJournalError::Unconfirmed);
    }

    // REQ-MODEL-015: validate the receipt through the shared projection, then restore
    // the closed reason of the managed executor. The append still needs its claimed permit.
    let (evaluation, intent, mut phase) =
        crate::broker_journal::project(&BrokerJournalEntry::Observation {
            evaluation: evaluation.clone(),
            observation_revision: *observation_revision,
            cause: ObservationCause::Execution,
            intent: intent.clone(),
            receipt: receipt.clone(),
            reason: None,
        })?;
    let BrokerPhase::Observation {
        reason: stored_reason,
        ..
    } = &mut phase
    else {
        return Err(BrokerJournalError::Unconfirmed);
    };
    *stored_reason = Some(reason.clone());
    Ok((evaluation, intent, phase))
}

fn commit_generation_phase(
    store: &UnleashStore,
    original: &ManagedGenerationAuthorizing,
    admission: &ManagedGenerationAdmission,
    handoff: &GenerationTransportHandoff,
    authority_generation: AuthorityGeneration,
    evaluation: BrokerEvaluation,
    phase: BrokerPhase,
) -> Result<EventCursor, BrokerJournalError> {
    let mut continuation = handoff
        .continuation
        .lock()
        .map_err(|_| BrokerJournalError::Unconfirmed)?;
    let request = |phase, expected_revision| BrokerPhaseRequest {
        authority_generation,
        expected_revision,
        evaluation,
        phase,
    };
    let result = match &phase {
        BrokerPhase::Authorization { .. } => store
            .commit_managed_generation_authorization(original, request(phase, original.revision()))
            .map(|commit| {
                continuation.decision_revision = Some(commit.revision);
                commit.event_cursor
            }),
        BrokerPhase::Dispatch { .. } => {
            if continuation.dispatch.is_some() {
                return Err(BrokerJournalError::Unconfirmed);
            }
            let revision = continuation
                .decision_revision
                .ok_or(BrokerJournalError::Unconfirmed)?;
            let transport = admission
                .inputs
                .managed_transport
                .ok_or(BrokerJournalError::Unconfirmed)?;
            store
                .commit_managed_generation_dispatch(
                    &admission.commit,
                    request(phase, revision),
                    transport.request_digest,
                )
                .map(|permit| {
                    let cursor = permit.commit().event_cursor;
                    continuation.dispatch = Some(GenerationDispatch::Committed(permit));
                    cursor
                })
        }
        BrokerPhase::Observation {
            receipt, reason, ..
        } => {
            let Some(GenerationDispatch::Claimed { permit, native }) =
                continuation.dispatch.as_ref()
            else {
                return Err(BrokerJournalError::Unconfirmed);
            };
            // Keep the permit and staged fact for reconciliation if the writer fails.
            // Only a successful receipt can attach the fact to the durable observation.
            let native_for_commit = match (receipt.state, reason.as_deref(), native) {
                (ActionState::ObservedSuccess, None, Some(fact)) => Some(fact.clone()),
                (ActionState::OutcomeUnknown, Some(OLLAMA_CHAT_OUTCOME_UNKNOWN), _) => None,
                _ => return Err(BrokerJournalError::Unconfirmed),
            };
            store
                .commit_managed_generation_observation(
                    permit,
                    request(phase, permit.commit().revision),
                    native_for_commit,
                )
                .map(|commit| commit.event_cursor)
        }
        BrokerPhase::Authorizing { .. } => return Err(BrokerJournalError::Unconfirmed),
    };
    result.map_err(|error| {
        tracing::warn!(
            code = %error.error_code(),
            reason = ?error.reason_code(),
            "Acquittement de phase de génération indisponible",
        );
        BrokerJournalError::Unconfirmed
    })
}

impl BrokerJournalPort for GenerationDecisionJournal {
    fn load_pending_authorization(
        &self,
        action_id: ActionId,
    ) -> BoxFuture<'_, Result<Option<PendingAuthorization>, BrokerJournalError>> {
        Box::pin(async move {
            if action_id != self.pending.intent.action_id {
                return Err(BrokerJournalError::Unconfirmed);
            }
            Ok(Some(self.pending.clone()))
        })
    }

    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            let (evaluation, intent, phase) = project_generation_entry(entry)?;
            if !matches!(
                phase,
                BrokerPhase::Authorization { .. }
                    | BrokerPhase::Dispatch { .. }
                    | BrokerPhase::Observation { .. }
            ) || evaluation != self.original.evaluation()
                || &intent != self.original.intent()
            {
                return Err(BrokerJournalError::Unconfirmed);
            }
            let authority_generation = intent.lineage_fence.authority_generation;
            let store = Arc::clone(&self.store);
            let original = Arc::clone(&self.original);
            let admission = Arc::clone(&self.admission);
            let handoff = Arc::clone(&self.transport);
            let activity = self.activity.clone();
            // Once queued, the write and publication can finish if the broker caller drops.
            tokio::spawn(async move {
                let writer_guards = activity.writer_guards();
                let cursor = tokio::task::spawn_blocking(move || {
                    let _guards = writer_guards;
                    commit_generation_phase(
                        &store,
                        &original,
                        &admission,
                        &handoff,
                        authority_generation,
                        evaluation,
                        phase,
                    )
                })
                .await
                .map_err(|_| BrokerJournalError::Unconfirmed)??;
                activity.publish(cursor).await;
                Ok(())
            })
            .await
            .map_err(|_| BrokerJournalError::Unconfirmed)?
        })
    }
}

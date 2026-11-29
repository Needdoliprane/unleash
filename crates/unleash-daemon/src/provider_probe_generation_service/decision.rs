//! Continue a staged managed-generation probe under the existing broker and Store authority.

#[cfg(test)]
use super::GenerationExchange;
use super::{GenerationActivity, GenerationRoute, GenerationTransport};
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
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
#[cfg(test)]
use unleash_action_broker::{
    ActionExecutionFailure, ActionExecutionResult, ActionExecutorPort, ResolvedSecret,
};
use unleash_domain::{
    ActionId, ActionState, AuthorizationEvaluationId, DispatchId, Revision, Sha256Digest,
};
use unleash_model_router::{
    connect_transport::OwnedLoopbackPeer,
    ollama::OllamaOutcome,
    ollama_transport::{
        FrozenOllamaChatRequest, OllamaChatError, OllamaChatLimits, OllamaChatObservation,
        OllamaChatObservationPort, execute_managed,
    },
    transport::{BrokerDispatch, ProfileRef},
};
use unleash_protocol::{CommandEnvelope, EventCursor, canonical_sha256};
use unleash_store::{
    BrokerEvaluation, BrokerIntent, BrokerPhase, BrokerPhaseRequest, CallerAuthority,
    GuardPolicyMode, GuardTransport, ManagedGenerationAdmission, ManagedGenerationAuthorizing,
    ManagedGenerationDispatchPermit, ManagedGenerationObservation, PROVIDER_PROBE_VERB,
    PolicyIsolationMode, StoreError, UnleashStore,
};
use uuid::Uuid;

const OLLAMA_CHAT_OUTCOME_UNKNOWN: &str = "ollama_chat_outcome_unknown";
const OLLAMA_CHAT_PERMIT_UNAVAILABLE: &str = "ollama_chat_managed_permit_unavailable";

#[derive(Debug, thiserror::Error)]
pub(super) enum GenerationDecisionError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Broker(#[from] ActionBrokerError),
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Transport(#[from] OllamaChatError),
    #[error("generation action {action_id} awaits approval (evaluation {evaluation_id})")]
    ApprovalRequired {
        action_id: ActionId,
        evaluation_id: AuthorizationEvaluationId,
    },
}

pub(super) async fn continue_staged_generation(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: GenerationActivity,
    placement: (Uuid, BrokerEvaluation),
    transport: GenerationTransport,
) -> Result<(), GenerationDecisionError> {
    let (evidence, evaluation) = placement;
    let store = Arc::clone(&state.store);
    let writer_activity = activity.clone();
    let command = command.clone();
    let caller = caller.clone();
    let (admission, _) = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
        crate::execution_scheduler::schedule_managed_generation(&store, &command, &caller, evidence)
    })
    .await??;
    let Some(admission) = admission else {
        return Ok(());
    };
    publish_cursor(state, admission.commit.event_cursor).await;
    let store = Arc::clone(&state.store);
    let reader_activity = activity.clone();
    let writer = tokio::task::spawn_blocking(move || {
        let _activity = reader_activity;
        let original = store.read_managed_generation_authorizing(&admission)?;
        if original.evaluation() != evaluation {
            return Err(StoreError::EvidenceUnavailable(
                "évaluation de génération différente du placement engagé".into(),
            ));
        }
        Ok::<_, StoreError>(GenerationWriter {
            original,
            admission,
            progress: Mutex::new(GenerationProgress::default()),
        })
    })
    .await??;
    authorize_and_execute(state, activity, Arc::new(writer), transport).await
}

async fn authorize_and_execute(
    state: &Arc<DaemonRuntimeState>,
    activity: GenerationActivity,
    writer: Arc<GenerationWriter>,
    transport: GenerationTransport,
) -> Result<(), GenerationDecisionError> {
    let original = &writer.original;
    let unreadable = || StoreError::EvidenceUnavailable("intention de génération illisible".into());
    let manifest = serde_json::Value::Object(original.intent().manifest.clone());
    let intent: ActionIntent = serde_json::from_value(manifest).map_err(|_| unreadable())?;
    let digest = canonical_sha256(&intent).map_err(StoreError::from)?;
    if digest != original.intent().intent_digest {
        return Err(unreadable().into());
    }
    let fence = intent.lineage_fence;
    if fence.authority_generation != state.authority_generation || fence.epoch != state.daemon_epoch
    {
        return Err(StoreError::StaleFence {
            message: "autorité du probe managé hors époque active".into(),
        }
        .into());
    }
    let policy = initial_policy(original)?;
    let authority = effective_authority(original, &intent, policy.isolation_mode)?;
    let evaluation = original.evaluation();
    let journal = Arc::new(GenerationDecisionJournal {
        state: Arc::clone(state),
        activity,
        writer: Arc::clone(&writer),
        pending: PendingAuthorization {
            evaluation: AuthorizationEvaluation {
                evaluation_id: evaluation.evaluation_id,
                previous_evaluation_id: evaluation.previous_evaluation_id,
            },
            intent: intent.clone(),
        },
    });
    let store = &state.store;
    let timer = Arc::new(SystemClockAndTimer::new());
    let broker = ActionBroker::new_with_policy_snapshot(
        Arc::clone(&store.config().clock),
        timer.clone(),
        timer,
        Arc::clone(&store.config().id_generator),
        Arc::new(HostIsolationProbe),
        Arc::new(StrictNoneAcceptedObligationChecker),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig {
            current_fence: fence,
            evaluate_timeout: Duration::from_millis(DEFAULT_EVALUATE_TIMEOUT_MS),
            health_check_interval: Duration::from_millis(DEFAULT_HEALTH_CHECK_INTERVAL_MS),
            cache_max_entries: 1,
            cache_ttl: Duration::ZERO,
            canaries_to_redact: vec![],
        },
        journal,
        policy,
    )?;
    let decision = match broker.authorize_action(intent, &authority).await? {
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
    let secrets = PlatformKeyringSecretStore::new(Arc::new(
        unleash_platform::UnavailableOsKeyring::new("Secrets interdits pour la génération managée"),
    ));
    // A generic preparation failure leaves the admission held for reconciliation.
    let request = prepare_native_generation(&writer.admission, &decision, transport.peer)?;
    let dispatch = BrokerDispatch {
        broker: &broker,
        action: decision.action_id,
        decision: &decision.decision_ref,
        fence,
        authority: &authority,
        clock: Arc::clone(&store.config().clock),
        secrets: &secrets,
    };
    execute_generation_transport(store, &writer, transport.route, request, dispatch).await
}

fn prepare_native_generation(
    admission: &ManagedGenerationAdmission,
    decision: &AuthorizationDecision,
    peer: OwnedLoopbackPeer,
) -> Result<FrozenOllamaChatRequest, OllamaChatError> {
    let inputs = &admission.inputs;
    let probe = &inputs.probe;
    let body_digest = probe.payload_digest();
    if decision.action_id != probe.context.action_id || decision.payload_digest != body_digest {
        return Err(OllamaChatError::InvalidRequest);
    }
    let transport = inputs
        .managed_transport
        .ok_or(OllamaChatError::InvalidRequest)?;
    let preparation = &probe.context.preparation;
    let profile = ProfileRef::new(
        &preparation.requested_profile_id,
        preparation.requested_profile_version,
        transport.profile_digest,
    )
    .map_err(|_| OllamaChatError::InvalidRequest)?;
    let request = FrozenOllamaChatRequest::from_admitted_body(
        &inputs.transport_placement,
        profile,
        peer,
        &preparation.resolved_model_id,
        OllamaChatLimits {
            connect_ms: transport.connect_ms,
            total_ms: transport.total_ms,
            output_tokens: preparation.limits.max_output_tokens,
        },
        inputs.body.clone(),
        body_digest,
    )?;
    if request.payload_digest() != transport.request_digest {
        return Err(OllamaChatError::InvalidRequest);
    }
    Ok(request)
}

async fn execute_generation_transport(
    store: &UnleashStore,
    writer: &GenerationWriter,
    route: GenerationRoute,
    request: FrozenOllamaChatRequest,
    dispatch: BrokerDispatch<'_>,
) -> Result<(), GenerationDecisionError> {
    match route {
        GenerationRoute::Native => {
            execute_managed(request, dispatch, writer, |claim| {
                writer
                    .claim_dispatch(
                        store,
                        claim.action_id(),
                        claim.dispatch_id(),
                        claim.request_digest(),
                    )
                    .map(|_| ())
                    .map_err(|_| OllamaChatError::Unavailable)
            })
            .await?
            .receipt?;
        }
        #[cfg(test)]
        GenerationRoute::Fixture(exchange) => {
            let executor = GenerationExecutor {
                store,
                writer,
                request_digest: request.payload_digest(),
                exchange: Mutex::new(Some(exchange)),
            };
            dispatch
                .broker
                .execute_authorized(
                    dispatch.action,
                    dispatch.decision,
                    dispatch.fence,
                    dispatch.authority,
                    &executor,
                    dispatch.secrets,
                )
                .await?;
        }
    }
    Ok(())
}

async fn publish_cursor(state: &DaemonRuntimeState, cursor: EventCursor) {
    publish_committed_events_ordered(state, cursor.stream_id, cursor.sequence.as_u64(), 1, &[])
        .await;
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
    if !matches!(
        (receipt.state, reason.as_str()),
        (ActionState::OutcomeUnknown, OLLAMA_CHAT_OUTCOME_UNKNOWN)
            | (ActionState::ObservedFailure, OLLAMA_CHAT_PERMIT_UNAVAILABLE)
    )
        || receipt.output_digest.is_some()
        || receipt.remote_audit_ref.is_some()
        || receipt.remote_audit_unavailable
    {
        return Err(BrokerJournalError);
    }

    // REQ-MODEL-015: validate the receipt through the shared projection, then restore
    // the closed reason of the managed executor. The append checks the permit's local claim.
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
        return Err(BrokerJournalError);
    };
    *stored_reason = Some(reason.clone());
    Ok((evaluation, intent, phase))
}

struct GenerationDecisionJournal {
    state: Arc<DaemonRuntimeState>,
    activity: GenerationActivity,
    writer: Arc<GenerationWriter>,
    pending: PendingAuthorization,
}

impl BrokerJournalPort for GenerationDecisionJournal {
    fn load_pending_authorization(
        &self,
        action_id: ActionId,
    ) -> BoxFuture<'_, Result<Option<PendingAuthorization>, BrokerJournalError>> {
        Box::pin(async move {
            if action_id != self.pending.intent.action_id {
                return Err(BrokerJournalError);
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
            if evaluation != self.writer.original.evaluation()
                || &intent != self.writer.original.intent()
            {
                return Err(BrokerJournalError);
            }
            let state = Arc::clone(&self.state);
            let activity = self.activity.clone();
            let writer = Arc::clone(&self.writer);
            // Once queued, the write and publication can finish if the broker caller drops.
            tokio::spawn(async move {
                let store = Arc::clone(&state.store);
                let writer_activity = activity.clone();
                let cursor = tokio::task::spawn_blocking(move || {
                    let _activity = writer_activity;
                    writer.commit_phase(&store, evaluation, phase)
                })
                .await
                .map_err(|_| BrokerJournalError)??;
                if cursor.stream_id != state.stream_id {
                    return Err(BrokerJournalError);
                }
                publish_cursor(&state, cursor).await;
                drop(activity);
                Ok(())
            })
            .await
            .map_err(|_| BrokerJournalError)?
        })
    }
}

struct GenerationWriter {
    original: ManagedGenerationAuthorizing,
    admission: ManagedGenerationAdmission,
    progress: Mutex<GenerationProgress>,
}

#[derive(Default)]
struct GenerationProgress {
    decision_revision: Option<Revision>,
    dispatch: Option<GenerationDispatch>,
}

enum GenerationDispatch {
    Committed(Arc<ManagedGenerationDispatchPermit>),
    Claimed {
        permit: Arc<ManagedGenerationDispatchPermit>,
        native: Option<ManagedGenerationObservation>,
    },
}

impl GenerationDispatch {
    fn observation(
        &self,
        state: ActionState,
        reason: Option<&str>,
    ) -> Result<
        (
            &ManagedGenerationDispatchPermit,
            Option<&ManagedGenerationObservation>,
        ),
        BrokerJournalError,
    > {
        match (self, state, reason) {
            (
                Self::Claimed {
                    permit,
                    native: Some(fact),
                },
                ActionState::ObservedSuccess,
                None,
            ) => Ok((permit, Some(fact))),
            // An unclaimed marker alone is insufficient. The Store also requires its
            // permit to carry the local refusal recorded by the exact expired claim.
            (
                Self::Claimed { permit, .. },
                ActionState::OutcomeUnknown,
                Some(OLLAMA_CHAT_OUTCOME_UNKNOWN),
            )
            | (
                Self::Committed(permit),
                ActionState::ObservedFailure,
                Some(OLLAMA_CHAT_PERMIT_UNAVAILABLE),
            ) => Ok((permit, None)),
            _ => Err(BrokerJournalError),
        }
    }
}

impl GenerationWriter {
    fn commit_phase(
        &self,
        store: &UnleashStore,
        evaluation: BrokerEvaluation,
        phase: BrokerPhase,
    ) -> Result<EventCursor, BrokerJournalError> {
        let mut progress = self.progress.lock().map_err(|_| BrokerJournalError)?;
        let request = |phase, expected_revision| BrokerPhaseRequest {
            authority_generation: self.original.intent().lineage_fence.authority_generation,
            expected_revision,
            evaluation,
            phase,
        };
        let result = match &phase {
            BrokerPhase::Authorization { .. } => store
                .commit_managed_generation_authorization(
                    &self.original,
                    request(phase, self.original.revision()),
                )
                .map(|commit| {
                    progress.decision_revision = Some(commit.revision);
                    commit.event_cursor
                }),
            BrokerPhase::Dispatch { .. } => {
                if progress.dispatch.is_some() {
                    return Err(BrokerJournalError);
                }
                let revision = progress.decision_revision.ok_or(BrokerJournalError)?;
                let transport = self
                    .admission
                    .inputs
                    .managed_transport
                    .ok_or(BrokerJournalError)?;
                store
                    .commit_managed_generation_dispatch(
                        &self.admission.commit,
                        request(phase, revision),
                        transport.request_digest,
                    )
                    .map(|permit| {
                        let cursor = permit.commit().event_cursor;
                        progress.dispatch = Some(GenerationDispatch::Committed(Arc::new(permit)));
                        cursor
                    })
            }
            BrokerPhase::Observation {
                receipt, reason, ..
            } => {
                let (permit, native) = progress
                    .dispatch
                    .as_ref()
                    .ok_or(BrokerJournalError)?
                    .observation(receipt.state, reason.as_deref())?;
                // Keep the permit and any native fact if the writer cannot confirm the commit.
                store
                    .commit_managed_generation_observation(
                        permit,
                        request(phase, permit.commit().revision),
                        native.cloned(),
                    )
                    .map(|commit| commit.event_cursor)
            }
            BrokerPhase::Authorizing { .. } => return Err(BrokerJournalError),
        };
        result.map_err(|error| {
            tracing::warn!(
                code = %error.error_code(),
                reason = ?error.reason_code(),
                "Acquittement de phase de génération indisponible",
            );
            BrokerJournalError
        })
    }

    fn claim_dispatch(
        &self,
        store: &UnleashStore,
        action_id: ActionId,
        dispatch_id: DispatchId,
        request_digest: Sha256Digest,
    ) -> Result<Arc<ManagedGenerationDispatchPermit>, BrokerJournalError> {
        let mut progress = self.progress.lock().map_err(|_| BrokerJournalError)?;
        let Some(GenerationDispatch::Committed(permit)) = &mut progress.dispatch else {
            return Err(BrokerJournalError);
        };
        // The journal owns the permit exclusively until the executor takes it.
        store
            .claim_managed_generation_dispatch(
                Arc::get_mut(permit).ok_or(BrokerJournalError)?,
                action_id,
                dispatch_id,
                request_digest,
            )
            .map_err(|_| BrokerJournalError)?;
        let permit = Arc::clone(permit);
        progress.dispatch = Some(GenerationDispatch::Claimed {
            permit: Arc::clone(&permit),
            native: None,
        });
        Ok(permit)
    }

    fn retain_observation(
        &self,
        fact: ManagedGenerationObservation,
    ) -> Result<(), BrokerJournalError> {
        let mut progress = self.progress.lock().map_err(|_| BrokerJournalError)?;
        let Some(GenerationDispatch::Claimed { permit, native }) = progress.dispatch.as_mut()
        else {
            return Err(BrokerJournalError);
        };
        if native.is_some()
            || fact.schema_version != 1
            || fact.action_id != permit.commit().action_id
            || fact.dispatch_id != permit.dispatch_id()
            || fact.request_digest != permit.transport_digest()
        {
            return Err(BrokerJournalError);
        }
        *native = Some(fact);
        Ok(())
    }
}

impl OllamaChatObservationPort for GenerationWriter {
    fn persist<'a>(
        &'a self,
        observation: &'a OllamaChatObservation,
        _outcome: &'a OllamaOutcome,
    ) -> BoxFuture<'a, Result<(), OllamaChatError>> {
        Box::pin(async move {
            self.retain_observation(ManagedGenerationObservation {
                schema_version: 1,
                action_id: observation.action_id,
                dispatch_id: observation.dispatch_id,
                request_digest: observation.request_digest,
                response_digest: observation.response_digest,
                outcome_digest: observation.outcome_digest,
                observed_at_ms: observation.observed_at_ms,
            })
            .map_err(|_| OllamaChatError::Unavailable)
        })
    }
}

#[cfg(test)]
struct GenerationExecutor<'a> {
    store: &'a UnleashStore,
    writer: &'a GenerationWriter,
    request_digest: Sha256Digest,
    exchange: Mutex<Option<GenerationExchange>>,
}

#[cfg(test)]
impl ActionExecutorPort for GenerationExecutor<'_> {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        resolved_secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            let permit_unavailable = || ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id,
                reason: OLLAMA_CHAT_PERMIT_UNAVAILABLE.into(),
            };
            if !resolved_secrets.is_empty()
                || decision.action_id != intent.action_id
                || decision.evaluation_id != self.writer.original.evaluation().evaluation_id
            {
                return Err(ActionExecutionFailure::ConfirmedFailureNoEffect {
                    dispatch_id,
                    reason: "ollama_chat_binding_rejected".into(),
                });
            }
            let exchange = self
                .exchange
                .lock()
                .map_err(|_| permit_unavailable())?
                .take()
                .ok_or_else(permit_unavailable)?;
            let permit = self
                .writer
                .claim_dispatch(
                    self.store,
                    intent.action_id,
                    dispatch_id,
                    self.request_digest,
                )
                .map_err(|_| permit_unavailable())?;
            let fact = exchange(&permit).await?;
            let result = ActionExecutionResult {
                dispatch_id,
                provider_request_id: None,
                output_digest: fact.outcome_digest,
                observed_at_ms: fact.observed_at_ms,
            };
            self.writer.retain_observation(fact).map_err(|_| {
                ActionExecutionFailure::OutcomeUnknown {
                    dispatch_id,
                    reason: OLLAMA_CHAT_OUTCOME_UNKNOWN.into(),
                }
            })?;
            Ok(result)
        })
    }
}

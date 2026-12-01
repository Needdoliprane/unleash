//! Continue a staged generation probe under the existing broker and Store authority.
//! REQ-MODEL-015 : un placement managé s'exécute sur son processus possédé ; un placement
//! distant approuvé s'exécute sur le transport de son dialecte, jamais sur un autre.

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
use unleash_domain::{ActionId, ActionState, AuthorizationEvaluationId, Revision, Sha256Digest};
use unleash_model_router::{
    connect_transport::OwnedLoopbackPeer,
    ollama::OllamaOutcome,
    ollama_transport::{
        FrozenOllamaChatRequest, OllamaChatError, OllamaChatLimits, OllamaChatObservation,
        OllamaChatObservationPort, execute_managed,
    },
    probe_transport::{
        AdmittedProbe, FrozenProbeRequest, ProbeDispatchPermit, ProbeLimits, ProbeObservation,
        ProbeObservationPort, ProbeTransportError, execute_remote_probe,
    },
    transport::{BrokerDispatch, ProfileRef, TransportError},
};
use unleash_platform::{KeyringPort, UnavailableOsKeyring};
use unleash_protocol::provider_probe::{
    REMOTE_PROBE_OUTCOME_UNKNOWN, REMOTE_PROBE_PERMIT_UNAVAILABLE,
};
use unleash_protocol::{CommandEnvelope, EventCursor, canonical_sha256};
use unleash_store::{
    AdmissionCommit, BrokerEvaluation, BrokerIntent, BrokerPhase, BrokerPhaseRequest,
    CallerAuthority, GuardPolicyMode, GuardTransport, ManagedGenerationAdmission,
    ManagedGenerationAuthorizing, ManagedGenerationDispatchPermit, ManagedGenerationObservation,
    PROVIDER_PROBE_VERB, PolicyIsolationMode, RemoteGenerationAdmission,
    RemoteGenerationPreDispatchRefusalReason, StoreError, UnleashStore,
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
    #[error(transparent)]
    Probe(#[from] ProbeTransportError),
    #[error("generation action {action_id} awaits approval (evaluation {evaluation_id})")]
    ApprovalRequired {
        action_id: ActionId,
        evaluation_id: AuthorizationEvaluationId,
    },
}

/// Admission retenue par l'exécuteur, avec la méthode de placement de la sonde.
enum GenerationAdmission {
    Managed(ManagedGenerationAdmission),
    Remote(RemoteGenerationAdmission),
}

impl GenerationAdmission {
    fn commit(&self) -> &AdmissionCommit {
        match self {
            Self::Managed(admission) => admission.commit.as_ref(),
            Self::Remote(admission) => admission.commit.as_ref(),
        }
    }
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
    let remote = matches!(transport.route, GenerationRoute::Remote);
    let (admission, _) = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
        if remote {
            // REQ-MODEL-006 : la réservation de budget et la place sont engagées par le writer,
            // dans la même transaction, avant tout réseau.
            crate::execution_scheduler::schedule_remote_generation(&store, &command)
                .map(|(admitted, decision)| (admitted.map(GenerationAdmission::Remote), decision))
        } else {
            crate::execution_scheduler::schedule_managed_generation(
                &store, &command, &caller, evidence,
            )
            .map(|(admitted, decision)| (admitted.map(GenerationAdmission::Managed), decision))
        }
    })
    .await??;
    let Some(admission) = admission else {
        return Ok(());
    };
    publish_cursor(state, admission.commit().event_cursor).await;
    let remote_commit = match &admission {
        GenerationAdmission::Remote(remote) => Some(remote.commit.clone()),
        GenerationAdmission::Managed(_) => None,
    };
    let store = Arc::clone(&state.store);
    let reader_activity = activity.clone();
    let writer_result = tokio::task::spawn_blocking(move || {
        let _activity = reader_activity;
        let original = match &admission {
            GenerationAdmission::Managed(managed) => {
                store.read_managed_generation_authorizing(managed)?
            }
            GenerationAdmission::Remote(remote) => {
                store.read_remote_generation_authorizing(remote)?
            }
        };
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
    .await?;
    let writer = match writer_result {
        Ok(writer) => Arc::new(writer),
        Err(error) => {
            if let Some(commit) = remote_commit {
                dispose_remote_commit_pre_dispatch(
                    state,
                    &activity,
                    &commit,
                    RemoteGenerationPreDispatchRefusalReason::AdmissionInvalidated,
                )
                .await;
            }
            return Err(error.into());
        }
    };
    let outcome =
        authorize_and_execute(state, activity.clone(), Arc::clone(&writer), transport).await;
    if let Err(error) = &outcome
        && !matches!(error, GenerationDecisionError::ApprovalRequired { .. })
    {
        dispose_remote_writer_pre_dispatch(state, &activity, &writer, error).await;
    }
    outcome
}

async fn dispose_remote_commit_pre_dispatch(
    state: &Arc<DaemonRuntimeState>,
    activity: &GenerationActivity,
    commit: &AdmissionCommit,
    reason: RemoteGenerationPreDispatchRefusalReason,
) {
    let store = Arc::clone(&state.store);
    let writer_activity = activity.clone();
    let commit = commit.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
        store.dispose_remote_generation_admission_without_dispatch(&commit, reason)
    })
    .await;
    match result {
        Ok(Ok(cursor)) => publish_cursor(state, cursor).await,
        Ok(Err(error)) => tracing::warn!(
            code = %error.error_code(),
            reason = ?error.reason_code(),
            "Libération pré-dispatch d'une admission distante refusée",
        ),
        Err(_) => tracing::warn!("Issue de la libération pré-dispatch distante indéterminée"),
    }
}

async fn dispose_remote_writer_pre_dispatch(
    state: &Arc<DaemonRuntimeState>,
    activity: &GenerationActivity,
    writer: &Arc<GenerationWriter>,
    error: &GenerationDecisionError,
) {
    if !matches!(writer.admission, GenerationAdmission::Remote(_)) {
        return;
    }
    let (dispatch_committed, authorized) = writer.pre_dispatch_state();
    // Barrière stricte : dès qu'un marqueur de dispatch est durable, OutcomeUnknown prévaut.
    if dispatch_committed {
        return;
    }
    let reason = if !authorized {
        RemoteGenerationPreDispatchRefusalReason::AuthorizationRefused
    } else if matches!(error, GenerationDecisionError::Probe(_)) {
        RemoteGenerationPreDispatchRefusalReason::PreparationRefused
    } else {
        RemoteGenerationPreDispatchRefusalReason::DispatchRefused
    };
    let store = Arc::clone(&state.store);
    let writer_activity = activity.clone();
    let writer = Arc::clone(writer);
    let result = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
        let GenerationAdmission::Remote(remote) = &writer.admission else {
            return Ok(None);
        };
        let refusal = remote.bind_pre_dispatch_refusal(reason)?;
        store
            .commit_remote_generation_pre_dispatch_refusal(remote, &refusal)
            .map(Some)
    })
    .await;
    match result {
        Ok(Ok(Some(cursor))) => publish_cursor(state, cursor).await,
        Ok(Ok(None)) => {}
        Ok(Err(dispose_error)) => tracing::warn!(
            code = %dispose_error.error_code(),
            reason = ?dispose_error.reason_code(),
            "Libération pré-dispatch d'une sonde distante refusée",
        ),
        Err(_) => tracing::warn!("Issue de la libération pré-dispatch distante indéterminée"),
    }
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
        AuthorizationOutcome::Authorized(decision) => {
            writer.mark_authorized();
            decision
        }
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
    // Pour une sonde managée, un échec générique laisse l'admission tenue pour réconciliation ;
    // pour une sonde distante, tout échec avant marqueur de dispatch est libéré par le writer.
    let secrets = secrets_for(state, &transport);
    let dispatch = BrokerDispatch {
        broker: &broker,
        action: decision.action_id,
        decision: &decision.decision_ref,
        fence,
        authority: &authority,
        clock: Arc::clone(&store.config().clock),
        secrets: &secrets,
    };
    execute_route(state, store, &writer, transport, &decision, dispatch).await
}

/// Exécute l'action autorisée par le transport de sa méthode de placement, derrière le courtier.
async fn execute_route(
    state: &Arc<DaemonRuntimeState>,
    store: &UnleashStore,
    writer: &Arc<GenerationWriter>,
    transport: GenerationTransport,
    decision: &AuthorizationDecision,
    dispatch: BrokerDispatch<'_>,
) -> Result<(), GenerationDecisionError> {
    let journal: &GenerationWriter = writer;
    match transport.route {
        GenerationRoute::Remote => {
            execute_remote_probe(
                remote_request(journal)?,
                dispatch,
                journal,
                claim_remote_permit(state, writer),
                &state.provider_transport.tls_roots,
            )
            .await?
            .receipt?;
        }
        #[cfg(test)]
        GenerationRoute::Fixture(exchange) => {
            let request = prepare_native_generation(
                journal.managed().ok_or(OllamaChatError::InvalidRequest)?,
                decision,
                transport.peer.ok_or(OllamaChatError::InvalidRequest)?,
            )?;
            let executor = GenerationExecutor {
                store,
                writer: journal,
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
        GenerationRoute::Native => {
            let request = prepare_native_generation(
                journal.managed().ok_or(OllamaChatError::InvalidRequest)?,
                decision,
                transport.peer.ok_or(OllamaChatError::InvalidRequest)?,
            )?;
            execute_managed(request, dispatch, journal, |claim| {
                journal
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
    }
    Ok(())
}

/// Coffre des secrets du courtier : interdit à une génération managée (sans secret) ; le coffre
/// qualifié du daemon pour une sonde distante, résolu au seul dispatch autorisé (REQ-SEC-003).
fn secrets_for(
    state: &DaemonRuntimeState,
    transport: &GenerationTransport,
) -> PlatformKeyringSecretStore<dyn KeyringPort> {
    let keyring: Arc<dyn KeyringPort> = if matches!(transport.route, GenerationRoute::Remote) {
        Arc::clone(&state.provider_transport.keyring)
    } else {
        Arc::new(UnavailableOsKeyring::new(
            "Secrets interdits pour la génération managée",
        ))
    };
    PlatformKeyringSecretStore::new(keyring)
}

/// Fige la requête native d'une sonde distante et exige celle que le writer a liée à l'admission.
fn remote_request(
    writer: &GenerationWriter,
) -> Result<FrozenProbeRequest, GenerationDecisionError> {
    let GenerationAdmission::Remote(remote) = &writer.admission else {
        return Err(ProbeTransportError::InvalidRequest.into());
    };
    let inputs = &remote.inputs;
    let transport = &inputs.transport;
    let placement = &inputs.transport_placement;
    let preparation = &inputs.probe.context.preparation;
    let profile = ProfileRef::new(
        &preparation.requested_profile_id,
        preparation.requested_profile_version,
        transport.profile_digest,
    )
    .map_err(|_| ProbeTransportError::InvalidRequest)?;
    let request = FrozenProbeRequest::from_admitted_body(AdmittedProbe {
        placement,
        dialect: transport.dialect,
        host: &placement.host,
        provider: &inputs.probe.context.profile.provider_id,
        model: &preparation.resolved_model_id,
        profile,
        limits: ProbeLimits {
            connect_ms: transport.connect_ms,
            total_ms: transport.total_ms,
        },
        body: inputs.body.clone(),
        secret_ref: transport.secret_ref.clone(),
    })
    .map_err(|error| match error {
        TransportError::Digest => ProbeTransportError::Digest,
        _ => ProbeTransportError::InvalidRequest,
    })?;
    if request.payload_digest() != transport.request_digest {
        return Err(ProbeTransportError::InvalidRequest.into());
    }
    Ok(request)
}

/// Prend le permis exact du Store immédiatement avant tout échange distant.
fn claim_remote_permit(
    state: &Arc<DaemonRuntimeState>,
    writer: &Arc<GenerationWriter>,
) -> impl FnOnce(ProbeDispatchPermit) -> Result<(), ProbeTransportError> + Send + 'static {
    let writer = Arc::clone(writer);
    let store = Arc::clone(&state.store);
    move |permit: ProbeDispatchPermit| {
        writer
            .claim_dispatch(
                &store,
                permit.action_id,
                permit.dispatch_id,
                permit.request_digest,
            )
            .map(|_| ())
            .map_err(|_| ProbeTransportError::StagingUnavailable)
    }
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
    // The Store bound these resources to the exact profile and its verified placement.
    let [
        NormalizedResourceRef::ModelTarget { .. },
        NormalizedResourceRef::NetworkEndpoint { host, .. },
    ] = intent.resource_refs.as_slice()
    else {
        return Err(StoreError::EvidenceUnavailable(
            "destination de génération absente du placement vérifié".into(),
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
            // Une sonde managée ne porte aucun secret ; une sonde distante porte la seule
            // référence opaque de son profil, résolue par le courtier après autorisation.
            allowed_secret_refs: Some(
                intent
                    .secret_refs
                    .iter()
                    .map(|secret| secret.as_opaque_str().to_owned())
                    .collect(),
            ),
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
    let closed_reason = matches!(
        (receipt.state, reason.as_str()),
        (
            ActionState::OutcomeUnknown,
            OLLAMA_CHAT_OUTCOME_UNKNOWN | REMOTE_PROBE_OUTCOME_UNKNOWN
        ) | (
            ActionState::ObservedFailure,
            OLLAMA_CHAT_PERMIT_UNAVAILABLE | REMOTE_PROBE_PERMIT_UNAVAILABLE
        )
    ) && receipt.output_digest.is_none()
        && receipt.remote_audit_ref.is_none()
        && !receipt.remote_audit_unavailable;
    if !closed_reason {
        return Err(BrokerJournalError);
    }

    // REQ-MODEL-015: validate the receipt through the shared projection, then restore
    // the closed reason of the executor. The append checks the permit's local claim.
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
    admission: GenerationAdmission,
    progress: Mutex<GenerationProgress>,
}

#[derive(Default)]
struct GenerationProgress {
    decision_revision: Option<Revision>,
    authorized: bool,
    dispatch: Option<GenerationDispatch>,
}

enum GenerationDispatch {
    Committed(Arc<ManagedGenerationDispatchPermit>),
    Claimed {
        permit: Arc<ManagedGenerationDispatchPermit>,
        native: Option<Box<ManagedGenerationObservation>>,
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
        let unknown_reason = matches!(
            reason,
            Some(OLLAMA_CHAT_OUTCOME_UNKNOWN | REMOTE_PROBE_OUTCOME_UNKNOWN)
        );
        let refused_reason = matches!(
            reason,
            Some(OLLAMA_CHAT_PERMIT_UNAVAILABLE | REMOTE_PROBE_PERMIT_UNAVAILABLE)
        );
        match (self, state) {
            (
                Self::Claimed {
                    permit,
                    native: Some(fact),
                },
                ActionState::ObservedSuccess,
            ) if reason.is_none() => Ok((permit, Some(fact.as_ref()))),
            // An unclaimed marker alone is insufficient. The Store also requires its
            // permit to carry the local refusal recorded by the exact expired claim.
            (Self::Claimed { permit, .. }, ActionState::OutcomeUnknown) if unknown_reason => {
                Ok((permit, None))
            }
            (Self::Committed(permit), ActionState::ObservedFailure) if refused_reason => {
                Ok((permit, None))
            }
            _ => Err(BrokerJournalError),
        }
    }
}

impl GenerationWriter {
    fn mark_authorized(&self) {
        if let Ok(mut progress) = self.progress.lock() {
            progress.authorized = true;
        }
    }

    fn pre_dispatch_state(&self) -> (bool, bool) {
        self.progress.lock().map_or((true, false), |progress| {
            (progress.dispatch.is_some(), progress.authorized)
        })
    }

    fn managed(&self) -> Option<&ManagedGenerationAdmission> {
        match &self.admission {
            GenerationAdmission::Managed(admission) => Some(admission),
            GenerationAdmission::Remote(_) => None,
        }
    }

    /// Empreinte de la requête native que le marqueur de dispatch doit porter.
    fn transport_digest(&self) -> Result<Sha256Digest, BrokerJournalError> {
        match &self.admission {
            GenerationAdmission::Managed(admission) => admission
                .inputs
                .managed_transport
                .as_ref()
                .map(|transport| transport.request_digest)
                .ok_or(BrokerJournalError),
            GenerationAdmission::Remote(admission) => Ok(admission.inputs.transport.request_digest),
        }
    }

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
                let digest = self.transport_digest()?;
                store
                    .commit_managed_generation_dispatch(
                        self.admission.commit(),
                        request(phase, revision),
                        digest,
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
        dispatch_id: unleash_domain::DispatchId,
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
        *native = Some(Box::new(fact));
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
                usage: None,
                observed_at_ms: observation.observed_at_ms,
            })
            .map_err(|_| OllamaChatError::Unavailable)
        })
    }
}

impl ProbeObservationPort for GenerationWriter {
    fn persist<'a>(
        &'a self,
        observation: &'a ProbeObservation,
    ) -> BoxFuture<'a, Result<(), ProbeTransportError>> {
        Box::pin(async move {
            self.retain_observation(ManagedGenerationObservation {
                schema_version: 1,
                action_id: observation.action_id,
                dispatch_id: observation.dispatch_id,
                request_digest: observation.request_digest,
                response_digest: observation.response_digest,
                outcome_digest: observation.outcome_digest,
                usage: observation.usage,
                observed_at_ms: observation.observed_at_ms,
            })
            .map_err(|_| ProbeTransportError::StagingUnavailable)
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
        dispatch_id: unleash_domain::DispatchId,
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

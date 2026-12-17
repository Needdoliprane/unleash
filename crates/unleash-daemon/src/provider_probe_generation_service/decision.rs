// SPDX-License-Identifier: Apache-2.0
//! Continue a staged generation probe under the existing broker and Store authority.
//! REQ-MODEL-015 : un placement managé s'exécute sur son processus possédé ; un placement
//! distant approuvé s'exécute sur le transport de son dialecte, jamais sur un autre.

#[cfg(test)]
use super::GenerationExchange;
use super::{GenerationActivity, GenerationRoute, GenerationTransport};
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use unleash_action_broker::journal::PendingAuthorization;
use unleash_action_broker::{
    ActionBrokerError, ActionIntent, AuthorityLayer, AuthorizationDecision,
    AuthorizationEvaluation, AuthorizationOutcome, BoxFuture, BrokerJournalEntry,
    BrokerJournalError, BrokerJournalPort, EffectiveAuthority, EffectsClass, HostIsolationProbe,
    IsolationMode, NormalizedResourceRef, ObservationCause, PlatformKeyringSecretStore, ScopeKind,
    compute_effective_authority,
};
#[cfg(test)]
use unleash_action_broker::{
    ActionExecutionFailure, ActionExecutionResult, ActionExecutorPort, ResolvedSecret,
};
use unleash_domain::{ActionId, ActionState, Revision, Sha256Digest};
use unleash_model_router::{
    connect_transport::OwnedLoopbackPeer,
    ollama::{OllamaDurationUnit, OllamaNativeDurations, OllamaOutcome},
    ollama_transport::{
        FrozenOllamaChatRequest, OllamaChatError, OllamaChatLimits, OllamaChatObservation,
        OllamaChatObservationPort, execute_managed,
    },
    probe_transport::{
        AdmittedProbe, FrozenProbeRequest, ProbeDispatchPermit, ProbeLimits, ProbeObservation,
        ProbeObservationPort, ProbeTransportError, execute_remote_probe_with_retry,
    },
    transport::{BrokerDispatch, ProfileRef, TransportError},
};
use unleash_platform::{KeyringPort, UnavailableOsKeyring};
use unleash_protocol::provider_probe::{
    ProbeDurationUnit, ProbeNativeDurations, ProbeTerminalKind, ProbeUsage,
    REMOTE_PROBE_OUTCOME_UNKNOWN, REMOTE_PROBE_PERMIT_UNAVAILABLE,
    REMOTE_PROBE_RATE_LIMITED_UNMAPPED, is_remote_probe_terminal_failure_reason,
};
use unleash_protocol::{CommandEnvelope, EventCursor, canonical_sha256};
use unleash_store::{
    AdmissionCommit, BrokerEvaluation, BrokerIntent, BrokerPhase, BrokerPhaseRequest,
    CallerAuthority, GuardConfigRecord, ManagedGenerationAdmission, ManagedGenerationAuthorizing,
    ManagedGenerationDispatchPermit, ManagedGenerationObservation, PROVIDER_PROBE_VERB,
    PolicyIsolationMode, RemoteGenerationAdmission, RemoteGenerationPreDispatchRefusalReason,
    StoreError, UnleashStore,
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
}

/// Admission retenue par l'exécuteur, avec la méthode de placement de la sonde.
enum GenerationAdmission {
    Managed(ManagedGenerationAdmission),
    UserManagedLocal(ManagedGenerationAdmission),
    Remote(RemoteGenerationAdmission),
}

impl GenerationAdmission {
    fn commit(&self) -> &AdmissionCommit {
        match self {
            Self::Managed(admission) | Self::UserManagedLocal(admission) => {
                admission.commit.as_ref()
            }
            Self::Remote(admission) => admission.commit.as_ref(),
        }
    }
}

pub(super) async fn wait_for_admission_wakeup(
    state: &Arc<DaemonRuntimeState>,
    draining: &mut tokio::sync::watch::Receiver<bool>,
    changes: &mut crate::subscriptions::InternalEventSubscription,
    deadline: tokio::time::Instant,
) -> bool {
    tokio::select! {
        biased;
        _ = draining.changed() => false,
        () = tokio::time::sleep_until(deadline) => true,
        notification = changes.changed() => {
            if notification.is_err() {
                if *state.drain_started_tx.borrow() {
                    return false;
                }
                *changes = state.subscriptions.observe_internal();
            }
            true
        }
    }
}

async fn check_queued_probe_waiting_budget(
    state: &Arc<DaemonRuntimeState>,
    probe_id: unleash_domain::ProviderProbeId,
    last_failure_reason: &mut &'static str,
) -> Result<bool, GenerationDecisionError> {
    let store = Arc::clone(&state.store);
    let (still_queued, missing_budget) = tokio::task::spawn_blocking(move || {
        let missing = matches!(store.provider_probe_budget_proposal(probe_id), Ok(None));
        let queued_row = store.read_snapshot(move |conn, _| {
            let state: Option<String> = conn
                .query_row(
                    "SELECT state FROM provider_probes WHERE probe_id=?1",
                    [probe_id.to_string()],
                    |r| r.get(0),
                )
                .ok();
            Ok(state.as_deref() == Some("queued"))
        })?;
        Ok::<_, StoreError>((queued_row, missing))
    })
    .await??;
    if !still_queued {
        return Ok(false);
    }
    if missing_budget {
        *last_failure_reason = "provider_probe_budget_missing";
        let store = Arc::clone(&state.store);
        if let Ok(Ok(Some(cursor))) = tokio::task::spawn_blocking(move || {
            store.mark_queued_probe_waiting_budget(probe_id, "provider_probe_budget_missing")
        })
        .await
        {
            publish_cursor(state, cursor).await;
        }
    }
    Ok(true)
}

pub(super) async fn compute_probe_remaining_ms(
    state: &Arc<DaemonRuntimeState>,
    probe_id: unleash_domain::ProviderProbeId,
) -> Result<u64, GenerationDecisionError> {
    let store = Arc::clone(&state.store);
    let ms = tokio::task::spawn_blocking(move || {
        let now = store.config().clock.now_ms().as_i64();
        let deadline = store
            .inspect_provider_probe(probe_id)?
            .map_or(now + 60_000, |p| p.context.deadline.as_i64());
        Ok::<_, StoreError>(
            deadline
                .saturating_sub(now)
                .max(0)
                .try_into()
                .unwrap_or(60_000_u64),
        )
    })
    .await??;
    Ok(ms)
}

pub(super) async fn fail_queued_probe_on_timeout_or_drain(
    state: &Arc<DaemonRuntimeState>,
    probe_id: unleash_domain::ProviderProbeId,
    reason: &'static str,
    activity: &GenerationActivity,
) {
    let store = Arc::clone(&state.store);
    let guard = activity.broker_activity.clone();
    if let Ok(Ok(Some(cursor))) = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        store.fail_queued_probe_without_admission(probe_id, reason)
    })
    .await
    {
        publish_cursor(state, cursor).await;
    }
}

pub(super) async fn wait_for_retry_backoff_or_drain(
    draining: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    tokio::select! {
        biased;
        _ = draining.changed() => false,
        () = tokio::time::sleep(std::time::Duration::from_millis(5)) => true,
    }
}

async fn mark_probe_budget_exhausted_and_wait(
    state: &Arc<DaemonRuntimeState>,
    probe_id: unleash_domain::ProviderProbeId,
    draining: &mut tokio::sync::watch::Receiver<bool>,
    changes: &mut crate::subscriptions::InternalEventSubscription,
    deadline: tokio::time::Instant,
) -> bool {
    let store = Arc::clone(&state.store);
    if let Ok(Ok(Some(cursor))) = tokio::task::spawn_blocking(move || {
        store.mark_queued_probe_waiting_budget(probe_id, "provider_probe_budget_exhausted")
    })
    .await
    {
        publish_cursor(state, cursor).await;
    }
    wait_for_admission_wakeup(state, draining, changes, deadline).await
}

pub(super) async fn compute_wait_deadline(
    state: &Arc<DaemonRuntimeState>,
    probe_id: unleash_domain::ProviderProbeId,
    activity: &GenerationActivity,
) -> Result<Option<tokio::time::Instant>, GenerationDecisionError> {
    let remaining_ms = compute_probe_remaining_ms(state, probe_id).await?;
    if remaining_ms == 0 {
        fail_queued_probe_on_timeout_or_drain(
            state,
            probe_id,
            "provider_probe_queue_deadline_expired",
            activity,
        )
        .await;
        return Ok(None);
    }
    Ok(Some(
        tokio::time::Instant::now() + std::time::Duration::from_millis(remaining_ms),
    ))
}

#[cfg(test)]
pub(super) async fn try_acquire_remote_admission_waiting_if_needed(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
) -> Result<bool, GenerationDecisionError> {
    Ok(
        acquire_remote_admission_waiting_if_needed(state, command, caller, activity)
            .await?
            .is_some(),
    )
}

async fn acquire_remote_admission_waiting_if_needed(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
) -> Result<Option<GenerationAdmission>, GenerationDecisionError> {
    let mut changes = state.subscriptions.observe_internal();
    let mut draining = state.drain_started_tx.subscribe();
    let probe_id = unleash_domain::ProviderProbeId::from_uuid(command.aggregate_id);
    let mut consecutive_conflicts = 0_u8;
    let Some(deadline) = compute_wait_deadline(state, probe_id, activity).await? else {
        return Ok(None);
    };
    let mut last_failure_reason: &'static str = "provider_probe_queue_deadline_expired";
    loop {
        if *state.drain_started_tx.borrow() || tokio::time::Instant::now() >= deadline {
            fail_queued_probe_on_timeout_or_drain(state, probe_id, last_failure_reason, activity)
                .await;
            return Ok(None);
        }
        let store = Arc::clone(&state.store);
        let cmd = command.clone();
        let actor = caller.clone();
        let guard = activity.broker_activity.clone();
        let step = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _ = store.decide_remote_provider_generation_placement(&cmd, &actor)?;
            crate::execution_scheduler::schedule_remote_generation(&store, &cmd)
        })
        .await?;
        match step {
            Ok((Some(admitted), _)) => return Ok(Some(GenerationAdmission::Remote(admitted))),
            Ok((None, _decision)) => {
                consecutive_conflicts = 0;
                if !check_queued_probe_waiting_budget(state, probe_id, &mut last_failure_reason)
                    .await?
                    || !wait_for_admission_wakeup(state, &mut draining, &mut changes, deadline)
                        .await
                {
                    return Ok(None);
                }
            }
            Err(StoreError::BudgetExhausted { .. }) => {
                consecutive_conflicts = 0;
                last_failure_reason = "provider_probe_budget_exhausted";
                if !mark_probe_budget_exhausted_and_wait(
                    state,
                    probe_id,
                    &mut draining,
                    &mut changes,
                    deadline,
                )
                .await
                {
                    return Ok(None);
                }
            }
            Err(StoreError::CapacityBlocked(_)) => {
                consecutive_conflicts = 0;
                if !wait_for_admission_wakeup(state, &mut draining, &mut changes, deadline).await {
                    return Ok(None);
                }
            }
            Err(StoreError::RevisionConflict { .. }) => {
                consecutive_conflicts = consecutive_conflicts.saturating_add(1);
                if consecutive_conflicts <= 4 {
                    tokio::task::yield_now().await;
                } else if !wait_for_retry_backoff_or_drain(&mut draining).await {
                    return Ok(None);
                }
            }
            Err(
                StoreError::StorageBusy(_)
                | StoreError::Backpressure { .. }
                | StoreError::ReadTimeout { .. },
            ) => {
                if !wait_for_retry_backoff_or_drain(&mut draining).await {
                    return Ok(None);
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
}

#[derive(Clone, Copy)]
enum AdmissionRouteKind {
    Remote,
    UserManagedLocal,
    Managed,
}

impl From<&GenerationRoute> for AdmissionRouteKind {
    fn from(route: &GenerationRoute) -> Self {
        match route {
            GenerationRoute::Remote => Self::Remote,
            GenerationRoute::UserManagedLocal => Self::UserManagedLocal,
            GenerationRoute::Native => Self::Managed,
            #[cfg(test)]
            GenerationRoute::Fixture(_) | GenerationRoute::NativeStream(_) => Self::Managed,
        }
    }
}

async fn admit_staged_generation(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
    evidence: Uuid,
    route: AdmissionRouteKind,
) -> Result<Option<GenerationAdmission>, GenerationDecisionError> {
    match route {
        AdmissionRouteKind::Remote => {
            // REQ-MODEL-006 : la réservation de budget et la place sont engagées par le writer,
            // dans la même transaction, avant tout réseau.
            acquire_remote_admission_waiting_if_needed(state, command, caller, activity).await
        }
        AdmissionRouteKind::UserManagedLocal => {
            super::local_ollama::wait_and_admit_local_ollama(state, command, caller, activity)
                .await
                .map(|admitted| admitted.map(GenerationAdmission::UserManagedLocal))
        }
        AdmissionRouteKind::Managed => {
            let store = Arc::clone(&state.store);
            let writer_activity = activity.clone();
            let command = command.clone();
            let caller = caller.clone();
            tokio::task::spawn_blocking(move || {
                let _activity = writer_activity;
                crate::execution_scheduler::schedule_managed_generation(
                    &store, &command, &caller, evidence,
                )
                .map(|(admitted, _)| admitted.map(GenerationAdmission::Managed))
            })
            .await?
            .map_err(Into::into)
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
    let route_kind = AdmissionRouteKind::from(&transport.route);
    let Some(admission) =
        admit_staged_generation(state, command, caller, &activity, evidence, route_kind).await?
    else {
        return Ok(());
    };
    publish_cursor(state, admission.commit().event_cursor).await;
    let pre_dispatch_commit = match &admission {
        GenerationAdmission::Remote(remote) => Some((true, remote.commit.clone())),
        GenerationAdmission::UserManagedLocal(local) => Some((false, local.commit.clone())),
        GenerationAdmission::Managed(_) => None,
    };
    let store = Arc::clone(&state.store);
    let reader_activity = activity.clone();
    let writer_result = tokio::task::spawn_blocking(move || {
        let _activity = reader_activity;
        let original = match &admission {
            GenerationAdmission::Managed(managed)
            | GenerationAdmission::UserManagedLocal(managed) => {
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
            if let Some((is_remote, commit)) = pre_dispatch_commit {
                let reason = RemoteGenerationPreDispatchRefusalReason::AdmissionInvalidated;
                if is_remote {
                    dispose_remote_commit_pre_dispatch(state, &activity, &commit, reason).await;
                } else {
                    super::local_ollama::dispose_local_commit_pre_dispatch(
                        state, &activity, &commit, reason,
                    )
                    .await;
                }
            }
            return Err(error.into());
        }
    };
    let outcome =
        authorize_and_execute(state, activity.clone(), Arc::clone(&writer), transport).await;
    if let Err(error) = &outcome {
        dispose_writer_pre_dispatch(state, &activity, &writer, error).await;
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

async fn dispose_writer_pre_dispatch(
    state: &Arc<DaemonRuntimeState>,
    activity: &GenerationActivity,
    writer: &Arc<GenerationWriter>,
    error: &GenerationDecisionError,
) {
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
    match &writer.admission {
        GenerationAdmission::Managed(_) => {}
        GenerationAdmission::UserManagedLocal(local) => {
            super::local_ollama::dispose_local_commit_pre_dispatch(
                state,
                activity,
                &local.commit,
                reason,
            )
            .await;
        }
        GenerationAdmission::Remote(_) => {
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
                Err(_) => {
                    tracing::warn!("Issue de la libération pré-dispatch distante indéterminée");
                }
            }
        }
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
    let (isolation_mode, policy_digest, guard_config) = generation_policy_snapshot(original);
    let authority = effective_authority(original, &intent, isolation_mode)?;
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
    let broker = crate::guard_runtime::build_action_broker_for_executor(
        crate::guard_runtime::ExecutorBrokerSpec {
            state,
            project_id: intent.project_id,
            policy_revision: intent.policy_revision,
            scope_revision: intent.scope_revision,
            policy_digest,
            isolation_mode,
            fence,
            guard_config,
            isolation_probe: Arc::new(HostIsolationProbe),
            journal,
            canaries_to_redact: Vec::new(),
            allow_async_approval: false,
        },
    )
    .await?;
    let decision = match broker.authorize_action(intent, &authority).await? {
        AuthorizationOutcome::Authorized(decision) => {
            writer.mark_authorized();
            decision
        }
        AuthorizationOutcome::ApprovalRequired { .. } => {
            return Err(ActionBrokerError::GuardApprovalUnsupported {
                reason: "La génération de sonde ne prend pas en charge l'approbation asynchrone"
                    .into(),
            }
            .into());
        }
    };
    // Pour une sonde managée, un échec générique laisse l'admission tenue pour réconciliation ;
    // pour une sonde distante, tout échec avant marqueur de dispatch est libéré par le writer.
    let secrets = secrets_for(state, &transport, &writer);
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
            execute_remote_probe_with_retry(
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
        GenerationRoute::Native | GenerationRoute::UserManagedLocal => {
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
        #[cfg(test)]
        GenerationRoute::NativeStream(addr) => {
            let managed = journal.managed().ok_or(OllamaChatError::InvalidRequest)?;
            let request = prepare_native_generation(
                managed,
                decision,
                transport.peer.ok_or(OllamaChatError::InvalidRequest)?,
            )?;
            let executor = NativeStreamExecutor {
                store,
                writer: journal,
                request_digest: request.payload_digest(),
                addr,
                model: managed
                    .inputs
                    .probe
                    .context
                    .preparation
                    .resolved_model_id
                    .clone(),
                body: managed.inputs.body.clone(),
                observed_at_ms: store.config().clock.now_ms(),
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

/// Coffre des secrets du courtier : interdit à une génération managée (sans secret) ; le coffre
/// qualifié du daemon pour une sonde distante, résolu au seul dispatch autorisé (REQ-SEC-003).
fn secrets_for(
    state: &DaemonRuntimeState,
    transport: &GenerationTransport,
    writer: &GenerationWriter,
) -> PlatformKeyringSecretStore<dyn KeyringPort> {
    let requires_secret = matches!(transport.route, GenerationRoute::Remote)
        && matches!(
            &writer.admission,
            GenerationAdmission::Remote(remote) if remote.inputs.transport.secret_ref.is_some()
        );
    let keyring: Arc<dyn KeyringPort> = if requires_secret {
        Arc::clone(&state.provider_transport.keyring)
    } else {
        Arc::new(UnavailableOsKeyring::new(
            "Secrets interdits pour une génération sans référence secrète",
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
    let mut request = FrozenProbeRequest::from_admitted_body(AdmittedProbe {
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
    if let Some(ref header_name) = transport.custom_auth_header {
        request = request
            .with_custom_auth_header(header_name.clone())
            .map_err(|_| ProbeTransportError::InvalidRequest)?;
    } else if transport.use_bearer_auth {
        request = request.with_bearer_auth(true);
    }
    request = request.with_placement_class(transport.placement);
    if let Some(ref tls) = transport.tls {
        request = request.with_tls_config(tls.clone());
    }
    if !transport.extra_headers.is_empty() {
        request = request
            .with_extra_headers(transport.extra_headers.clone())
            .map_err(|_| ProbeTransportError::InvalidRequest)?;
    }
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

pub(super) async fn publish_cursor(state: &DaemonRuntimeState, cursor: EventCursor) {
    publish_committed_events_ordered(state, cursor.stream_id, cursor.sequence.as_u64(), 1, &[])
        .await;
}

fn generation_policy_snapshot(
    original: &ManagedGenerationAuthorizing,
) -> (IsolationMode, Sha256Digest, Option<&GuardConfigRecord>) {
    let policy = original.policy();
    let isolation_mode = match policy.effective_isolation_mode {
        PolicyIsolationMode::Standard => IsolationMode::Standard,
        PolicyIsolationMode::Strict => IsolationMode::Strict,
    };
    (
        isolation_mode,
        original.probe().context.security_policy_digest,
        policy.guard_config.as_ref(),
    )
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
            OLLAMA_CHAT_OUTCOME_UNKNOWN
                | REMOTE_PROBE_OUTCOME_UNKNOWN
                | REMOTE_PROBE_RATE_LIMITED_UNMAPPED
        ) | (
            ActionState::ObservedFailure,
            OLLAMA_CHAT_PERMIT_UNAVAILABLE | REMOTE_PROBE_PERMIT_UNAVAILABLE
        )
    ) || (receipt.state == ActionState::ObservedFailure
        && is_remote_probe_terminal_failure_reason(reason.as_str()));
    let closed_reason = closed_reason
        && receipt.output_digest.is_none()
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
            Some(
                OLLAMA_CHAT_OUTCOME_UNKNOWN
                    | REMOTE_PROBE_OUTCOME_UNKNOWN
                    | REMOTE_PROBE_RATE_LIMITED_UNMAPPED
            )
        );
        let refused_reason = matches!(
            reason,
            Some(OLLAMA_CHAT_PERMIT_UNAVAILABLE | REMOTE_PROBE_PERMIT_UNAVAILABLE)
        );
        let remote_http_refusal = reason.is_some_and(is_remote_probe_terminal_failure_reason);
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
            (Self::Claimed { permit, .. }, ActionState::ObservedFailure) if remote_http_refusal => {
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
            GenerationAdmission::Managed(admission)
            | GenerationAdmission::UserManagedLocal(admission) => Some(admission),
            GenerationAdmission::Remote(_) => None,
        }
    }

    /// Empreinte de la requête native que le marqueur de dispatch doit porter.
    fn transport_digest(&self) -> Result<Sha256Digest, BrokerJournalError> {
        match &self.admission {
            GenerationAdmission::Managed(admission)
            | GenerationAdmission::UserManagedLocal(admission) => admission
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

fn ollama_usage_to_probe_usage(usage: &unleash_model_router::Usage) -> Option<ProbeUsage> {
    if usage.input.is_none()
        && usage.output.is_none()
        && usage.cache.is_none()
        && usage.reasoning.is_none()
    {
        return None;
    }
    Some(ProbeUsage {
        input: usage.input,
        cached_input: usage.cache,
        cache_write: None,
        output: usage.output,
        reasoning: usage.reasoning,
    })
}

fn ollama_durations_to_probe_durations(
    durations: Option<OllamaNativeDurations>,
) -> Option<ProbeNativeDurations> {
    durations.map(|native| ProbeNativeDurations {
        unit: match native.unit {
            OllamaDurationUnit::Nanoseconds => ProbeDurationUnit::Nanoseconds,
        },
        total_duration: native.total_duration,
        load_duration: native.load_duration,
        prompt_eval_duration: native.prompt_eval_duration,
        eval_duration: native.eval_duration,
    })
}

impl OllamaChatObservationPort for GenerationWriter {
    fn persist<'a>(
        &'a self,
        observation: &'a OllamaChatObservation,
        outcome: &'a OllamaOutcome,
    ) -> BoxFuture<'a, Result<(), OllamaChatError>> {
        Box::pin(async move {
            let (terminal_kind, raw_usage, outcome_durations) = match outcome {
                OllamaOutcome::Completed {
                    usage, durations, ..
                } => (ProbeTerminalKind::Complete, usage, *durations),
                OllamaOutcome::Truncated { usage, durations } => {
                    (ProbeTerminalKind::Truncated, usage, *durations)
                }
                OllamaOutcome::InvalidSchema { usage, durations } => {
                    (ProbeTerminalKind::InvalidContract, usage, *durations)
                }
                OllamaOutcome::Failed { .. } => return Err(OllamaChatError::Unavailable),
            };
            let durations =
                ollama_durations_to_probe_durations(observation.durations.or(outcome_durations));
            let usage = ollama_usage_to_probe_usage(raw_usage);
            let reported_model = Some(
                self.original
                    .probe()
                    .context
                    .preparation
                    .resolved_model_id
                    .clone(),
            );
            self.retain_observation(ManagedGenerationObservation {
                schema_version: 1,
                action_id: observation.action_id,
                dispatch_id: observation.dispatch_id,
                request_digest: observation.request_digest,
                response_digest: observation.response_digest,
                outcome_digest: observation.outcome_digest,
                usage,
                durations,
                terminal_kind: Some(terminal_kind),
                reported_model,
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
                durations: None,
                terminal_kind: Some(observation.terminal_kind),
                reported_model: observation.reported_model.clone(),
                observed_at_ms: observation.observed_at_ms,
            })
            .map_err(|_| ProbeTransportError::StagingUnavailable)
        })
    }
}

#[cfg(test)]
struct NativeStreamExecutor<'a> {
    store: &'a UnleashStore,
    writer: &'a GenerationWriter,
    request_digest: Sha256Digest,
    addr: std::net::SocketAddr,
    model: String,
    body: Vec<u8>,
    observed_at_ms: unleash_domain::TimestampMs,
}

#[cfg(test)]
impl ActionExecutorPort for NativeStreamExecutor<'_> {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: unleash_domain::DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        resolved_secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use unleash_model_router::ollama::OllamaStream;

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
            let permit = self
                .writer
                .claim_dispatch(
                    self.store,
                    intent.action_id,
                    dispatch_id,
                    self.request_digest,
                )
                .map_err(|_| permit_unavailable())?;
            let unknown = || ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: OLLAMA_CHAT_OUTCOME_UNKNOWN.into(),
            };
            let mut stream = tokio::net::TcpStream::connect(self.addr)
                .await
                .map_err(|_| unknown())?;
            let head = format!(
                "POST /api/chat HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/x-ndjson\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                self.addr,
                self.body.len()
            );
            let mut wire = head.into_bytes();
            wire.extend_from_slice(&self.body);
            stream.write_all(&wire).await.map_err(|_| unknown())?;
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.map_err(|_| unknown())?;
            let split = raw
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .ok_or_else(unknown)?;
            let body_bytes = raw.get(split + 4..).ok_or_else(unknown)?;
            let mut decoder = OllamaStream::new(&self.model, std::collections::BTreeMap::new())
                .map_err(|_| unknown())?;
            decoder.push(body_bytes).map_err(|_| unknown())?;
            let outcome = decoder.finish().map_err(|_| unknown())?;
            let response_digest = Sha256Digest::from_bytes(body_bytes);
            let outcome_digest = canonical_sha256(&serde_json::json!({
                "schema": "unleash.ollama_chat_observation.v1",
                "action_id": intent.action_id,
                "dispatch_id": dispatch_id,
                "request_digest": permit.transport_digest(),
                "response_digest": response_digest,
                "outcome": outcome
            }))
            .map_err(|_| unknown())?;
            let observation = OllamaChatObservation {
                action_id: intent.action_id,
                dispatch_id,
                request_digest: permit.transport_digest(),
                response_digest,
                outcome_digest,
                durations: outcome.durations(),
                observed_at_ms: self.observed_at_ms,
            };
            OllamaChatObservationPort::persist(self.writer, &observation, &outcome)
                .await
                .map_err(|_| unknown())?;
            Ok(ActionExecutionResult {
                dispatch_id,
                provider_request_id: None,
                output_digest: outcome_digest,
                observed_at_ms: self.observed_at_ms,
            })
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

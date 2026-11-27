//! Prepare the broker intent and continue a verified placement for a managed generation probe.

use crate::auth::AuthenticatedSession;
use crate::broker_activity::BrokerActivityGuard;
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use crate::provider_service_evaluation::{ManagedProviderServiceHosts, ProviderServiceLaunchError};
use std::{net::SocketAddr, sync::Arc};
use tokio::sync::OwnedSemaphorePermit;
use unleash_action_broker::{
    ActionIntent, ActionProvenance, ActionSubject, AuthorizationDecision, AuthorizationEvaluation,
    BoxFuture, BrokerJournalEntry, EffectsClass, IsolationRequirements,
};
use unleash_domain::{AuthorizationEvaluationId, Fence, LineageFence, ReconcileStrategy, Revision};
use unleash_model_router::{
    connect_transport::OwnedLoopbackPeer,
    ollama_transport::{
        FrozenOllamaChatRequest, OllamaChatError, OllamaChatExecution, OllamaChatLimits,
    },
    transport::{BrokerDispatch, ProfileRef},
};
use unleash_platform::{OsProcessIdentity, TcpListenerObservation};
use unleash_protocol::{CommandEnvelope, EventCursor};
use unleash_store::{
    BrokerPhaseRequest, CallerAuthority, ManagedGenerationAdmission, PolicyIsolationMode,
    PreparedProviderProbe, StoreError, UnleashStore,
};

use decision::{
    GenerationActivity, GenerationDecisionError, GenerationPreparationError,
    GenerationTransportHandoff, continue_with_preparation, execute_native_generation,
};
#[cfg(test)]
use decision::{continue_after_placement, continue_staged_generation};

fn unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("intention native de génération indisponible".into())
}

pub(crate) fn authorizing(
    store: &UnleashStore,
    record: &PreparedProviderProbe,
    isolation: PolicyIsolationMode,
) -> Result<BrokerPhaseRequest, StoreError> {
    let context = &record.context;
    let intent = ActionIntent {
        action_id: context.action_id,
        subject: ActionSubject::new_control_plane(
            context.principal_id.clone(),
            format!("receipt:{}", context.command_receipt_id),
        )
        .map_err(|_| unavailable())?,
        project_id: context.project_id,
        verb: unleash_store::PROVIDER_PROBE_VERB.into(),
        resource_refs: serde_json::from_value(record.resource_refs()).map_err(|_| unavailable())?,
        payload_digest: record.payload_digest(),
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: context.scope_revision,
        policy_revision: context.policy_revision,
        lineage_fence: LineageFence::new(
            context.authority_generation,
            context.daemon_epoch,
            Fence::ZERO,
        ),
        action_deadline: context.deadline,
        isolation_requirements: match isolation {
            PolicyIsolationMode::Standard => IsolationRequirements::standard_unconfined(),
            PolicyIsolationMode::Strict => IsolationRequirements::strict_default(),
        },
        secret_refs: context.preparation.secret_refs.clone(),
        provenance: ActionProvenance::EngineInternal,
    };
    let entry = BrokerJournalEntry::Authorizing {
        evaluation: AuthorizationEvaluation {
            evaluation_id: AuthorizationEvaluationId::from_uuid(
                store.config().id_generator.new_uuid(),
            ),
            previous_evaluation_id: None,
        },
        intent,
    };
    let (evaluation, _, phase) =
        crate::broker_journal::project(&entry).map_err(|_| unavailable())?;
    Ok(BrokerPhaseRequest {
        authority_generation: context.authority_generation,
        expected_revision: Revision::INITIAL,
        evaluation,
        phase,
    })
}

fn stage_owned_placement_if_ready(
    store: &UnleashStore,
    services: &ManagedProviderServiceHosts,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<Option<(uuid::Uuid, TcpListenerObservation)>, ProviderServiceLaunchError> {
    let Some(probe) = store.read_waiting_managed_generation(command, caller)? else {
        return Ok(None);
    };
    let Some((document, observation)) = services.observe_probe_listener(store, &probe)? else {
        return Ok(None);
    };
    let evidence = store.stage_managed_provider_generation_placement(command, caller, document)?;
    Ok(Some((evidence, observation)))
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn adopt_placement_if_ready(
    store: &UnleashStore,
    services: &ManagedProviderServiceHosts,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<Option<uuid::Uuid>, ProviderServiceLaunchError> {
    let placed = stage_owned_placement_if_ready(store, services, command, caller)?;
    Ok(placed.map(|(evidence, _)| evidence))
}

pub(crate) fn start(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    command: &CommandEnvelope,
    mutation_permit: Arc<OwnedSemaphorePermit>,
) {
    let Ok(caller) = crate::provider_profile_service::caller_for(session, command) else {
        return;
    };
    let Some(activity) = state.broker_activity.admit() else {
        return;
    };
    let state = Arc::clone(state);
    let activity = Arc::new(activity);
    let command = command.clone();
    tokio::spawn(async move {
        let placement_state = Arc::clone(&state);
        let _ = run_start_job(
            &state,
            &command,
            &caller,
            &activity,
            move |store, command, caller| {
                let Some((evidence, observation)) = stage_owned_placement_if_ready(
                    store,
                    &placement_state.provider_service_hosts,
                    command,
                    caller,
                )?
                else {
                    return Ok(None);
                };
                let prepare =
                    move |admission: &ManagedGenerationAdmission,
                          decision: &AuthorizationDecision| {
                        prepare_native_generation(
                            admission,
                            decision,
                            observation.endpoint(),
                            observation.process_identity().clone(),
                        )
                    };
                Ok(Some(PlacedGeneration { evidence, prepare }))
            },
            execute_native_generation,
            mutation_permit,
        )
        .await;
    });
}

fn prepare_native_generation(
    admission: &ManagedGenerationAdmission,
    decision: &AuthorizationDecision,
    endpoint: SocketAddr,
    process: OsProcessIdentity,
) -> Result<FrozenOllamaChatRequest, GenerationPreparationError> {
    let invalid = || GenerationPreparationError::Indeterminate(OllamaChatError::InvalidRequest);
    let inputs = &admission.inputs;
    let probe = &inputs.probe;
    let body_digest = probe.payload_digest();
    if decision.action_id != probe.context.action_id || decision.payload_digest != body_digest {
        return Err(invalid());
    }
    let transport = inputs.managed_transport.ok_or_else(invalid)?;
    let preparation = &probe.context.preparation;
    let profile = ProfileRef::new(
        &preparation.requested_profile_id,
        preparation.requested_profile_version,
        transport.profile_digest,
    )
    .map_err(|_| invalid())?;
    let peer = OwnedLoopbackPeer::new(endpoint, process).map_err(|_| invalid())?;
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
    )
    .map_err(GenerationPreparationError::Indeterminate)?;
    if request.payload_digest() != transport.request_digest {
        return Err(invalid());
    }
    Ok(request)
}

struct PlacedGeneration<Prepare> {
    evidence: uuid::Uuid,
    prepare: Prepare,
}

async fn run_start_job<Prepared: Send, Prepare>(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &Arc<BrokerActivityGuard>,
    place: impl FnOnce(
        &UnleashStore,
        &CommandEnvelope,
        &CallerAuthority,
    ) -> Result<Option<PlacedGeneration<Prepare>>, ProviderServiceLaunchError>
    + Send
    + 'static,
    execute: impl for<'a> FnOnce(
        Prepared,
        &'a ManagedGenerationAdmission,
        BrokerDispatch<'a>,
        Arc<GenerationTransportHandoff>,
    ) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>>
    + Send,
    mutation_permit: Arc<OwnedSemaphorePermit>,
) -> Result<Option<OllamaChatExecution>, GenerationDecisionError>
where
    Prepare: FnOnce(
            &ManagedGenerationAdmission,
            &AuthorizationDecision,
        ) -> Result<Prepared, GenerationPreparationError>
        + Send
        + 'static,
{
    let activity =
        GenerationActivity::published(Arc::clone(state), Arc::clone(activity), mutation_permit);
    let Some(PlacedGeneration { evidence, prepare }) =
        prepare_and_place(state, command, caller, &activity, place).await?
    else {
        return Ok(None);
    };
    if *state.drain_started_tx.borrow() {
        return Ok(None);
    }
    continue_with_preparation(
        &state.store,
        command,
        caller,
        evidence,
        activity,
        prepare,
        execute,
    )
    .await
}

async fn prepare_and_place<T: Send + 'static>(
    state: &DaemonRuntimeState,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
    place: impl FnOnce(
        &UnleashStore,
        &CommandEnvelope,
        &CallerAuthority,
    ) -> Result<Option<T>, ProviderServiceLaunchError>
    + Send
    + 'static,
) -> Result<Option<T>, ProviderServiceLaunchError> {
    let store = Arc::clone(&state.store);
    let writer_guards = activity.writer_guards();
    let preparation_command = command.clone();
    let preparation_caller = caller.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _guards = writer_guards;
        store.commit_provider_generation_authorizing(
            &preparation_command,
            &preparation_caller,
            |record, isolation| authorizing(&store, record, isolation),
        )
    })
    .await;
    match result {
        Ok(Ok(commit)) => {
            if let Some(commit) = commit {
                publish_generation_cursor(state, commit.event_cursor).await;
            }
        }
        Ok(Err(error)) => {
            tracing::warn!(
                code=%error.error_code(), reason=?error.reason_code(),
                "Préparation du broker de génération en attente",
            );
            return Err(error.into());
        }
        Err(error) => {
            tracing::warn!("Issue du writer de génération indéterminée");
            return Err(error.into());
        }
    }
    if *state.drain_started_tx.borrow() {
        return Ok(None);
    }

    let store = Arc::clone(&state.store);
    let writer_guards = activity.writer_guards();
    let command = command.clone();
    let caller = caller.clone();
    let placement = tokio::task::spawn_blocking(move || {
        let _guards = writer_guards;
        place(&store, &command, &caller)
    })
    .await;
    if !matches!(placement, Ok(Ok(_))) {
        tracing::debug!("Placement du probe de génération en attente");
    }
    placement?
}

async fn publish_generation_cursor(state: &DaemonRuntimeState, cursor: EventCursor) {
    publish_committed_events_ordered(state, cursor.stream_id, cursor.sequence.as_u64(), 1, &[])
        .await;
}

// A ready placement carries the transport bound to its evidence.
#[cfg(test)]
async fn run_prepared_generation<E>(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: Arc<BrokerActivityGuard>,
    place: impl FnOnce(
        &UnleashStore,
        &CommandEnvelope,
        &CallerAuthority,
    ) -> Result<Option<(uuid::Uuid, E)>, ProviderServiceLaunchError>
    + Send
    + 'static,
    mutation_permit: Arc<OwnedSemaphorePermit>,
) -> Result<Option<OllamaChatExecution>, GenerationDecisionError>
where
    E: for<'a> FnOnce(
            &'a ManagedGenerationAdmission,
            BrokerDispatch<'a>,
            Arc<GenerationTransportHandoff>,
        ) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>>
        + Send
        + 'static,
{
    run_start_job(
        state,
        command,
        caller,
        &activity,
        move |store, command, caller| {
            let placed = place(store, command, caller)?;
            Ok(placed.map(|(evidence, execute)| {
                let prepare =
                    move |_: &ManagedGenerationAdmission, _: &AuthorizationDecision| Ok(execute);
                PlacedGeneration { evidence, prepare }
            }))
        },
        |execute: E, admission, dispatch, handoff| execute(admission, dispatch, handoff),
        mutation_permit,
    )
    .await
}

mod decision;
#[cfg(test)]
mod tests;

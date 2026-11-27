//! Prepare the broker intent and continue a verified placement for a managed generation probe.

use crate::auth::AuthenticatedSession;
use crate::broker_activity::BrokerActivityGuard;
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use crate::provider_service_evaluation::{ManagedProviderServiceHosts, ProviderServiceLaunchError};
use std::sync::Arc;
use unleash_action_broker::{
    ActionIntent, ActionProvenance, ActionSubject, AuthorizationDecision, AuthorizationEvaluation,
    BoxFuture, BrokerJournalEntry, EffectsClass, IsolationRequirements,
};
use unleash_domain::{AuthorizationEvaluationId, Fence, LineageFence, ReconcileStrategy, Revision};
use unleash_model_router::{
    ollama_transport::{FrozenOllamaChatRequest, OllamaChatError, OllamaChatExecution},
    transport::BrokerDispatch,
};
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

pub(crate) fn adopt_placement_if_ready(
    store: &UnleashStore,
    services: &ManagedProviderServiceHosts,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<Option<uuid::Uuid>, ProviderServiceLaunchError> {
    let Some(probe) = store.read_waiting_managed_generation(command, caller)? else {
        return Ok(None);
    };
    let Some(listener) = services.observe_probe_listener(store, &probe)? else {
        return Ok(None);
    };
    Ok(Some(store.stage_managed_provider_generation_placement(
        command, caller, listener,
    )?))
}

pub(crate) fn start(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    command: &CommandEnvelope,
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
                let placed = adopt_placement_if_ready(
                    store,
                    &placement_state.provider_service_hosts,
                    command,
                    caller,
                )?;
                // The listener controller still returns the durable placement alone.
                // Admission also needs preparation bound to the same attested native peer.
                Ok(placed.map(|evidence| PlacedGeneration {
                    evidence,
                    prepare: None::<NativePreparation>,
                }))
            },
            execute_native_generation,
        )
        .await;
    });
}

type NativePreparation = fn(
    &ManagedGenerationAdmission,
    &AuthorizationDecision,
) -> Result<FrozenOllamaChatRequest, GenerationPreparationError>;

struct PlacedGeneration<Prepare> {
    evidence: uuid::Uuid,
    prepare: Option<Prepare>,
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
) -> Result<Option<OllamaChatExecution>, GenerationDecisionError>
where
    Prepare: FnOnce(
            &ManagedGenerationAdmission,
            &AuthorizationDecision,
        ) -> Result<Prepared, GenerationPreparationError>
        + Send
        + 'static,
{
    let Some(PlacedGeneration {
        evidence,
        prepare: Some(prepare),
    }) = prepare_and_place(state, command, caller, activity, place).await?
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
        GenerationActivity::published(Arc::clone(state), Arc::clone(activity)),
        prepare,
        execute,
    )
    .await
}

async fn prepare_and_place<T: Send + 'static>(
    state: &DaemonRuntimeState,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &Arc<BrokerActivityGuard>,
    place: impl FnOnce(
        &UnleashStore,
        &CommandEnvelope,
        &CallerAuthority,
    ) -> Result<Option<T>, ProviderServiceLaunchError>
    + Send
    + 'static,
) -> Result<Option<T>, ProviderServiceLaunchError> {
    let store = Arc::clone(&state.store);
    let writer_activity = Arc::clone(activity);
    let preparation_command = command.clone();
    let preparation_caller = caller.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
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
    let writer_activity = Arc::clone(activity);
    let command = command.clone();
    let caller = caller.clone();
    let placement = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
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
            Ok(
                place(store, command, caller)?.map(|(evidence, execute)| PlacedGeneration {
                    evidence,
                    prepare: Some(
                        move |_: &ManagedGenerationAdmission, _: &AuthorizationDecision| {
                            Ok(execute)
                        },
                    ),
                }),
            )
        },
        |execute: E, admission, dispatch, handoff| execute(admission, dispatch, handoff),
    )
    .await
}

mod decision;
#[cfg(test)]
mod tests;

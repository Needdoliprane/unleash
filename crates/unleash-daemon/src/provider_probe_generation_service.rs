//! Start the independently authorized probe and continue only a verified managed placement.

use self::decision::{GenerationDecisionError, continue_staged_generation};
use crate::auth::AuthenticatedSession;
use crate::broker_activity::BrokerActivityGuard;
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use std::sync::Arc;
use unleash_action_broker::{
    ActionExecutionFailure, ActionIntent, ActionProvenance, ActionSubject, AuthorizationEvaluation,
    BoxFuture, BrokerJournalEntry, EffectsClass, IsolationRequirements,
};
#[cfg(test)]
use unleash_domain::DispatchId;
use unleash_domain::{AuthorizationEvaluationId, Fence, LineageFence, ReconcileStrategy, Revision};
use unleash_protocol::CommandEnvelope;
#[cfg(test)]
use unleash_store::ManagedProviderListener;
use unleash_store::{
    BrokerPhaseRequest, CallerAuthority, ManagedGenerationDispatchPermit,
    ManagedGenerationObservation, PolicyIsolationMode, PreparedProviderProbe,
    StagedManagedGenerationPlacement, StoreError, UnleashStore,
};

mod decision;

type GenerationExchange = Box<
    dyn FnOnce(
            &ManagedGenerationDispatchPermit,
        )
            -> BoxFuture<'static, Result<ManagedGenerationObservation, ActionExecutionFailure>>
        + Send,
>;

type PlaceGeneration = Box<
    dyn FnOnce(
            &UnleashStore,
            &CommandEnvelope,
            &CallerAuthority,
            Option<StagedManagedGenerationPlacement>,
        )
            -> Result<Option<(StagedManagedGenerationPlacement, GenerationExchange)>, StoreError>
        + Send,
>;

#[cfg(test)]
enum GenerationListenerTarget<'a> {
    Waiting(&'a PreparedProviderProbe),
    AttestedLaunch(DispatchId),
}

// The fixture supplies the listener observer until the native controller is connected to start.
#[cfg(test)]
fn observe_or_stage_generation_placement<Observation>(
    store: &UnleashStore,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    staged: Option<StagedManagedGenerationPlacement>,
    observe: impl FnOnce(
        &UnleashStore,
        GenerationListenerTarget<'_>,
    ) -> Result<Option<(ManagedProviderListener, Observation)>, StoreError>,
) -> Result<Option<(StagedManagedGenerationPlacement, Observation)>, StoreError> {
    let observed = if let Some((_, launch_dispatch_id)) = staged {
        observe(
            store,
            GenerationListenerTarget::AttestedLaunch(launch_dispatch_id),
        )?
    } else {
        let Some(probe) = store.read_waiting_managed_generation(command, caller)? else {
            return Ok(None);
        };
        observe(store, GenerationListenerTarget::Waiting(&probe))?
    };
    let Some((listener, observation)) = observed else {
        return Ok(None);
    };

    let dispatch = listener.dispatch_id;
    let placement = if let Some(retained) = staged {
        let launch = store.read_attested_provider_service_launch(retained.1)?;
        if dispatch != retained.1
            || listener.child != launch.attestation.child
            || listener.observed_at < launch.recorded_at
        {
            return Err(StoreError::EvidenceUnavailable(
                "lancement du placement managé divergent".into(),
            ));
        }
        retained
    } else {
        let evidence =
            store.stage_managed_provider_generation_placement(command, caller, listener)?;
        (evidence, dispatch)
    };
    Ok(Some((placement, observation)))
}

fn unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("intention native de génération indisponible".into())
}

fn authorizing(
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
        let _ = run_start_job(&state, &command, &caller, &activity, None).await;
    });
}

async fn run_start_job(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &Arc<BrokerActivityGuard>,
    place: Option<PlaceGeneration>,
) -> Result<(), GenerationDecisionError> {
    let store = Arc::clone(&state.store);
    let writer_activity = Arc::clone(activity);
    let request = command.clone();
    let actor = caller.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
        store.commit_provider_generation_authorizing(&request, &actor, |record, isolation| {
            authorizing(&store, record, isolation)
        })
    })
    .await;
    match result {
        Ok(Ok(Some(commit))) => {
            let cursor = commit.event_cursor;
            publish_committed_events_ordered(
                state,
                cursor.stream_id,
                cursor.sequence.as_u64(),
                1,
                &[],
            )
            .await;
        }
        Ok(Ok(None)) => {}
        Ok(Err(error)) => {
            tracing::warn!(
                code=%error.error_code(), reason=?error.reason_code(),
                "Préparation du broker de génération en attente",
            );
            return Err(error.into());
        }
        Err(_) => {
            tracing::warn!("Issue du writer de génération indéterminée");
            return Err(StoreError::StorageUnavailable(
                "issue du writer de génération indéterminée".into(),
            )
            .into());
        }
    }
    let Some(place) = place else {
        return Ok(());
    };
    let store = Arc::clone(&state.store);
    let writer_activity = Arc::clone(activity);
    let request = command.clone();
    let actor = caller.clone();
    let placed = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
        let Some((staged, evaluation)) =
            store.read_managed_generation_placement(&request, &actor)?
        else {
            return Ok(None);
        };
        let Some((placement, exchange)) = place(&store, &request, &actor, staged)? else {
            return Ok(None);
        };
        if staged.is_some_and(|retained| retained != placement) {
            return Err(StoreError::EvidenceUnavailable(
                "placement de génération différent du placement engagé".into(),
            ));
        }
        let (evidence, _) = placement;
        Ok(Some(((evidence, evaluation), exchange)))
    })
    .await??;
    let Some((placement, exchange)) = placed else {
        return Ok(());
    };
    continue_staged_generation(state, command, caller, activity, placement, exchange).await
}

#[cfg(test)]
mod tests;

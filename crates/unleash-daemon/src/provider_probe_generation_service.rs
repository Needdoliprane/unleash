// SPDX-License-Identifier: Apache-2.0
//! Start the independently authorized probe and continue only a verified placement: a
//! managed local process or an approved remote destination (REQ-MODEL-015).

use self::decision::{GenerationDecisionError, continue_staged_generation};
#[cfg(test)]
use self::local_ollama::ObservedLoopbackPeer;
use self::local_ollama::{
    LocalOllamaPlacementOutcome, LoopbackPeerObserver, SystemLoopbackPeerObserver,
};
use crate::auth::AuthenticatedSession;
use crate::broker_activity::BrokerActivityGuard;
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use std::sync::Arc;
#[cfg(test)]
use unleash_action_broker::{ActionExecutionFailure, BoxFuture};
use unleash_action_broker::{
    ActionIntent, ActionProvenance, ActionSubject, AuthorizationEvaluation, BrokerJournalEntry,
    EffectsClass, IsolationRequirements,
};
use unleash_domain::{
    AuthorizationEvaluationId, DispatchId, Fence, LineageFence, ReconcileStrategy, Revision,
};
use unleash_model_router::connect_transport::OwnedLoopbackPeer;
use unleash_protocol::CommandEnvelope;
use unleash_store::{
    BrokerEvaluation, BrokerPhaseRequest, CallerAuthority, ManagedProviderListener,
    PolicyIsolationMode, PreparedProviderProbe, StagedManagedGenerationPlacement, StoreError,
    UnleashStore,
};
#[cfg(test)]
use unleash_store::{ManagedGenerationDispatchPermit, ManagedGenerationObservation};
use uuid::Uuid;

mod decision;
pub(crate) mod local_ollama;

/// Adaptateurs d'une sonde de génération distante : validation TLS et coffre des secrets.
#[derive(Clone)]
pub(crate) struct RemoteProbeEnvironment {
    /// Racines de confiance de la validation TLS du transport de sonde.
    pub(crate) tls_roots: unleash_model_router::probe_transport::ProbeTlsRoots,
    /// Coffre résolu par le courtier, au seul dispatch autorisé.
    pub(crate) keyring: Arc<dyn unleash_platform::KeyringPort>,
}

impl RemoteProbeEnvironment {
    /// Assemble une validation TLS et un coffre déjà qualifiés.
    pub(crate) fn new(
        tls_roots: unleash_model_router::probe_transport::ProbeTlsRoots,
        keyring: Arc<dyn unleash_platform::KeyringPort>,
    ) -> Self {
        Self { tls_roots, keyring }
    }

    /// Compose les adaptateurs d'une sonde distante depuis la configuration du daemon.
    ///
    /// # Errors
    /// Refuse une racine TLS de fixture illisible.
    pub(crate) fn from_config(
        fixture_tls_roots: &[Vec<u8>],
        keyring: Arc<dyn unleash_platform::KeyringPort>,
    ) -> Result<Self, crate::DaemonError> {
        use unleash_model_router::probe_transport::ProbeTlsRoots;
        let tls_roots = if fixture_tls_roots.is_empty() {
            ProbeTlsRoots::platform()
        } else {
            ProbeTlsRoots::pinned(fixture_tls_roots).map_err(|error| {
                crate::DaemonError::InvalidConfiguration(format!(
                    "racine TLS de fixture illisible : {error}"
                ))
            })?
        };
        Ok(Self::new(tls_roots, keyring))
    }
}

impl Default for RemoteProbeEnvironment {
    /// Plateforme pour la validation TLS ; aucun secret tant qu'aucun coffre n'est qualifié.
    fn default() -> Self {
        Self::new(
            unleash_model_router::probe_transport::ProbeTlsRoots::platform(),
            Arc::new(unleash_platform::UnavailableOsKeyring::new(
                "Coffre fournisseur du daemon non qualifié",
            )),
        )
    }
}

#[cfg(test)]
type GenerationExchange = Box<
    dyn FnOnce(
            &ManagedGenerationDispatchPermit,
        )
            -> BoxFuture<'static, Result<ManagedGenerationObservation, ActionExecutionFailure>>
        + Send,
>;

/// Transport d'une génération de sonde : processus managé de boucle locale, ou destination
/// distante approuvée sans identité de processus à vérifier.
struct GenerationTransport {
    peer: Option<OwnedLoopbackPeer>,
    route: GenerationRoute,
}

impl GenerationTransport {
    /// Transport d'un placement distant approuvé.
    fn remote() -> Self {
        Self {
            peer: None,
            route: GenerationRoute::Remote,
        }
    }
}

enum GenerationRoute {
    Native,
    /// Serveur Ollama local géré par l'utilisateur (`user_managed + local_only`).
    UserManagedLocal,
    /// Destination distante approuvée, au transport de son dialecte.
    Remote,
    #[cfg(test)]
    Fixture(GenerationExchange),
    #[cfg(test)]
    NativeStream(std::net::SocketAddr),
}

/// Clones in queued writer operations keep the broker activity guard through cancellation.
#[derive(Clone)]
struct GenerationActivity {
    broker_activity: Arc<BrokerActivityGuard>,
}

enum GenerationListenerTarget<'a> {
    Waiting(&'a PreparedProviderProbe),
    AttestedLaunch(DispatchId),
}

type ListenerObservation<Observation> = (ManagedProviderListener, Observation);

fn observe_or_stage_generation_placement<Observation>(
    store: &UnleashStore,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    staged: Option<StagedManagedGenerationPlacement>,
    observe: impl FnOnce(
        &UnleashStore,
        GenerationListenerTarget<'_>,
    ) -> Result<Option<ListenerObservation<Observation>>, StoreError>,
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

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn adopt_placement_if_ready(
    store: &UnleashStore,
    services: &crate::provider_service_evaluation::ManagedProviderServiceHosts,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<Option<uuid::Uuid>, StoreError> {
    let Some(probe) = store.read_waiting_managed_generation(command, caller)? else {
        return Ok(None);
    };
    let Some((listener, _)) = services.observe_probe_listener(store, &probe)? else {
        return Ok(None);
    };
    store
        .stage_managed_provider_generation_placement(command, caller, listener)
        .map(Some)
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
    let activity = GenerationActivity {
        broker_activity: Arc::new(activity),
    };
    let command = command.clone();
    tokio::spawn(async move {
        let observer: Arc<dyn LoopbackPeerObserver> = Arc::new(SystemLoopbackPeerObserver);
        let job =
            run_start_job_with_local_ollama_observer(&state, &command, &caller, activity, observer);
        let _ = Box::pin(job).await;
    });
}

async fn run_start_job_with_local_ollama_observer(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: GenerationActivity,
    observer: Arc<dyn LoopbackPeerObserver>,
) -> Result<(), GenerationDecisionError> {
    let owner = Arc::clone(state);
    run_start_job_inner(
        state,
        command,
        caller,
        activity,
        move |store, target| match target {
            GenerationListenerTarget::Waiting(probe) => owner
                .provider_service_hosts
                .observe_probe_listener(store, probe),
            GenerationListenerTarget::AttestedLaunch(dispatch) => owner
                .provider_service_hosts
                .observe_attested_listener(store, dispatch),
        },
        |_, _, observation| {
            let peer = OwnedLoopbackPeer::new(
                observation.endpoint(),
                observation.process_identity().clone(),
            )
            .map_err(|_| unavailable())?;
            Ok(GenerationTransport {
                peer: Some(peer),
                route: GenerationRoute::Native,
            })
        },
        observer,
    )
    .await
}

#[cfg(test)]
async fn run_start_job<Observation: Send + 'static>(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: GenerationActivity,
    observe: impl Fn(
        &UnleashStore,
        GenerationListenerTarget<'_>,
    ) -> Result<Option<ListenerObservation<Observation>>, StoreError>
    + Send
    + Sync
    + 'static,
    transport: impl FnOnce(
        &UnleashStore,
        StagedManagedGenerationPlacement,
        Observation,
    ) -> Result<GenerationTransport, StoreError>
    + Send
    + 'static,
) -> Result<(), GenerationDecisionError> {
    run_start_job_inner(
        state,
        command,
        caller,
        activity,
        observe,
        transport,
        Arc::new(SystemLoopbackPeerObserver),
    )
    .await
}

async fn commit_authorizing_phase(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
) -> Result<(), GenerationDecisionError> {
    let store = Arc::clone(&state.store);
    let writer_activity = activity.clone();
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
            Ok(())
        }
        Ok(Ok(None)) => Ok(()),
        Ok(Err(error)) => {
            tracing::warn!(
                code=%error.error_code(), reason=?error.reason_code(),
                "Préparation du broker de génération en attente",
            );
            Err(error.into())
        }
        Err(_) => {
            tracing::warn!("Issue du writer de génération indéterminée");
            Err(
                StoreError::StorageUnavailable("issue du writer de génération indéterminée".into())
                    .into(),
            )
        }
    }
}

enum PlacementStepResult {
    Placed((Uuid, BrokerEvaluation), GenerationTransport),
    NotYetPlaced,
    Terminal,
}

async fn try_place_generation_once<Observation: Send + 'static>(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
    observe: &Arc<
        impl Fn(
            &UnleashStore,
            GenerationListenerTarget<'_>,
        ) -> Result<Option<ListenerObservation<Observation>>, StoreError>
        + Send
        + Sync
        + 'static,
    >,
    transport_fn: &mut Option<
        impl FnOnce(
            &UnleashStore,
            StagedManagedGenerationPlacement,
            Observation,
        ) -> Result<GenerationTransport, StoreError>
        + Send
        + 'static,
    >,
    observer: &Arc<dyn LoopbackPeerObserver>,
) -> Result<PlacementStepResult, GenerationDecisionError> {
    enum NonLocalPlacement<Obs> {
        Managed(BrokerEvaluation, StagedManagedGenerationPlacement, Obs),
        Remote(Uuid, BrokerEvaluation),
        Pending,
    }

    let local_outcome =
        local_ollama::resolve_or_verify(state, command, caller, activity, observer).await?;
    match local_outcome {
        LocalOllamaPlacementOutcome::Ready((evidence_id, evaluation, local_transport)) => {
            return Ok(PlacementStepResult::Placed(
                (evidence_id, evaluation),
                local_transport,
            ));
        }
        LocalOllamaPlacementOutcome::RefusedLocalityUnknown => {
            let probe_id = unleash_domain::ProviderProbeId::from_uuid(command.aggregate_id);
            decision::fail_queued_probe_on_timeout_or_drain(
                state,
                probe_id,
                "inference_locality_unknown",
                activity,
            )
            .await;
            return Ok(PlacementStepResult::Terminal);
        }
        LocalOllamaPlacementOutcome::NotApplicable => {}
    }

    let store = Arc::clone(&state.store);
    let writer_activity = activity.clone();
    let request = command.clone();
    let actor = caller.clone();
    let observe_fn = Arc::clone(observe);
    let step = tokio::task::spawn_blocking(move || {
        let _activity = writer_activity;
        if let Some((staged, evaluation)) =
            store.read_managed_generation_placement(&request, &actor)?
        {
            let Some((placement, observation)) = observe_or_stage_generation_placement(
                &store,
                &request,
                &actor,
                staged,
                observe_fn.as_ref(),
            )?
            else {
                return Ok(NonLocalPlacement::Pending);
            };
            return Ok::<_, StoreError>(NonLocalPlacement::Managed(
                evaluation,
                placement,
                observation,
            ));
        }
        // REQ-MODEL-015 : hors placement managé, la décision distante appartient au writer.
        let Some(decision) = store.decide_remote_provider_generation_placement(&request, &actor)?
        else {
            return Ok(NonLocalPlacement::Pending);
        };
        Ok(NonLocalPlacement::Remote(
            decision.evidence_id,
            decision.evaluation,
        ))
    })
    .await??;

    match step {
        NonLocalPlacement::Managed(evaluation, placement, observation) => {
            let build_transport = transport_fn.take().ok_or_else(unavailable)?;
            let store = Arc::clone(&state.store);
            let writer_activity = activity.clone();
            let transport = tokio::task::spawn_blocking(move || {
                let _activity = writer_activity;
                build_transport(&store, placement, observation)
            })
            .await??;
            Ok(PlacementStepResult::Placed(
                (placement.0, evaluation),
                transport,
            ))
        }
        NonLocalPlacement::Remote(evidence_id, evaluation) => Ok(PlacementStepResult::Placed(
            (evidence_id, evaluation),
            GenerationTransport::remote(),
        )),
        NonLocalPlacement::Pending => Ok(PlacementStepResult::NotYetPlaced),
    }
}

async fn run_start_job_inner<Observation: Send + 'static>(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: GenerationActivity,
    observe: impl Fn(
        &UnleashStore,
        GenerationListenerTarget<'_>,
    ) -> Result<Option<ListenerObservation<Observation>>, StoreError>
    + Send
    + Sync
    + 'static,
    transport: impl FnOnce(
        &UnleashStore,
        StagedManagedGenerationPlacement,
        Observation,
    ) -> Result<GenerationTransport, StoreError>
    + Send
    + 'static,
    observer: Arc<dyn LoopbackPeerObserver>,
) -> Result<(), GenerationDecisionError> {
    commit_authorizing_phase(state, command, caller, &activity).await?;
    if *state.drain_started_tx.borrow() {
        return Ok(());
    }
    let probe_id = unleash_domain::ProviderProbeId::from_uuid(command.aggregate_id);
    let mut draining = state.drain_started_tx.subscribe();
    let mut changes = state.subscriptions.observe_internal();
    let observe = Arc::new(observe);
    let mut transport_fn = Some(transport);
    let mut deadline: Option<tokio::time::Instant> = None;

    let (placement, transport) = loop {
        if *state.drain_started_tx.borrow() {
            return Ok(());
        }
        match try_place_generation_once(
            state,
            command,
            caller,
            &activity,
            &observe,
            &mut transport_fn,
            &observer,
        )
        .await?
        {
            PlacementStepResult::Placed(placement, transport) => break (placement, transport),
            PlacementStepResult::Terminal => return Ok(()),
            PlacementStepResult::NotYetPlaced => {}
        }
        let target_deadline = if let Some(dl) = deadline {
            dl
        } else {
            let Some(dl) = decision::compute_wait_deadline(state, probe_id, &activity).await?
            else {
                return Ok(());
            };
            deadline = Some(dl);
            dl
        };
        if !await_unplaced_probe_deadline(
            state,
            probe_id,
            &activity,
            target_deadline,
            &mut draining,
            &mut changes,
        )
        .await?
        {
            return Ok(());
        }
    };

    if *state.drain_started_tx.borrow() {
        return Ok(());
    }
    Box::pin(continue_staged_generation(
        state, command, caller, activity, placement, transport,
    ))
    .await
}

async fn await_unplaced_probe_deadline(
    state: &Arc<DaemonRuntimeState>,
    probe_id: unleash_domain::ProviderProbeId,
    activity: &GenerationActivity,
    deadline: tokio::time::Instant,
    draining: &mut tokio::sync::watch::Receiver<bool>,
    changes: &mut crate::subscriptions::InternalEventSubscription,
) -> Result<bool, GenerationDecisionError> {
    let store = Arc::clone(&state.store);
    let still_queued = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _| {
            let st: Option<String> = conn
                .query_row(
                    "SELECT state FROM provider_probes WHERE probe_id=?1",
                    [probe_id.to_string()],
                    |r| r.get(0),
                )
                .ok();
            Ok(st.as_deref() == Some("queued"))
        })
    })
    .await??;
    if !still_queued || *state.drain_started_tx.borrow() {
        return Ok(false);
    }
    if tokio::time::Instant::now() >= deadline {
        decision::fail_queued_probe_on_timeout_or_drain(
            state,
            probe_id,
            "provider_probe_queue_deadline_expired",
            activity,
        )
        .await;
        return Ok(false);
    }
    tokio::select! {
        biased;
        _ = draining.changed() => Ok(false),
        () = tokio::time::sleep_until(deadline) => {
            decision::fail_queued_probe_on_timeout_or_drain(
                state,
                probe_id,
                "provider_probe_queue_deadline_expired",
                activity,
            )
            .await;
            Ok(false)
        }
        notification = changes.changed() => {
            if notification.is_err() {
                if *state.drain_started_tx.borrow() {
                    return Ok(false);
                }
                *changes = state.subscriptions.observe_internal();
            }
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests;

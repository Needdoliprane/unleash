//! Journal the admitted probe's decision and dispatch through the ordinary action broker.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use unleash_action_broker::guard_port::{
    DEFAULT_EVALUATE_TIMEOUT_MS, DEFAULT_HEALTH_CHECK_INTERVAL_MS,
};
use unleash_action_broker::journal::PendingAuthorization;
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, AuthorityLayer, AuthorizationEvaluation,
    AuthorizationOutcome, BoxFuture, BrokerConfig, BrokerJournalEntry, BrokerJournalError,
    BrokerJournalPort, EffectiveAuthority, EffectsClass, GuardMode, HostIsolationProbe,
    InitialEffectivePolicy, IsolationMode, LocalAuthorityFallbackPolicy, NONE_ACCEPTED_PROFILE_ID,
    NormalizedResourceRef, ScopeKind, StrictNoneAcceptedObligationChecker, SystemClockAndTimer,
    compute_effective_authority,
};
use unleash_domain::{ActionId, Revision};
use unleash_store::{
    BrokerPhase, BrokerPhaseRequest, GuardPolicyMode, GuardTransport, ManagedGenerationAdmission,
    ManagedGenerationAuthorizing, ManagedGenerationDispatchPermit, PROVIDER_PROBE_VERB,
    PolicyIsolationMode, StoreError, UnleashStore,
};

#[derive(Debug, thiserror::Error)]
pub(super) enum GenerationDecisionError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Broker(#[from] ActionBrokerError),
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
}

pub(super) async fn authorize_admitted_generation(
    store: &Arc<UnleashStore>,
    admission: &Arc<ManagedGenerationAdmission>,
) -> Result<(ActionBroker, EffectiveAuthority, AuthorizationOutcome), GenerationDecisionError> {
    let reader = Arc::clone(store);
    let handoff = Arc::clone(admission);
    let original =
        tokio::task::spawn_blocking(move || reader.read_managed_generation_authorizing(&handoff))
            .await??;
    let intent: ActionIntent = serde_json::from_value(serde_json::Value::Object(
        original.intent().manifest.clone(),
    ))
    .map_err(|_| StoreError::EvidenceUnavailable("intention de génération illisible".into()))?;
    let policy = initial_policy(&original)?;
    let authority = effective_authority(&original, &intent, policy.isolation_mode)?;
    let evaluation = original.evaluation();
    let journal = Arc::new(GenerationDecisionJournal {
        store: Arc::clone(store),
        original: Arc::new(original),
        admission: Arc::clone(admission),
        continuation: Arc::new(Mutex::new(GenerationContinuation::default())),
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
    Ok((broker, authority, outcome))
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
    continuation: Arc<Mutex<GenerationContinuation>>,
    pending: PendingAuthorization,
}

#[derive(Default)]
struct GenerationContinuation {
    decision_revision: Option<Revision>,
    // The executor will take ownership of the exact permit after the broker's append succeeds.
    dispatch_permit: Option<ManagedGenerationDispatchPermit>,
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
            let (evaluation, intent, phase) = crate::broker_journal::project(entry)?;
            if !matches!(
                phase,
                BrokerPhase::Authorization { .. } | BrokerPhase::Dispatch { .. }
            ) || evaluation != self.original.evaluation()
                || &intent != self.original.intent()
            {
                return Err(BrokerJournalError);
            }
            let authority_generation = intent.lineage_fence.authority_generation;
            let store = Arc::clone(&self.store);
            let original = Arc::clone(&self.original);
            let admission = Arc::clone(&self.admission);
            let continuation = Arc::clone(&self.continuation);
            tokio::task::spawn_blocking(move || {
                let mut continuation = continuation.lock().map_err(|_| BrokerJournalError)?;
                let request = |phase, expected_revision| BrokerPhaseRequest {
                    authority_generation,
                    expected_revision,
                    evaluation,
                    phase,
                };
                let result = match phase {
                    phase @ BrokerPhase::Authorization { .. } => store
                        .commit_managed_generation_authorization(
                            &original,
                            request(phase, original.revision()),
                        )
                        .map(|commit| continuation.decision_revision = Some(commit.revision)),
                    phase @ BrokerPhase::Dispatch { .. } => {
                        if continuation.dispatch_permit.is_some() {
                            return Err(BrokerJournalError);
                        }
                        let revision = continuation.decision_revision.ok_or(BrokerJournalError)?;
                        let transport = admission
                            .inputs
                            .managed_transport
                            .ok_or(BrokerJournalError)?;
                        store
                            .commit_managed_generation_dispatch(
                                &admission.commit,
                                request(phase, revision),
                                transport.request_digest,
                            )
                            .map(|permit| continuation.dispatch_permit = Some(permit))
                    }
                    _ => return Err(BrokerJournalError),
                };
                result.map_err(|error| {
                    tracing::warn!(
                        code = %error.error_code(),
                        reason = ?error.reason_code(),
                        "Acquittement de phase de génération indisponible",
                    );
                    BrokerJournalError
                })
            })
            .await
            .map_err(|_| BrokerJournalError)?
        })
    }
}

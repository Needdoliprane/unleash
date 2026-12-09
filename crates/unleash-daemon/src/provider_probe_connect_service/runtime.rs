// SPDX-License-Identifier: Apache-2.0
//! One original claim, one broker and one native execution; never restart I/O.

use super::owner::TransportOwner;
use crate::broker_activity::BrokerActivityGuard;
use crate::ipc::DaemonRuntimeState;
use std::collections::BTreeSet;
use std::sync::Arc;
use unleash_action_broker::{
    ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer, AuthorizationOutcome,
    EffectiveAuthority, EffectsClass, HostIsolationProbe, IsolationMode, IsolationRequirements,
    NormalizedResourceRef, PlatformKeyringSecretStore, ScopeKind, compute_effective_authority,
};
use unleash_domain::{Fence, LineageFence, ModelPolicy, ReceiptId, ReconcileStrategy, SecretRef};
use unleash_model_router::{
    connect_transport::{self, FrozenConnectRequest},
    inventory_transport::{
        self, ExtendedInventoryAuth, ExtendedInventoryDialect, ExtendedInventorySpec,
        FrozenExtendedInventoryRequest, FrozenOllamaInventoryRequest,
    },
    transport::{BrokerDispatch, ProfileRef},
};
use unleash_platform::KeyringPort;
use unleash_protocol::{
    CommandEnvelope, ProviderAuthentication, ProviderDialectKind, ProviderKind,
};
use unleash_store::CallerAuthority;

pub(super) fn start(
    state: &Arc<DaemonRuntimeState>,
    command: CommandEnvelope,
    caller: CallerAuthority,
    receipt_id: ReceiptId,
) {
    let Some(activity) = state.broker_activity.admit() else {
        return;
    };
    let activity = Arc::new(activity);
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let mut draining = state.drain_started_tx.subscribe();
        let claim = loop {
            if *draining.borrow() {
                return;
            }
            let store = Arc::clone(&state.store);
            let worker = Arc::clone(&activity);
            let cmd = command.clone();
            let who = caller.clone();
            let claimed = tokio::task::spawn_blocking(move || {
                let _activity = worker;
                TransportOwner::claim(&store, cmd, who, receipt_id)
            })
            .await;
            match claimed {
                Ok(Ok(Some(claim))) => break claim,
                Ok(Err(
                    unleash_store::StoreError::StorageBusy(_)
                    | unleash_store::StoreError::Backpressure { .. }
                    | unleash_store::StoreError::ReadTimeout { .. },
                )) => {
                    tokio::select! {
                        biased;
                        _ = draining.changed() => return,
                        () = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
                    }
                }
                _ => return,
            }
        };
        if run(&state, Arc::new(claim), activity).await.is_err() {
            tracing::warn!("Transport fournisseur non terminé ; consulter son état durable");
        }
    });
}

async fn wait_for_connect_gate(
    state: &Arc<DaemonRuntimeState>,
    claim: &TransportOwner,
) -> Result<tokio::sync::OwnedSemaphorePermit, &'static str> {
    let mut draining = state.drain_started_tx.subscribe();
    if *draining.borrow() {
        return Err("daemon_draining");
    }
    let remaining_ms = claim
        .context()
        .deadline
        .as_i64()
        .checked_sub(state.store.config().clock.now_ms().as_i64())
        .and_then(|n| u64::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or("deadline_expired")?;
    let gate = Arc::clone(state.broker_activity.connect_transport_gate());
    tokio::select! {
        biased;
        _ = draining.changed() => Err("daemon_draining"),
        () = tokio::time::sleep(std::time::Duration::from_millis(remaining_ms)) => Err("deadline_expired"),
        permit = gate.acquire_owned() => permit.map_err(|_| "daemon_draining"),
    }
}

async fn read_policy_with_backpressure_retry(
    state: &Arc<DaemonRuntimeState>,
    claim: &Arc<TransportOwner>,
) -> Result<unleash_store::ProviderConnectPolicySnapshot, ()> {
    let deadline = claim.context().deadline;
    let mut draining = state.drain_started_tx.subscribe();
    loop {
        if *draining.borrow() || state.store.config().clock.now_ms() >= deadline {
            failed("policy_reader_expired");
            return Err(());
        }
        let store = Arc::clone(&state.store);
        let policy_claim = Arc::clone(claim);
        let attempt = tokio::task::spawn_blocking(move || policy_claim.policy(&store))
            .await
            .map_err(|_| failed("policy_reader_task"))?;
        match attempt {
            Ok(policy) => return Ok(policy),
            Err(
                unleash_store::StoreError::StorageBusy(_)
                | unleash_store::StoreError::Backpressure { .. }
                | unleash_store::StoreError::ReadTimeout { .. },
            ) => {
                tokio::select! {
                    biased;
                    _ = draining.changed() => {
                        failed("policy_reader_draining");
                        return Err(());
                    }
                    () = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
                }
            }
            Err(error) => {
                tracing::warn!(stage="policy_reader",code=%error.error_code(),reason=?error.reason_code(),"Connect preparation refused");
                return Err(());
            }
        }
    }
}

async fn run(
    state: &Arc<DaemonRuntimeState>,
    claim: Arc<TransportOwner>,
    activity: Arc<BrokerActivityGuard>,
) -> Result<(), ()> {
    let _gate_permit = match wait_for_connect_gate(state, &claim).await {
        Ok(permit) => permit,
        Err(reason_hint) => {
            super::admission::dispose_pre_dispatch_abort(
                state,
                &claim,
                &activity,
                None,
                reason_hint,
            )
            .await;
            return Err(());
        }
    };
    let journal = Arc::new(super::admission::ConnectJournal::new(
        state,
        Arc::clone(&claim),
        Arc::clone(&activity),
    ));
    let outcome = async {
        let c = claim.context();
        let frozen = freeze_request(&claim, state)?;
        let policy = read_policy_with_backpressure_retry(state, &claim).await?;
        validate_connect_policy_snapshot(c, &policy)?;
        let authority = claim_authority(&claim);
        let control_fence = LineageFence::new(c.authority_generation, c.daemon_epoch, Fence::ZERO);
        let intent = claim_intent(&claim, &authority, control_fence)?;
        let broker = crate::guard_runtime::build_action_broker_for_executor(
            crate::guard_runtime::ExecutorBrokerSpec {
                state,
                project_id: policy.project_id,
                policy_revision: policy.policy_revision,
                scope_revision: policy.scope_revision,
                policy_digest: policy.policy_digest,
                isolation_mode: IsolationMode::Standard,
                fence: control_fence,
                guard_config: policy.guard_config.as_ref(),
                isolation_probe: Arc::new(HostIsolationProbe),
                journal: journal.clone(),
                canaries_to_redact: Vec::new(),
                allow_async_approval: false,
            },
        )
        .await
        .map_err(|error| {tracing::warn!(stage="policy_initialization",code=%error.error_code(),reason=?error.reason_code(),"Connect preparation refused");})?;
        let AuthorizationOutcome::Authorized(decision) = broker
            .authorize_action(intent, &authority)
            .await
            .map_err(|error| {tracing::warn!(stage="authorization",code=%error.error_code(),reason=?error.reason_code(),"Connect authorization refused");})?
        else {
            failed("human_approval_unsupported");
            return Err(());
        };
        let observation = Arc::new(super::observation::ObservationAdapter {
            store: Arc::clone(&state.store),
            claim: Arc::clone(&claim),
            continuation: Arc::clone(&journal.continuation),
            fact: Arc::clone(&journal.fact),
            activity,
        });
        execute_frozen_transport(
            frozen,
            state,
            &claim,
            &broker,
            &decision,
            control_fence,
            &authority,
            observation,
        )
        .await
    }.await;
    if outcome.is_err() {
        journal.dispose_known_refusal(state).await;
    }
    outcome
}

#[expect(
    clippy::too_many_arguments,
    reason = "Contexte d'exécution brokerisé transmis explicitement sans état global"
)]
async fn execute_frozen_transport(
    frozen: FrozenTransport,
    state: &Arc<DaemonRuntimeState>,
    claim: &Arc<TransportOwner>,
    broker: &unleash_action_broker::ActionBroker,
    decision: &unleash_action_broker::AuthorizationDecision,
    control_fence: LineageFence,
    authority: &EffectiveAuthority,
    observation: Arc<super::observation::ObservationAdapter>,
) -> Result<(), ()> {
    let keyring: Arc<dyn KeyringPort> = if claim_secret_ref(claim).is_some() {
        Arc::clone(&state.provider_transport.keyring)
    } else {
        Arc::new(unleash_platform::UnavailableOsKeyring::new(
            "Secrets interdits pour connect",
        ))
    };
    let secrets = PlatformKeyringSecretStore::new(keyring);
    let dispatch = BrokerDispatch {
        broker,
        action: claim.context().action_id,
        decision: &decision.decision_ref,
        fence: control_fence,
        authority,
        clock: state.store.config().clock.clone(),
        secrets: &secrets,
    };
    let receipt = match frozen {
        FrozenTransport::Connect(frozen) => {
            connect_transport::execute(frozen, dispatch, observation)
                .await
                .map_err(|_| ())?
                .receipt
        }
        FrozenTransport::Inventory(frozen) => {
            inventory_transport::execute_ollama_inventory_with_observation(
                frozen,
                dispatch,
                observation,
            )
            .await
            .map_err(|_| ())?
            .receipt
        }
        FrozenTransport::ExtendedInventory(frozen) => {
            inventory_transport::execute_extended_inventory_with_observation(
                *frozen,
                dispatch,
                observation,
            )
            .await
            .map_err(|_| ())?
            .receipt
        }
    };
    receipt.map_err(|_| ())?;
    Ok(())
}

enum FrozenTransport {
    Connect(FrozenConnectRequest),
    Inventory(FrozenOllamaInventoryRequest),
    ExtendedInventory(Box<FrozenExtendedInventoryRequest>),
}

fn claim_secret_ref(claim: &TransportOwner) -> Option<&SecretRef> {
    let profile = claim.inventory_profile()?;
    match profile.configuration.payload.auth() {
        ProviderAuthentication::SecretRef { secret_ref }
        | ProviderAuthentication::CustomHeader { secret_ref, .. } => Some(secret_ref),
        _ => None,
    }
}

fn freeze_request(
    claim: &TransportOwner,
    state: &Arc<DaemonRuntimeState>,
) -> Result<FrozenTransport, ()> {
    let context = claim.context();
    let profile = ProfileRef::new(
        &context.profile_id.to_string(),
        context.profile_version,
        context.configuration_digest,
    )
    .map_err(|_| failed("profile_reference"))?;
    let (frozen, digest) = match claim {
        TransportOwner::Connect(_) => {
            let request = FrozenConnectRequest::new_loopback(
                &context.destination,
                profile,
                context.limits.timeout_ms(),
            )
            .map_err(|_| failed("frozen_connect_request"))?;
            let digest = request
                .payload_digest()
                .map_err(|_| failed("frozen_digest"))?;
            (FrozenTransport::Connect(request), digest)
        }
        TransportOwner::Inventory(inv) => {
            let limits = context
                .inventory_limits
                .as_ref()
                .ok_or_else(|| failed("inventory_bounds"))?;
            let max_response_bytes = usize::try_from(limits.max_response_bytes)
                .map_err(|_| failed("inventory_body_bound"))?;
            let payload = &inv.profile().configuration.payload;
            if payload.provider_kind() == ProviderKind::Ollama
                && payload.dialect().kind == ProviderDialectKind::OllamaChat
            {
                let request = FrozenOllamaInventoryRequest::new_loopback_with_limits(
                    &format!("{}api/tags", context.destination),
                    profile,
                    limits.connect_timeout_ms,
                    limits.timeout_ms,
                    max_response_bytes,
                )
                .map_err(|_| failed("frozen_inventory_request"))?;
                let digest = request.payload_digest();
                (FrozenTransport::Inventory(request), digest)
            } else {
                freeze_extended_inventory_request(
                    claim,
                    state,
                    payload,
                    profile,
                    limits.connect_timeout_ms,
                    limits.timeout_ms,
                    max_response_bytes,
                )?
            }
        }
    };
    if digest != context.request_digest {
        failed("request_digest_binding");
        return Err(());
    }
    Ok(frozen)
}

fn freeze_extended_inventory_request(
    claim: &TransportOwner,
    state: &Arc<DaemonRuntimeState>,
    payload: &unleash_protocol::SetProviderProfilePayload,
    profile: ProfileRef,
    connect_timeout_ms: u64,
    timeout_ms: u64,
    max_response_bytes: usize,
) -> Result<(FrozenTransport, unleash_domain::Sha256Digest), ()> {
    let destination = claim.destination();
    let (dialect, endpoint) = match payload.dialect().kind {
        ProviderDialectKind::OpenaiChatCompletions | ProviderDialectKind::OpenaiResponses => (
            ExtendedInventoryDialect::OpenAiModels,
            destination
                .openai_models_inventory_endpoint()
                .ok_or_else(|| failed("extended_inventory_endpoint"))?,
        ),
        ProviderDialectKind::GoogleGeminiNative => (
            ExtendedInventoryDialect::GoogleGeminiModels,
            destination
                .gemini_models_inventory_endpoint()
                .ok_or_else(|| failed("extended_inventory_endpoint"))?,
        ),
        _ => {
            failed("extended_inventory_dialect");
            return Err(());
        }
    };
    let auth = match payload.auth() {
        ProviderAuthentication::None => ExtendedInventoryAuth::None,
        ProviderAuthentication::SecretRef { secret_ref } => match dialect {
            ExtendedInventoryDialect::GoogleGeminiModels
                if payload.provider_kind() != ProviderKind::GoogleVertex =>
            {
                ExtendedInventoryAuth::GoogleApiKey {
                    secret_ref: secret_ref.clone(),
                }
            }
            _ => ExtendedInventoryAuth::Bearer {
                secret_ref: secret_ref.clone(),
            },
        },
        ProviderAuthentication::CustomHeader {
            header_name,
            secret_ref,
        } => ExtendedInventoryAuth::CustomHeader {
            header_name: header_name.clone(),
            secret_ref: secret_ref.clone(),
        },
        _ => {
            failed("extended_inventory_auth");
            return Err(());
        }
    };
    let request = FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
        endpoint,
        dialect,
        placement: payload.effective_placement_class(),
        locality: claim.context().locality,
        model_policy: ModelPolicy::AllowedBounded,
        profile,
        auth,
        tls: payload.tls().cloned(),
        extra_headers: payload.extra_headers().clone(),
        connect_timeout_ms,
        timeout_ms,
        max_response_bytes,
    })
    .map_err(|_| failed("frozen_extended_inventory_request"))?
    .with_fixture_tls_roots(state.provider_transport.tls_roots.clone());
    let digest = request.payload_digest();
    Ok((
        FrozenTransport::ExtendedInventory(Box::new(request)),
        digest,
    ))
}

pub(super) fn claim_authority(claim: &TransportOwner) -> EffectiveAuthority {
    let context = claim.context();
    let allowed_secret_refs: BTreeSet<String> = claim_secret_ref(claim)
        .into_iter()
        .map(|s| s.as_opaque_str().to_owned())
        .collect();
    compute_effective_authority(
        context.project_id,
        context.policy_revision,
        context.scope_revision,
        &[AuthorityLayer {
            layer_name: match claim {
                TransportOwner::Connect(_) => "provider_probe_connect_mandate",
                TransportOwner::Inventory(_) => "provider_probe_inventory_mandate",
            }
            .into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::NetworkEgress])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([claim.verb().into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![]),
            allowed_network_hosts: Some(BTreeSet::from([claim.destination().host().to_owned()])),
            allowed_secret_refs: Some(allowed_secret_refs),
            model_policy: ModelPolicy::Forbidden,
            data_locality: context.locality,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: if context.project_id.is_some() {
                ScopeKind::Project
            } else {
                ScopeKind::Global
            },
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    )
}

pub(super) fn claim_intent(
    claim: &TransportOwner,
    authority: &EffectiveAuthority,
    control_fence: LineageFence,
) -> Result<ActionIntent, ()> {
    let context = claim.context();
    let endpoint = claim.destination();
    let is_private_or_loopback = endpoint.host() == "localhost" || endpoint.is_loopback_literal();
    let secret_refs: Vec<SecretRef> = claim_secret_ref(claim).into_iter().cloned().collect();
    Ok(ActionIntent {
        action_id: context.action_id,
        subject: ActionSubject::new_control_plane(
            context.principal_id.clone(),
            format!("receipt:{}", context.receipt_id),
        )
        .map_err(|_| failed("subject"))?,
        project_id: context.project_id,
        verb: claim.verb().into(),
        resource_refs: vec![NormalizedResourceRef::NetworkEndpoint {
            host: endpoint.host().into(),
            port: Some(endpoint.port()),
            is_private_or_loopback,
        }],
        payload_digest: context.request_digest,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::NetworkEgress,
        scope_revision: context.scope_revision,
        policy_revision: context.policy_revision,
        lineage_fence: control_fence,
        action_deadline: context.deadline,
        isolation_requirements: IsolationRequirements::from_authority(authority),
        secret_refs,
        provenance: ActionProvenance::EngineInternal,
    })
}

fn failed(stage: &'static str) {
    tracing::warn!(stage, "Connect preparation refused");
}

fn validate_connect_policy_snapshot(
    context: &unleash_store::ProviderProbeConnectContext,
    policy: &unleash_store::ProviderConnectPolicySnapshot,
) -> Result<(), ()> {
    let control_fence = LineageFence::new(
        context.authority_generation,
        context.daemon_epoch,
        Fence::ZERO,
    );
    if policy.project_id != context.project_id
        || policy.policy_revision != context.policy_revision
        || policy.scope_revision != context.scope_revision
        || policy.policy_digest != context.policy_digest
        || policy.control_fence != control_fence
    {
        failed("policy_snapshot_binding");
        return Err(());
    }
    if policy.isolation_mode != unleash_store::PolicyIsolationMode::Standard {
        failed("policy_executor_profile");
        return Err(());
    }
    Ok(())
}

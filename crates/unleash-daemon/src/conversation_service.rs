// SPDX-License-Identifier: Apache-2.0
//! Text-only conversation executor. All model effects use the shared queue and action broker.
#[cfg(test)]
#[path = "conversation_service_tests.rs"]
mod tests;
use crate::provider_probe_generation_service::local_ollama::{
    LoopbackPeerObserver, ObservedLoopbackPeer, SystemLoopbackPeerObserver,
};
use crate::{
    broker_activity::BrokerActivityGuard,
    ipc::{DaemonRuntimeState, publish_committed_events_ordered},
};
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use unleash_action_broker::{
    ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer, AuthorizationOutcome, BoxFuture,
    EffectsClass, HostIsolationProbe, IsolationMode, IsolationRequirements, ScopeKind,
    compute_effective_authority,
};
use unleash_domain::{DataLocality, LineageFence, ReconcileStrategy, Revision};
use unleash_model_router::{
    conversation_transport::{
        ConversationDialect, ConversationHistory, ConversationLimits, ConversationMessage,
        ConversationObservation, ConversationObservationPort, ConversationOutcome,
        ConversationRole, FrozenRemoteConversationRequest,
    },
    ollama::OllamaOutcome,
    ollama_transport::{
        FrozenOllamaChatRequest, OllamaChatError, OllamaChatObservation, OllamaChatObservationPort,
    },
    transport::{BrokerDispatch, ProfileRef, TransportError},
};
use unleash_protocol::{
    EventCursor, ProviderAuthentication, ProviderDialectKind, ProviderKind, canonical_sha256,
};
use unleash_store::{
    PolicyIsolationMode, ProviderServiceProcessIdentity, StoreError, UnleashStore,
    UserManagedLocalPeerObservation, UserManagedLocalShowEvidence,
    conversation_turns::{AdmittedConversationTurn, ConversationResponseObservation},
};
use uuid::Uuid;

fn invalid(reason: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: reason.into(),
    }
}
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| invalid("conversation_writer_interrupted"))?
}
async fn publish(state: &DaemonRuntimeState, cursor: EventCursor) {
    publish_committed_events_ordered(state, cursor.stream_id, cursor.sequence.as_u64(), 1, &[])
        .await;
}
/// Detach the single turn caused by a newly committed receipt. Replays never call this function.
pub(crate) fn start_for_receipt(
    state: &Arc<DaemonRuntimeState>,
    receipt: unleash_domain::ReceiptId,
) {
    let Some(activity) = state.broker_activity.admit() else {
        return;
    };
    let state = Arc::clone(state);
    drop(tokio::spawn(async move {
        let activity = Arc::new(activity);
        let store = Arc::clone(&state.store);
        let turn = blocking(move || {
            store.read_snapshot(|db, _| {
                use rusqlite::OptionalExtension;
                let id: Option<String> = db
                    .query_row(
                        "SELECT turn_id FROM conversation_turns WHERE command_receipt_id=?1",
                        [receipt.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?;
                id.map(|id| id.parse().map_err(|_| invalid("invalid_turn")))
                    .transpose()
            })
        })
        .await;
        let Ok(Some(turn)) = turn else {
            return;
        };
        let result = run(&state, turn, Arc::clone(&activity)).await;
        let reason = match result {
            Ok(()) => "conversation_finished".to_owned(),
            Err(error) => {
                tracing::warn!(code=%error.error_code(),reason=?error.reason_code(),"Conversation turn stopped");
                // Closed technical reason, never provider text or prompt content.
                match &error {
                    StoreError::InvalidArgument { message, .. }
                        if matches!(
                            message.as_str(),
                            "inference_locality_unknown"
                                | "conversation_queue_timeout"
                                | "conversation_generation_timeout"
                                | "conversation_cancelled_before_dispatch"
                                | "conversation_cancelled_in_flight"
                                | "conversation_daemon_draining"
                                | "conversation_policy_changed"
                                | "conversation_authorization_refused"
                                | "conversation_local_exchange_failed"
                                | "conversation_remote_exchange_failed"
                                | "conversation_local_provider_failed"
                                | "conversation_remote_provider_failed"
                                | "conversation_local_outcome_unknown"
                                | "conversation_remote_outcome_unknown"
                                | "conversation_provider_refused"
                                | "provider_authentication_refused"
                                | "provider_access_refused"
                                | "provider_model_unavailable"
                                | "provider_request_rejected"
                                | "conversation_rate_limited"
                                | "conversation_dialect_unsupported"
                                | "conversation_auth_unsupported"
                                | "conversation_guard_unavailable"
                                | "conversation_human_approval_required"
                        ) =>
                    {
                        message.clone()
                    }
                    _ => error.reason_code().map_or_else(
                        || "conversation_execution_stopped".into(),
                        |r| r.as_str().into(),
                    ),
                }
            }
        };
        let store = Arc::clone(&state.store);
        match blocking(move || store.finish_conversation_turn(turn, reason)).await {
            Ok(cursor) => publish(&state, cursor).await,
            Err(error) => {
                tracing::warn!(code=%error.error_code(),"Conversation finalization requires recovery");
            }
        }
    }));
}

async fn run(
    state: &Arc<DaemonRuntimeState>,
    turn: Uuid,
    activity: Arc<BrokerActivityGuard>,
) -> Result<(), StoreError> {
    let store = Arc::clone(&state.store);
    let (context, queue_expires) = blocking(move || {
        let (context, _) = store.conversation_turn_context(turn)?;
        Ok((context, store.conversation_turn_queue_deadline(turn)?))
    })
    .await?;
    let now = state.store.config().clock.now_ms();
    let queue_remaining = u64::try_from(queue_expires.as_i64().saturating_sub(now.as_i64()))
        .map_err(|_| invalid("conversation_queue_timeout"))?;
    if queue_remaining == 0 {
        return Err(invalid("conversation_queue_timeout"));
    }
    let remaining = u64::try_from(
        context
            .deadline_ms
            .as_i64()
            .saturating_sub(state.store.config().clock.now_ms().as_i64()),
    )
    .map_err(|_| invalid("conversation_deadline_expired"))?;
    if remaining == 0 {
        return Err(invalid("conversation_deadline_expired"));
    }
    let started = tokio::time::Instant::now();
    let deadline = started + Duration::from_millis(remaining);
    let queue_deadline = started + Duration::from_millis(queue_remaining.min(remaining));
    if context.profile.payload.locality() == DataLocality::LocalOnly {
        tokio::time::timeout_at(
            queue_deadline,
            observe_local_server(state, turn, &context.profile.payload),
        )
        .await
        .map_err(|_| invalid("conversation_queue_timeout"))??;
    }
    let mut changes = state.subscriptions.observe_internal();
    let mut draining = state.drain_started_tx.subscribe();
    let admitted = loop {
        if tokio::time::Instant::now() >= queue_deadline {
            return Err(invalid("conversation_queue_timeout"));
        }
        let store = Arc::clone(&state.store);
        let cancelled = blocking(move || store.conversation_turn_cancelled(turn)).await?;
        if cancelled || *draining.borrow() {
            return Err(invalid("conversation_cancelled_before_dispatch"));
        }
        let step = tokio::time::timeout_at(queue_deadline, admit_once(state, turn))
            .await
            .map_err(|_| invalid("conversation_queue_timeout"))?;
        match step {
            Ok(Some(admitted)) => {
                if tokio::time::Instant::now() >= queue_deadline {
                    return Err(invalid("conversation_queue_timeout"));
                }
                break admitted;
            }
            Ok(None) | Err(StoreError::CapacityBlocked(_)) => {}
            Err(StoreError::RevisionConflict { .. }) => {
                tokio::task::yield_now().await;
                continue;
            }
            Err(error) => return Err(error),
        }
        tokio::select! {
         ()=tokio::time::sleep_until(queue_deadline)=>return Err(invalid("conversation_queue_timeout")),
         _=draining.changed()=>return Err(invalid("conversation_daemon_draining")),
         _=changes.changed()=>{},
        }
    };
    let sink = Sink {
        store: Arc::clone(&state.store),
        turn,
        model: context.profile.payload.model().into(),
        activity,
    };
    let execute = execute_admitted(state, &admitted, &sink);
    tokio::pin!(execute);
    loop {
        tokio::select! {
         biased;
         ()=tokio::time::sleep_until(deadline)=>return Err(invalid("conversation_generation_timeout")),
         result=&mut execute=>return result,
         _=draining.changed()=>return Err(invalid("conversation_daemon_draining")),
         _=changes.changed()=>{
          let store=Arc::clone(&state.store);
          if blocking(move||store.conversation_turn_cancelled(turn)).await?{
           return Err(invalid("conversation_cancelled_in_flight"));
          }
         },
        }
    }
}

async fn admit_once(
    state: &Arc<DaemonRuntimeState>,
    turn: Uuid,
) -> Result<Option<AdmittedConversationTurn>, StoreError> {
    let store = Arc::clone(&state.store);
    blocking(move || {
        store
            .admit_conversation_turn(turn, |snapshot, unit, budgets| {
                let mut inputs = crate::execution_scheduler::ExecutionSchedulingInputs::default();
                inputs.budgets.insert(unit, budgets);
                crate::execution_scheduler::decision_for_executor(
                    snapshot,
                    &mut inputs,
                    |selected| selected == unit,
                )
            })
            .map(|(admitted, _)| admitted)
    })
    .await
}

async fn observe_loopback_peer(
    payload: &unleash_protocol::SetProviderProfilePayload,
) -> Result<ObservedLoopbackPeer, StoreError> {
    let destination = payload
        .endpoint_destination()
        .map_err(|_| invalid("inference_locality_unknown"))?;
    let candidates = if destination.host() == "localhost" {
        vec![
            SocketAddr::new(
                IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                destination.port(),
            ),
            SocketAddr::new(
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
                destination.port(),
            ),
        ]
    } else {
        let ip: IpAddr = destination
            .host()
            .parse()
            .map_err(|_| invalid("inference_locality_unknown"))?;
        if !ip.is_loopback() {
            return Err(invalid("inference_locality_unknown"));
        }
        vec![SocketAddr::new(ip, destination.port())]
    };
    let observed = tokio::task::spawn_blocking(move || {
        SystemLoopbackPeerObserver.observe_loopback_peer(&candidates)
    })
    .await
    .map_err(|_| invalid("inference_locality_unknown"))?
    .map_err(invalid)?;

    Ok(observed)
}

fn peer_observation(
    observed: ObservedLoopbackPeer,
    now: unleash_domain::TimestampMs,
) -> Result<UserManagedLocalPeerObservation, StoreError> {
    let backend = match observed.identity.backend {
        unleash_platform::IdentityBackend::LinuxProcfs => "linux_procfs",
        unleash_platform::IdentityBackend::MacosProcPidinfo => "macos_proc_pidinfo",
        _ => return Err(invalid("inference_locality_unknown")),
    };
    let identity = observed.identity;
    let peer_observation = UserManagedLocalPeerObservation {
        endpoint: observed.endpoint,
        process: ProviderServiceProcessIdentity {
            pid: identity.pid,
            pgid: identity.pgid,
            owner_uid: identity.owner_uid,
            boot_identity: identity.boot_identity.as_str().into(),
            start_identity: identity.start_identity.as_str().into(),
        },
        identity_backend: backend.into(),
        executable_basename: observed.executable_basename,
        executable_digest: observed.executable_digest,
        observed_at_ms: now,
    };

    Ok(peer_observation)
}

async fn observe_local_server(
    state: &Arc<DaemonRuntimeState>,
    turn: Uuid,
    payload: &unleash_protocol::SetProviderProfilePayload,
) -> Result<(), StoreError> {
    let observed = observe_loopback_peer(payload).await?;
    let peer = peer_observation(observed, state.store.config().clock.now_ms())?;
    let store = Arc::clone(&state.store);
    blocking(move || store.bind_conversation_local_server(turn, peer)).await
}

enum Request {
    Local(Box<FrozenOllamaChatRequest>),
    Remote(Box<FrozenRemoteConversationRequest>),
}
impl Request {
    fn digest(&self) -> Result<unleash_domain::Sha256Digest, StoreError> {
        match self {
            Self::Local(r) => Ok(r.payload_digest()),
            Self::Remote(r) => r
                .payload_digest()
                .map_err(|_| invalid("conversation_request_digest")),
        }
    }
    fn resources(&self) -> Vec<unleash_action_broker::NormalizedResourceRef> {
        match self {
            Self::Local(r) => r.resources(),
            Self::Remote(r) => r.resources(),
        }
    }
    fn secrets(&self) -> Vec<unleash_domain::SecretRef> {
        match self {
            Self::Local(_) => vec![],
            Self::Remote(r) => r.secret_refs(),
        }
    }
    fn verb(&self) -> &'static str {
        match self {
            Self::Local(_) => "model.ollama.chat",
            Self::Remote(_) => "model.conversation.remote",
        }
    }
}
async fn prepare_request(
    state: &Arc<DaemonRuntimeState>,
    admitted: &AdmittedConversationTurn,
) -> Result<Request, StoreError> {
    let context = &admitted.context;
    let mut messages: Vec<ConversationMessage> = Vec::new();
    for message in &context.messages {
        let role = match message.role.as_str() {
            "user" => ConversationRole::User,
            "assistant" => ConversationRole::Assistant,
            _ => return Err(invalid("conversation_role_invalid")),
        };
        if let Some(prior) = messages.last_mut().filter(|prior| prior.role == role) {
            prior.content.push_str("\n\n");
            prior.content.push_str(&message.content);
        } else {
            messages.push(ConversationMessage {
                role,
                content: message.content.clone(),
            });
        }
    }
    let history =
        ConversationHistory::new(messages).map_err(|_| invalid("conversation_context_bounds"))?;
    let remaining = u64::try_from(
        context
            .deadline_ms
            .as_i64()
            .saturating_sub(state.store.config().clock.now_ms().as_i64()),
    )
    .map_err(|_| invalid("conversation_deadline"))?
    .min(60_000);
    if remaining < 2 {
        return Err(invalid("conversation_deadline"));
    }
    let limits = ConversationLimits {
        connect_ms: context
            .profile
            .payload
            .limits()
            .connect_timeout_ms
            .min(remaining - 1),
        total_ms: remaining,
        load_ms: context.profile.payload.limits().load_timeout_ms,
        first_token_ms: context.profile.payload.limits().first_token_timeout_ms,
        generation_ms: context.profile.payload.limits().generation_timeout_ms,
        output_tokens: context.max_output_tokens,
    };
    let profile = ProfileRef::new(
        &context.profile.profile_id.to_string(),
        context.profile.profile_version,
        context.profile_digest,
    )
    .map_err(|_| invalid("conversation_profile"))?;
    let payload = &context.profile.payload;
    if payload.locality() == DataLocality::LocalOnly {
        return prepare_local_request(state, admitted, profile, &history, limits).await;
    }
    prepare_remote_request(payload, profile, &history, limits)
}

async fn prepare_local_request(
    state: &Arc<DaemonRuntimeState>,
    admitted: &AdmittedConversationTurn,
    profile: ProfileRef,
    history: &ConversationHistory,
    limits: ConversationLimits,
) -> Result<Request, StoreError> {
    let context = &admitted.context;
    let payload = &context.profile.payload;
    let destination = payload
        .endpoint_destination()
        .map_err(|_| invalid("conversation_endpoint"))?;
    if payload.provider_kind() != ProviderKind::Ollama
        || payload.dialect().kind != ProviderDialectKind::OllamaChat
        || !matches!(payload.auth(), ProviderAuthentication::None)
    {
        return Err(invalid("inference_locality_unknown"));
    }
    let observed = observe_loopback_peer(payload).await?;
    let peer = unleash_model_router::connect_transport::OwnedLoopbackPeer::new(
        observed.endpoint,
        observed.identity.clone(),
    )
    .map_err(|_| invalid("inference_locality_unknown"))?;
    let endpoint = destination
        .user_managed_local_ollama_chat_endpoint()
        .ok_or_else(|| invalid("inference_locality_unknown"))?;
    let show_endpoint = destination
        .user_managed_local_ollama_show_endpoint()
        .ok_or_else(|| invalid("inference_locality_unknown"))?;
    let show = unleash_model_router::ollama_transport::verify_local_ollama_show(
        &show_endpoint,
        observed.endpoint,
        payload.model(),
        Duration::from_millis(limits.connect_ms.min(5_000)),
    )
    .await
    .map_err(|_| invalid("inference_locality_unknown"))?;
    let identity = observed.identity.clone();
    let peer_observation = peer_observation(observed, state.store.config().clock.now_ms())?;
    let store = Arc::clone(&state.store);
    let turn = admitted.turn_id;
    let evidence = blocking(move || {
        store.adopt_conversation_local_attestation(
            turn,
            peer_observation,
            UserManagedLocalShowEvidence {
                show_endpoint: show.show_endpoint,
                response_digest: show.response_digest,
            },
        )
    })
    .await?;
    let placement = unleash_protocol::provider_probe::OllamaChatPlacement {
        endpoint,
        boot_identity: identity.boot_identity.as_str().into(),
        process_id: identity.pid,
        process_start_identity: identity.start_identity.as_str().into(),
        evidence_digest: evidence,
        admission_digest: canonical_sha256(
            &serde_json::json!({"invocation_id":context.invocation_id,"attempt_id":admitted.admission.attempt_id,"reservation_id":admitted.admission.reservation_id,"fence":admitted.admission.lease.fence}),
        )?,
        valid_until_ms: context.deadline_ms,
    };
    FrozenOllamaChatRequest::from_conversation(
        &placement,
        profile,
        peer,
        payload.model(),
        history,
        limits,
    )
    .map(|request| Request::Local(Box::new(request)))
    .map_err(|_| invalid("conversation_local_request_invalid"))
}

fn enforce_remote_env_policies(
    payload: &unleash_protocol::SetProviderProfilePayload,
    endpoint: &str,
    provider: &str,
) -> Result<(), StoreError> {
    if unleash_model_router::transport::is_airgap_local_only_env()
        && payload.effective_placement_class() == unleash_protocol::PlacementClass::ExternalCloud
    {
        return Err(invalid("airgap_external_cloud_forbidden"));
    }
    if unleash_model_router::transport::is_openrouter_free_only_env() {
        let provider_label = if payload.provider_kind() == ProviderKind::Openrouter {
            "openrouter"
        } else {
            provider
        };
        unleash_model_router::transport::enforce_openrouter_free_only_str(
            endpoint,
            provider_label,
            payload.model(),
            true,
        )
        .map_err(|_| invalid("openrouter_free_only_model_required"))?;
    }
    Ok(())
}

fn prepare_remote_request(
    payload: &unleash_protocol::SetProviderProfilePayload,
    profile: ProfileRef,
    history: &ConversationHistory,
    limits: ConversationLimits,
) -> Result<Request, StoreError> {
    let destination = payload
        .endpoint_destination()
        .map_err(|_| invalid("conversation_endpoint"))?;
    let (dialect, provider) = match payload.dialect().kind {
        ProviderDialectKind::OpenaiResponses => (ConversationDialect::OpenaiResponses, "openai"),
        ProviderDialectKind::AnthropicMessages => {
            (ConversationDialect::AnthropicMessages, "anthropic")
        }
        ProviderDialectKind::OpenaiChatCompletions => (
            ConversationDialect::OpenaiChatCompletions,
            "openai-compatible",
        ),
        ProviderDialectKind::GoogleGeminiNative => (
            ConversationDialect::GoogleGeminiNative,
            if payload.provider_kind() == ProviderKind::GoogleVertex {
                "google-vertex"
            } else {
                "google-gemini"
            },
        ),
        _ => return Err(invalid("conversation_dialect_unsupported")),
    };
    let (secret, custom_header) = match payload.auth() {
        ProviderAuthentication::None => (None, None),
        ProviderAuthentication::SecretRef { secret_ref } => (Some(secret_ref.clone()), None),
        ProviderAuthentication::CustomHeader {
            header_name,
            secret_ref,
        } => (Some(secret_ref.clone()), Some(header_name.clone())),
        _ => return Err(invalid("conversation_auth_unsupported")),
    };
    let endpoint = match dialect {
        ConversationDialect::OpenaiResponses => destination.remote_dialect_endpoint(
            unleash_protocol::provider_probe::RemoteProbeDialect::OpenaiResponses,
        ),
        ConversationDialect::AnthropicMessages => destination.remote_dialect_endpoint(
            unleash_protocol::provider_probe::RemoteProbeDialect::AnthropicMessages,
        ),
        ConversationDialect::OpenaiChatCompletions => {
            destination.remote_chat_completions_endpoint()
        }
        ConversationDialect::GoogleGeminiNative => destination.remote_dialect_endpoint_for_model(
            unleash_protocol::provider_probe::RemoteProbeDialect::GoogleGeminiNative,
            payload.model(),
        ),
    }
    .ok_or_else(|| invalid("conversation_remote_request_invalid"))?;
    enforce_remote_env_policies(payload, &endpoint, provider)?;
    let mut request = FrozenRemoteConversationRequest::new(
        &endpoint,
        provider,
        dialect,
        payload.model(),
        profile,
        secret,
        payload.locality(),
        history,
        limits,
    )
    .map_err(|_| invalid("conversation_remote_request_invalid"))?
    .with_placement(payload.effective_placement_class())
    .map_err(|_| invalid("conversation_remote_request_invalid"))?;
    if let Some(enable_thinking) = payload.enable_thinking() {
        request = request
            .with_enable_thinking(enable_thinking)
            .map_err(|_| invalid("conversation_remote_request_invalid"))?;
    }
    if let Some(header_name) = custom_header {
        request = request
            .with_custom_auth_header(header_name)
            .map_err(|_| invalid("conversation_remote_request_invalid"))?;
    } else if dialect == ConversationDialect::GoogleGeminiNative
        && payload.provider_kind() == ProviderKind::GoogleVertex
    {
        request = request.with_bearer_auth(true);
    }
    if let Some(tls) = payload.tls().filter(|cfg| !cfg.is_empty()) {
        request = request.with_tls_config(tls.clone());
    }
    if !payload.extra_headers().is_empty() {
        request = request
            .with_extra_headers(payload.extra_headers().clone())
            .map_err(|_| invalid("conversation_remote_request_invalid"))?;
    }
    Ok(Request::Remote(Box::new(request)))
}
fn text_only_authority(
    admitted: &AdmittedConversationTurn,
    request: &Request,
    isolation: IsolationMode,
    fence: LineageFence,
    digest: unleash_domain::Sha256Digest,
) -> Result<(ActionIntent, unleash_action_broker::EffectiveAuthority), StoreError> {
    let context = &admitted.context;
    let attempt = admitted
        .admission
        .attempt_id
        .ok_or_else(|| invalid("conversation_attempt_missing"))?;
    let intent = ActionIntent {
        action_id: context.action_id,
        subject: ActionSubject::new_invocation(
            context.principal_id.clone(),
            format!("receipt:{}", admitted.receipt_id),
            context.invocation_id,
            attempt,
            Some(context.agent_id),
            None,
            None,
        )
        .map_err(|_| invalid("conversation_subject"))?,
        project_id: context.project_id,
        verb: request.verb().into(),
        resource_refs: request.resources(),
        payload_digest: digest,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::new(context.scope_revision),
        policy_revision: Revision::new(context.policy_revision),
        lineage_fence: fence,
        action_deadline: context.deadline_ms,
        isolation_requirements: if isolation == IsolationMode::Strict {
            IsolationRequirements::strict_default()
        } else {
            IsolationRequirements::standard_unconfined()
        },
        secret_refs: request.secrets(),
        provenance: ActionProvenance::EngineInternal,
    };
    let destination = context
        .profile
        .payload
        .endpoint_destination()
        .map_err(|_| invalid("conversation_endpoint"))?;
    let authority = compute_effective_authority(
        context.project_id,
        Revision::new(context.policy_revision),
        Revision::new(context.scope_revision),
        &[AuthorityLayer {
            layer_name: "conversation_text_only".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([request.verb().into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![]),
            allowed_network_hosts: Some(BTreeSet::from([destination.host().into()])),
            allowed_secret_refs: Some(
                intent
                    .secret_refs
                    .iter()
                    .map(|s| s.as_opaque_str().into())
                    .collect(),
            ),
            model_policy: context.model_policy,
            data_locality: context.profile.payload.locality(),
            isolation_mode: isolation,
            require_action_isolation: isolation == IsolationMode::Strict,
            max_scope_kind: if context.project_id.is_some() {
                ScopeKind::Project
            } else {
                ScopeKind::Global
            },
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );

    Ok((intent, authority))
}

async fn execute_admitted(
    state: &Arc<DaemonRuntimeState>,
    admitted: &AdmittedConversationTurn,
    sink: &Sink,
) -> Result<(), StoreError> {
    let request = prepare_request(state, admitted).await?;
    let context = &admitted.context;
    let digest = request.digest()?;
    let store = Arc::clone(&state.store);
    let turn = admitted.turn_id;
    blocking(move || store.bind_conversation_request(turn, digest)).await?;
    let store = Arc::clone(&state.store);
    let project = context.project_id;
    let policy = blocking(move || store.read_policy_summary(project)).await?;
    if unleash_store::policies_secrets::engaged_policy_digest(&policy)?
        != context.security_policy_digest
    {
        return Err(invalid("conversation_policy_changed"));
    }
    let isolation = match policy.effective_isolation_mode {
        PolicyIsolationMode::Standard => IsolationMode::Standard,
        PolicyIsolationMode::Strict => IsolationMode::Strict,
    };
    let fence = LineageFence::new(
        context.authority_generation,
        context.daemon_epoch,
        admitted.admission.lease.fence,
    );
    let (intent, authority) = text_only_authority(admitted, &request, isolation, fence, digest)?;
    let broker = crate::guard_runtime::build_action_broker_for_executor(
        crate::guard_runtime::ExecutorBrokerSpec {
            state,
            project_id: context.project_id,
            policy_revision: Revision::new(context.policy_revision),
            scope_revision: Revision::new(context.scope_revision),
            policy_digest: context.security_policy_digest,
            isolation_mode: isolation,
            fence,
            guard_config: policy.guard_config.as_ref(),
            isolation_probe: Arc::new(HostIsolationProbe),
            journal: Arc::new(crate::broker_journal::SqliteBrokerJournal::new(state)),
            canaries_to_redact: vec![],
            allow_async_approval: false,
        },
    )
    .await
    .map_err(|_| invalid("conversation_guard_unavailable"))?;
    let decision = match broker
        .authorize_action(intent, &authority)
        .await
        .map_err(|_| invalid("conversation_authorization_refused"))?
    {
        AuthorizationOutcome::Authorized(decision) => decision,
        AuthorizationOutcome::ApprovalRequired { .. } => {
            return Err(invalid("conversation_human_approval_required"));
        }
    };
    let secrets = unleash_action_broker::PlatformKeyringSecretStore::new(Arc::clone(
        &state.provider_transport.keyring,
    ));
    let dispatch = BrokerDispatch {
        broker: &broker,
        action: decision.action_id,
        decision: &decision.decision_ref,
        fence,
        authority: &authority,
        clock: Arc::clone(&state.store.config().clock),
        secrets: &secrets,
    };
    match request {
        Request::Local(request) => {
            let execution =
                unleash_model_router::ollama_transport::execute(*request, dispatch, sink)
                    .await
                    .map_err(|_| invalid("conversation_local_exchange_failed"))?;
            classify_local_execution(&execution)?;
        }
        Request::Remote(request) => {
            let execution = unleash_model_router::conversation_transport::execute_remote(
                *request, dispatch, sink,
            )
            .await
            .map_err(|_| invalid("conversation_remote_exchange_failed"))?;
            classify_remote_execution(&execution)?;
        }
    }
    Ok(())
}

fn classify_local_execution(
    execution: &unleash_model_router::ollama_transport::OllamaChatExecution,
) -> Result<(), StoreError> {
    match &execution.receipt {
        Ok(receipt) if receipt.state == unleash_domain::ActionState::ObservedSuccess => Ok(()),
        Ok(receipt) if receipt.state == unleash_domain::ActionState::OutcomeUnknown => {
            Err(invalid("conversation_local_outcome_unknown"))
        }
        Ok(receipt) => {
            tracing::warn!(
                action_state = ?receipt.state,
                "Local Ollama conversation exchange returned non-success receipt"
            );
            Err(invalid("conversation_local_provider_failed"))
        }
        Err(unleash_action_broker::ActionBrokerError::OutcomeUnknown { .. }) => {
            tracing::warn!("Local Ollama conversation broker execution ended outcome_unknown");
            Err(invalid("conversation_local_outcome_unknown"))
        }
        Err(err) => {
            tracing::warn!(%err, "Local Ollama conversation broker execution failed");
            Err(invalid("conversation_local_provider_failed"))
        }
    }
}

fn classify_remote_execution(
    execution: &unleash_model_router::conversation_transport::ConversationExecution,
) -> Result<(), StoreError> {
    if execution.rate_limited.is_some() {
        tracing::warn!(
            rate_limited = ?execution.rate_limited,
            "Remote conversation rate-limited by provider"
        );
        return Err(invalid("conversation_rate_limited"));
    }
    if let Some(refusal) = execution.refusal {
        tracing::warn!(
            status = refusal.status,
            reason = refusal.refusal.reason(),
            "Remote conversation refused by provider"
        );
        return Err(invalid(refusal.refusal.reason()));
    }
    match &execution.receipt {
        Ok(receipt) if receipt.state == unleash_domain::ActionState::ObservedSuccess => Ok(()),
        Ok(receipt) if receipt.state == unleash_domain::ActionState::OutcomeUnknown => {
            Err(invalid("conversation_remote_outcome_unknown"))
        }
        Ok(receipt) => {
            tracing::warn!(
                action_state = ?receipt.state,
                "Remote conversation exchange returned non-success receipt"
            );
            Err(invalid("conversation_remote_provider_failed"))
        }
        Err(unleash_action_broker::ActionBrokerError::OutcomeUnknown { .. }) => {
            tracing::warn!("Remote conversation broker execution ended outcome_unknown");
            Err(invalid("conversation_remote_outcome_unknown"))
        }
        Err(err) => {
            tracing::warn!(%err, "Remote conversation broker execution failed");
            Err(invalid("conversation_remote_provider_failed"))
        }
    }
}
struct Sink {
    store: Arc<UnleashStore>,
    turn: Uuid,
    model: String,
    activity: Arc<BrokerActivityGuard>,
}
impl OllamaChatObservationPort for Sink {
    fn persist<'a>(
        &'a self,
        observation: &'a OllamaChatObservation,
        outcome: &'a OllamaOutcome,
    ) -> BoxFuture<'a, Result<(), OllamaChatError>> {
        Box::pin(async move {
            let (terminal, text, input, output) = match outcome {
                OllamaOutcome::Completed {
                    text, tools, usage, ..
                } if tools.is_empty() => ("complete", text.clone(), usage.input, usage.output),
                OllamaOutcome::Truncated { usage, .. } => {
                    ("truncated", String::new(), usage.input, usage.output)
                }
                _ => ("invalid_contract", String::new(), None, None),
            };
            let retained = ConversationResponseObservation {
                text,
                terminal: terminal.into(),
                reported_model: Some(self.model.clone()),
                observed_locality: DataLocality::LocalOnly,
                input_tokens: input,
                output_tokens: output,
                outcome_digest: observation.outcome_digest,
                dispatch_id: observation.dispatch_id,
                observed_at_ms: observation.observed_at_ms,
            };
            let store = Arc::clone(&self.store);
            let turn = self.turn;
            let activity = Arc::clone(&self.activity);
            blocking(move || {
                let _activity = activity;
                store.record_conversation_response(turn, retained)
            })
            .await
            .map_err(|_| OllamaChatError::Unavailable)
        })
    }
}
impl ConversationObservationPort for Sink {
    fn persist<'a>(
        &'a self,
        observation: &'a ConversationObservation,
        outcome: &'a ConversationOutcome,
    ) -> BoxFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            let retained = ConversationResponseObservation {
                text: outcome.text.clone(),
                terminal: serde_json::to_value(outcome.terminal)
                    .map_err(|_| TransportError::Digest)?
                    .as_str()
                    .ok_or(TransportError::InvalidRequest)?
                    .into(),
                reported_model: outcome.reported_model.clone(),
                observed_locality: outcome.locality,
                input_tokens: outcome.usage.as_ref().and_then(|u| u.input),
                output_tokens: outcome.usage.as_ref().and_then(|u| u.output),
                outcome_digest: observation.outcome_digest,
                dispatch_id: observation.dispatch_id,
                observed_at_ms: observation.observed_at_ms,
            };
            let store = Arc::clone(&self.store);
            let turn = self.turn;
            let activity = Arc::clone(&self.activity);
            blocking(move || {
                let _activity = activity;
                store.record_conversation_response(turn, retained)
            })
            .await
            .map_err(|_| TransportError::InvalidRequest)
        })
    }
}

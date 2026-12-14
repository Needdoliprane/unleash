// SPDX-License-Identifier: Apache-2.0
use super::timing::PhaseClock;
use super::{
    ActionId, BoxFuture, ConversationDialect, ConversationExecution, ConversationObservation,
    ConversationObservationPort, ConversationResult, DispatchId, FrozenRemoteConversationRequest,
    MAX_CONVERSATION_RESPONSE_BYTES, REMOTE_CONVERSATION_VERB, Sha256Digest, TransportError,
    canonical_sha256,
};
use crate::provider_answer::{ProviderAnswer, RefusedByProvider, classify_provider_answer};
use crate::transport::{
    BrokerDispatch, RateLimited, https_client_builder_without_read_timeout,
    is_allowed_gemini_query, parse_retry_after,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::time::Instant;
use unleash_action_broker::{
    ActionExecutionFailure, ActionExecutionResult, ActionExecutorPort, ActionIntent,
    AuthorizationDecision, EffectsClass, ExecutorKind, ResolvedSecret,
};
use unleash_domain::{ActionState, ClockPort};
use unleash_protocol::PlacementClass;
use zeroize::Zeroizing;

/// Execute once through the caller's durable action broker.
/// # Errors
/// Returns an error for an invalid frozen identity or unavailable result staging.
/// # Cancellation safety
/// Dropping this future after dispatch leaves an unknown issue for durable reconciliation.
/// Neither cancellation nor timeout retries a model request.
pub async fn execute_remote(
    request: FrozenRemoteConversationRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn ConversationObservationPort,
) -> Result<ConversationExecution, TransportError> {
    execute_inner(
        request,
        dispatch,
        port,
        #[cfg(test)]
        None,
    )
    .await
}
#[cfg(test)]
pub(super) async fn execute_fixture(
    request: FrozenRemoteConversationRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn ConversationObservationPort,
    ca: reqwest::Certificate,
) -> Result<ConversationExecution, TransportError> {
    execute_inner(request, dispatch, port, Some(ca)).await
}
async fn execute_inner(
    request: FrozenRemoteConversationRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn ConversationObservationPort,
    #[cfg(test)] ca: Option<reqwest::Certificate>,
) -> Result<ConversationExecution, TransportError> {
    let digest = request.payload_digest()?;
    let executor = RemoteExecutor {
        request,
        action: dispatch.action,
        digest,
        clock: dispatch.clock,
        port,
        consumed: AtomicBool::new(false),
        staged: Mutex::new(None),
        refusal: Mutex::new(None),
        rate_limited: Mutex::new(None),
        #[cfg(test)]
        ca,
    };
    let receipt = dispatch
        .broker
        .execute_authorized(
            dispatch.action,
            dispatch.decision,
            dispatch.fence,
            dispatch.authority,
            &executor,
            dispatch.secrets,
        )
        .await;
    let mut slot = executor
        .staged
        .lock()
        .map_err(|_| TransportError::StagingUnavailable)?;
    let result = if let (Ok(receipt), Some(staged)) = (&receipt, slot.as_ref()) {
        if receipt.state == ActionState::ObservedSuccess
            && receipt.action_id == staged.observation.action_id
            && receipt.dispatch_id == staged.observation.dispatch_id
            && receipt.output_digest == Some(staged.observation.outcome_digest)
        {
            slot.take()
        } else {
            None
        }
    } else {
        None
    };
    let refusal = *executor
        .refusal
        .lock()
        .map_err(|_| TransportError::StagingUnavailable)?;
    let rate_limited = *executor
        .rate_limited
        .lock()
        .map_err(|_| TransportError::StagingUnavailable)?;
    Ok(ConversationExecution {
        receipt,
        result,
        refusal,
        rate_limited,
    })
}
fn apply_extra_headers(
    builder: reqwest::ClientBuilder,
    extra_headers: &std::collections::BTreeMap<String, String>,
) -> Result<reqwest::ClientBuilder, ()> {
    if extra_headers.is_empty() {
        return Ok(builder);
    }
    let mut headers = reqwest::header::HeaderMap::new();
    for (raw_name, raw_val) in extra_headers {
        if unleash_protocol::is_forbidden_extra_header_name(raw_name) {
            return Err(());
        }
        let name = reqwest::header::HeaderName::from_bytes(raw_name.as_bytes()).map_err(|_| ())?;
        let val = reqwest::header::HeaderValue::from_str(raw_val).map_err(|_| ())?;
        headers.insert(name, val);
    }
    Ok(builder.default_headers(headers))
}

struct RemoteExecutor<'a> {
    request: FrozenRemoteConversationRequest,
    action: ActionId,
    digest: Sha256Digest,
    clock: Arc<dyn ClockPort>,
    port: &'a dyn ConversationObservationPort,
    consumed: AtomicBool,
    staged: Mutex<Option<ConversationResult>>,
    refusal: Mutex<Option<RefusedByProvider>>,
    rate_limited: Mutex<Option<RateLimited>>,
    #[cfg(test)]
    ca: Option<reqwest::Certificate>,
}
impl RemoteExecutor<'_> {
    fn bound_invariants(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> bool {
        intent.action_id == self.action
            && decision.action_id == self.action
            && intent.payload_digest == self.digest
            && decision.payload_digest == self.digest
            && intent.scope_revision == decision.scope_revision
            && intent.policy_revision == decision.policy_revision
            && intent.effects_class == EffectsClass::ModelDispatch
            && intent.verb == REMOTE_CONVERSATION_VERB
            && decision.executor == ExecutorKind::Unleash
            && intent.resource_refs == self.request.resources()
            && intent.secret_refs == self.request.secret_refs()
            && secrets.len() == self.request.secret_refs().len()
    }
    fn bound(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> bool {
        self.bound_invariants(intent, decision, secrets)
            && self.clock.now_ms() < intent.action_deadline
            && decision.expiry.is_none_or(|v| self.clock.now_ms() < v)
    }
    fn build_http_client(&self, budget: u64) -> Result<reqwest::Client, ()> {
        let mut builder = https_client_builder_without_read_timeout(budget).connect_timeout(
            Duration::from_millis(self.request.limits.connect_ms.min(budget)),
        );
        if let Some(ref tls) = self.request.tls {
            builder = crate::tls::apply_provider_tls_to_builder(builder, tls).map_err(|_| ())?;
        }
        builder = apply_extra_headers(builder, &self.request.extra_headers)?;
        if self.request.placement == PlacementClass::SelfHostedPrivate {
            builder = builder.dns_resolver(Arc::new(crate::tls::PlacementAwareDnsResolver {
                placement: PlacementClass::SelfHostedPrivate,
                allow_loopback_for_tests: cfg!(test),
            }));
        }
        #[cfg(test)]
        let builder = if let Some(ca) = &self.ca {
            builder.tls_certs_only([ca.clone()])
        } else {
            builder
        };
        builder.build().map_err(|_| ())
    }
    async fn run(
        &self,
        dispatch_id: DispatchId,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> Result<ActionExecutionResult, ActionExecutionFailure> {
        let denied = || ActionExecutionFailure::ConfirmedFailureNoEffect {
            dispatch_id,
            reason: "conversation_request_binding_rejected".into(),
        };
        let unknown = || ActionExecutionFailure::OutcomeUnknown {
            dispatch_id,
            reason: "conversation_transport_outcome_unknown".into(),
        };
        if !self.bound(intent, decision, secrets) {
            return Err(denied());
        }
        if self.consumed.swap(true, Ordering::SeqCst) {
            return Err(unknown());
        }
        let deadline = decision
            .expiry
            .map_or(intent.action_deadline.as_i64(), |expiry| {
                expiry.as_i64().min(intent.action_deadline.as_i64())
            });
        let remaining = deadline
            .checked_sub(self.clock.now_ms().as_i64())
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v > 0)
            .ok_or_else(denied)?;
        let budget = remaining.min(self.request.limits.total_ms);
        let started = Instant::now();
        let total_deadline = started
            .checked_add(Duration::from_millis(budget))
            .ok_or_else(unknown)?;
        let mut credential = None;
        if let Some(secret) = secrets.first() {
            if secret.expose_for_transport().is_empty() {
                return Err(denied());
            }
            let raw_secret = secret.expose_for_transport();
            let value = Zeroizing::new(if self.request.custom_auth_header.is_some() {
                raw_secret.to_owned()
            } else {
                match self.request.dialect {
                    ConversationDialect::AnthropicMessages => raw_secret.to_owned(),
                    ConversationDialect::GoogleGeminiNative => {
                        if self.request.use_bearer_auth == Some(true) {
                            format!("Bearer {raw_secret}")
                        } else {
                            raw_secret.to_owned()
                        }
                    }
                    ConversationDialect::OpenaiResponses
                    | ConversationDialect::OpenaiChatCompletions => {
                        if self.request.use_bearer_auth == Some(false) {
                            raw_secret.to_owned()
                        } else {
                            format!("Bearer {raw_secret}")
                        }
                    }
                }
            });
            let mut header =
                reqwest::header::HeaderValue::from_str(value.as_str()).map_err(|_| denied())?;
            header.set_sensitive(true);
            credential = Some(header);
        }
        let client = self.build_http_client(budget).map_err(|()| denied())?;
        // Reqwest exposes no connect-complete or load-complete event here. The
        // opaque startup ceiling includes connection and headers from POST invocation.
        let phase = PhaseClock::new(self.request.limits, total_deadline).map_err(|()| unknown())?;
        let persisted = AtomicBool::new(false);
        phase
            .bound_before_commit(
                &persisted,
                self.exchange(
                    dispatch_id,
                    intent,
                    decision,
                    secrets,
                    client,
                    credential,
                    started,
                    &phase,
                    &persisted,
                ),
            )
            .await
            .map_err(|()| unknown())?
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "Explicit authorization is revalidated at the result boundary"
    )]
    #[allow(
        clippy::too_many_lines,
        reason = "One linear exchange retains the authorization, observation and persistence boundary"
    )]
    async fn exchange(
        &self,
        dispatch_id: DispatchId,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
        client: reqwest::Client,
        credential: Option<reqwest::header::HeaderValue>,
        started: Instant,
        phase: &PhaseClock,
        persisted: &AtomicBool,
    ) -> Result<ActionExecutionResult, ActionExecutionFailure> {
        let unknown = || ActionExecutionFailure::OutcomeUnknown {
            dispatch_id,
            reason: "conversation_transport_outcome_unknown".into(),
        };
        if self.request.dialect == ConversationDialect::GoogleGeminiNative
            && !is_allowed_gemini_query(&self.request.endpoint)
        {
            return Err(ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id,
                reason: "gemini_secret_query_forbidden".into(),
            });
        }
        let mut request = client
            .post(self.request.endpoint.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(self.request.encoded.clone());
        if self.request.dialect == ConversationDialect::AnthropicMessages {
            request = request.header(
                "anthropic-version",
                crate::anthropic_transport::ANTHROPIC_VERSION,
            );
        }
        if let Some(credential) = credential {
            if let Some(ref custom_header) = self.request.custom_auth_header {
                let name = reqwest::header::HeaderName::from_bytes(custom_header.as_bytes())
                    .map_err(|_| unknown())?;
                request = request.header(name, credential);
            } else {
                match self.request.dialect {
                    ConversationDialect::AnthropicMessages => {
                        request = request.header("x-api-key", credential);
                    }
                    ConversationDialect::GoogleGeminiNative => {
                        if self.request.use_bearer_auth == Some(true) {
                            request = request.header(reqwest::header::AUTHORIZATION, credential);
                        } else {
                            request = request.header("x-goog-api-key", credential);
                        }
                    }
                    ConversationDialect::OpenaiResponses
                    | ConversationDialect::OpenaiChatCompletions => {
                        request = request.header(reqwest::header::AUTHORIZATION, credential);
                    }
                }
            }
        }
        let mut response = request.send().await.map_err(|_| unknown())?;
        let status = response.status().as_u16();
        if status == 429 {
            *self.rate_limited.lock().map_err(|_| unknown())? = Some(RateLimited {
                action_id: self.action,
                dispatch_id,
                retry_after: parse_retry_after(response.headers()),
            });
            return Err(unknown());
        }
        if let ProviderAnswer::Refused { refusal, status } = classify_provider_answer(status) {
            *self.refusal.lock().map_err(|_| unknown())? = Some(RefusedByProvider {
                action_id: self.action,
                dispatch_id,
                status,
                refusal,
            });
            return Err(ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id,
                reason: refusal.reason().into(),
            });
        }
        if !response.status().is_success() {
            return Err(unknown());
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"));
        if !content_type
            || response
                .content_length()
                .is_some_and(|v| v > MAX_CONVERSATION_RESPONSE_BYTES as u64)
        {
            return Err(unknown());
        }
        let provider_request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .filter(|v| {
                !v.is_empty()
                    && v.len() <= 256
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
                    && !secrets.iter().any(|s| v.contains(s.expose_for_transport()))
            })
            .map(str::to_owned);
        let mut received = Vec::new();
        let mut progress =
            super::decoder::ProgressDecoder::new(self.request.dialect).map_err(|_| unknown())?;
        while let Some(chunk) = response.chunk().await.map_err(|_| unknown())? {
            if received.len().saturating_add(chunk.len()) > MAX_CONVERSATION_RESPONSE_BYTES {
                return Err(unknown());
            }
            phase.ensure_live().map_err(|()| unknown())?;
            progress.push(&chunk).map_err(|_| unknown())?;
            phase.ensure_live().map_err(|()| unknown())?;
            if progress.observed_content() {
                phase.content_observed().map_err(|()| unknown())?;
            }
            received.extend_from_slice(&chunk);
        }
        drop(progress);
        phase.ensure_live().map_err(|()| unknown())?;
        let outcome =
            super::decoder::decode(self.request.dialect, &received).map_err(|_| unknown())?;
        let outcome_digest = canonical_sha256(&outcome).map_err(|_| unknown())?;
        let observation = ConversationObservation {
            action_id: self.action,
            dispatch_id,
            request_digest: self.digest,
            response_digest: Sha256Digest::from_bytes(&received),
            outcome_digest,
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            observed_at_ms: self.clock.now_ms(),
        };
        phase.ensure_live().map_err(|()| unknown())?;
        if !self.bound(intent, decision, secrets) {
            return Err(unknown());
        }
        // Persistence belongs to the durable runtime, never to this in-memory staging area.
        self.port
            .persist(&observation, &outcome)
            .await
            .map_err(|_| unknown())?;
        persisted.store(true, Ordering::SeqCst);
        if !self.bound_invariants(intent, decision, secrets) {
            return Err(unknown());
        }
        let observed_at_ms = observation.observed_at_ms;
        let mut slot = self.staged.lock().map_err(|_| unknown())?;
        if slot.is_some() {
            return Err(unknown());
        }
        *slot = Some(ConversationResult {
            observation,
            outcome,
        });
        Ok(ActionExecutionResult {
            dispatch_id,
            provider_request_id,
            output_digest: outcome_digest,
            observed_at_ms,
        })
    }
}
impl ActionExecutorPort for RemoteExecutor<'_> {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(self.run(dispatch_id, intent, decision, secrets))
    }
}

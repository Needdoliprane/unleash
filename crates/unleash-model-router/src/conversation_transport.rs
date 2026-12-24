// SPDX-License-Identifier: Apache-2.0
//! Bounded conversational requests. Admission and placement authority belong to the caller.
//! No tools, continuation identifiers, model retry or provider fallback are supported.
mod decoder;
mod remote;
pub(crate) mod timing;
use crate::transport::{ProfileRef, TransportError, parse_https_gemini_route, parse_https_route};
pub use remote::execute_remote;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use unleash_action_broker::{ActionBrokerError, ActionReceipt, BoxFuture, NormalizedResourceRef};
use unleash_domain::{ActionId, DataLocality, DispatchId, SecretRef, Sha256Digest, TimestampMs};
use unleash_protocol::{PlacementClass, ProviderTlsConfig, canonical_sha256, canonicalize_to_vec};

/// Exact broker verb for every remote conversational dialect.
pub const REMOTE_CONVERSATION_VERB: &str = "model.conversation.remote";
/// Aggregate UTF-8 content budget before native JSON encoding.
pub const MAX_CONVERSATION_BYTES: usize = 65_536;
/// Per-attempt response body ceiling.
pub const MAX_CONVERSATION_RESPONSE_BYTES: usize = 1_048_576;
/// A role accepted in explicit conversational history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationRole {
    /// User input.
    User,
    /// Previously observed assistant output.
    Assistant,
}
/// A single history item; content is never interpreted as an action.
#[derive(Debug, Clone, Serialize)]
pub struct ConversationMessage {
    /// Native message role.
    pub role: ConversationRole,
    /// Plain text content.
    pub content: String,
}
/// Validated, explicit history whose final item is a user turn.
pub struct ConversationHistory {
    messages: Vec<ConversationMessage>,
}
impl fmt::Debug for ConversationHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConversationHistory")
            .field("messages", &self.messages.len())
            .finish()
    }
}
impl ConversationHistory {
    /// Validate alternating, nonempty user/assistant turns and aggregate memory bounds.
    /// # Errors
    /// Rejects empty history, more than 64 items, unsupported ordering or content over 64 KiB.
    pub fn new(messages: Vec<ConversationMessage>) -> Result<Self, TransportError> {
        let bytes = messages
            .iter()
            .try_fold(0usize, |n, m| n.checked_add(m.content.len()))
            .ok_or(TransportError::InvalidRequest)?;
        if messages.is_empty()
            || messages.len() > 64
            || bytes > MAX_CONVERSATION_BYTES
            || messages.iter().enumerate().any(|(i, m)| {
                m.content.trim().is_empty()
                    || m.role
                        != if i % 2 == 0 {
                            ConversationRole::User
                        } else {
                            ConversationRole::Assistant
                        }
            })
            || messages
                .last()
                .is_none_or(|m| m.role != ConversationRole::User)
        {
            return Err(TransportError::InvalidRequest);
        }
        Ok(Self { messages })
    }
    /// Explicit messages in their original order.
    pub fn messages(&self) -> &[ConversationMessage] {
        &self.messages
    }
    /// Native Ollama request without tool definitions.
    /// # Errors
    /// Rejects invalid model identity or limits before any connection.
    pub fn ollama_body(
        &self,
        model: &str,
        limits: ConversationLimits,
    ) -> Result<Value, TransportError> {
        limits.validate()?;
        if !crate::is_valid_reported_model(model) {
            return Err(TransportError::InvalidRequest);
        }
        Ok(
            json!({"model":model,"messages":self.messages,"stream":true,"options":{"num_predict":limits.output_tokens}}),
        )
    }
}
/// Time and generation ceilings, never a provider capability claim.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ConversationLimits {
    /// Maximum connection establishment duration.
    pub connect_ms: u64,
    /// Total attempt duration, including connection.
    pub total_ms: u64,
    /// Maximum native output tokens, from 1 through 4096.
    pub output_tokens: u64,
    /// Opaque server-startup ceiling; load completion is not independently observable.
    pub load_ms: u64,
    /// Ceiling until the first validated nonempty assistant content, never HTTP headers.
    pub first_token_ms: u64,
    /// Maximum interval from the first observed content through result adoption.
    pub generation_ms: u64,
}
impl ConversationLimits {
    pub(crate) fn validate(self) -> Result<(), TransportError> {
        if self.connect_ms == 0
            || self.connect_ms >= self.total_ms
            || self.total_ms > 60_000
            || !(1..=4096).contains(&self.output_tokens)
            || self.load_ms == 0
            || self.first_token_ms == 0
            || self.generation_ms == 0
        {
            return Err(TransportError::InvalidRequest);
        }
        Ok(())
    }
}
/// Configured native wire dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationDialect {
    /// `OpenAI` native Responses SSE.
    OpenaiResponses,
    /// Anthropic native Messages SSE.
    AnthropicMessages,
    /// `OpenAI` compatible Chat Completions SSE, text-only subset.
    OpenaiChatCompletions,
    /// Google Gemini / Vertex AI native `:streamGenerateContent?alt=sse` SSE.
    GoogleGeminiNative,
}
impl ConversationDialect {
    fn path(self) -> &'static str {
        match self {
            Self::OpenaiResponses => "/v1/responses",
            Self::AnthropicMessages => "/v1/messages",
            Self::OpenaiChatCompletions => "/v1/chat/completions",
            Self::GoogleGeminiNative => "/v1beta/models",
        }
    }
}
/// Frozen HTTPS route and canonical payload. No credential value is retained here.
pub struct FrozenRemoteConversationRequest {
    endpoint: reqwest::Url,
    placement: PlacementClass,
    provider: String,
    dialect: ConversationDialect,
    model: String,
    profile: ProfileRef,
    secret_ref: Option<SecretRef>,
    custom_auth_header: Option<String>,
    use_bearer_auth: Option<bool>,
    tls: Option<ProviderTlsConfig>,
    extra_headers: BTreeMap<String, String>,
    body: Value,
    encoded: Vec<u8>,
    limits: ConversationLimits,
}
impl fmt::Debug for FrozenRemoteConversationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenRemoteConversationRequest")
            .finish_non_exhaustive()
    }
}
impl FrozenRemoteConversationRequest {
    /// Freeze one configured remote route. Bind the profile placement with [`Self::with_placement`].
    /// # Errors
    /// Rejects local-only data, invalid TLS routes, identities, histories or bounds.
    #[expect(
        clippy::too_many_arguments,
        reason = "Explicit profile and placement inputs form the immutable request boundary"
    )]
    pub fn new(
        endpoint: &str,
        provider: &str,
        dialect: ConversationDialect,
        model: &str,
        profile: ProfileRef,
        secret_ref: Option<SecretRef>,
        locality: DataLocality,
        history: &ConversationHistory,
        limits: ConversationLimits,
    ) -> Result<Self, TransportError> {
        limits.validate()?;
        let endpoint = match dialect {
            ConversationDialect::GoogleGeminiNative => parse_https_gemini_route(endpoint, model)?,
            ConversationDialect::OpenaiResponses
            | ConversationDialect::AnthropicMessages
            | ConversationDialect::OpenaiChatCompletions => {
                parse_https_route(endpoint, dialect.path(), model)?
            }
        };
        let valid_model = match dialect {
            ConversationDialect::GoogleGeminiNative => {
                crate::gemini::validate_gemini_model_id(model).is_ok()
            }
            _ => crate::is_valid_reported_model(model),
        };
        if locality != DataLocality::ApprovedRemote
            || !valid_model
            || provider.is_empty()
            || provider.len() > 64
            || provider.chars().any(char::is_control)
        {
            return Err(TransportError::InvalidRequest);
        }
        crate::transport::enforce_openrouter_free_only(
            &endpoint,
            provider,
            model,
            crate::transport::is_openrouter_free_only_env(),
        )?;
        let body = match dialect {
            ConversationDialect::OpenaiResponses => {
                json!({"model":model,"input":history.messages,"stream":true,"store":false,"max_output_tokens":limits.output_tokens})
            }
            ConversationDialect::AnthropicMessages => {
                json!({"model":model,"messages":history.messages,"stream":true,"max_tokens":limits.output_tokens})
            }
            ConversationDialect::OpenaiChatCompletions => {
                json!({"model":model,"messages":history.messages,"stream":true,"max_completion_tokens":limits.output_tokens,"stream_options":{"include_usage":true}})
            }
            ConversationDialect::GoogleGeminiNative => {
                let contents: Vec<Value> = history
                    .messages
                    .iter()
                    .map(|msg| {
                        let role = match msg.role {
                            ConversationRole::User => "user",
                            ConversationRole::Assistant => "model",
                        };
                        json!({
                            "role": role,
                            "parts": [{ "text": msg.content }]
                        })
                    })
                    .collect();
                json!({
                    "contents": contents,
                    "generationConfig": {
                        "maxOutputTokens": limits.output_tokens
                    }
                })
            }
        };
        // Assistant history is explicit; there are no remotely stored continuation references.
        let encoded = canonicalize_to_vec(&body).map_err(|_| TransportError::Digest)?;
        if encoded.len() > crate::transport::MAX_EXPLICIT_BODY {
            return Err(TransportError::InvalidRequest);
        }
        Ok(Self {
            endpoint,
            placement: PlacementClass::ExternalCloud,
            provider: provider.into(),
            dialect,
            model: model.into(),
            profile,
            secret_ref,
            custom_auth_header: None,
            use_bearer_auth: None,
            tls: None,
            extra_headers: BTreeMap::new(),
            body,
            encoded,
            limits,
        })
    }

    /// Configure an explicit custom HTTP authentication header (`ProviderAuthentication::CustomHeader`).
    ///
    /// # Errors
    /// Rejects empty, oversized, or syntactically invalid HTTP header names.
    pub fn with_custom_auth_header(
        mut self,
        header_name: impl Into<String>,
    ) -> Result<Self, TransportError> {
        let name = header_name.into();
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.len() > 128
            || reqwest::header::HeaderName::from_bytes(trimmed.as_bytes()).is_err()
        {
            return Err(TransportError::InvalidRequest);
        }
        self.custom_auth_header = Some(trimmed.to_owned());
        Ok(self)
    }

    /// Override whether `Authorization: Bearer <secret>` is sent (e.g. Vertex AI `OAuth2` Bearer
    /// vs Google AI Studio `x-goog-api-key` on [`ConversationDialect::GoogleGeminiNative`]).
    #[must_use]
    pub const fn with_bearer_auth(mut self, use_bearer: bool) -> Self {
        self.use_bearer_auth = Some(use_bearer);
        self
    }

    /// Attach private CA PEM / mTLS client identity configuration (`ADR-28`).
    #[must_use]
    pub fn with_tls_config(mut self, tls: ProviderTlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Attach non-secret extra HTTP headers from the validated provider profile (`CDX-UNL-020`).
    ///
    /// # Errors
    /// Rejects forbidden secret/framing/proxy-spoofing header names or syntactically invalid headers.
    pub fn with_extra_headers(
        mut self,
        headers: BTreeMap<String, String>,
    ) -> Result<Self, TransportError> {
        for (name, val) in &headers {
            if unleash_protocol::is_forbidden_extra_header_name(name)
                || reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err()
                || reqwest::header::HeaderValue::from_str(val).is_err()
            {
                return Err(TransportError::InvalidRequest);
            }
        }
        self.extra_headers = headers;
        Ok(self)
    }

    /// Bind the profile placement (`ADR-28`, `OPUS-191`): `self_hosted_private` refuses a
    /// non-private IP literal here and is resolved through the placement-aware resolver.
    ///
    /// # Errors
    /// Rejects an IP literal outside the network class of `self_hosted_private`.
    pub fn with_placement(mut self, placement: PlacementClass) -> Result<Self, TransportError> {
        if placement == PlacementClass::ExternalCloud
            && self.body.get("chat_template_kwargs").is_some()
        {
            return Err(TransportError::InvalidRequest);
        }
        if placement == PlacementClass::SelfHostedPrivate
            && !crate::tls::url_literal_ip_allowed(&self.endpoint, placement, cfg!(test))
        {
            return Err(TransportError::InvalidRequest);
        }
        self.placement = placement;
        Ok(self)
    }

    /// Configure `chat_template_kwargs.enable_thinking` for non-cloud `OpenAI` Chat Completions
    /// engines (e.g. `llama.cpp`, vLLM, `SGLang`), recomputing the canonical encoded body.
    ///
    /// # Errors
    /// Rejects external cloud placements, non-chat-completions dialects, and oversized bodies.
    pub fn with_enable_thinking(mut self, enable_thinking: bool) -> Result<Self, TransportError> {
        if self.dialect != ConversationDialect::OpenaiChatCompletions
            || self.placement == PlacementClass::ExternalCloud
        {
            return Err(TransportError::InvalidRequest);
        }
        let Some(obj) = self.body.as_object_mut() else {
            return Err(TransportError::InvalidRequest);
        };
        obj.insert(
            "chat_template_kwargs".to_owned(),
            json!({ "enable_thinking": enable_thinking }),
        );
        let encoded = canonicalize_to_vec(&self.body).map_err(|_| TransportError::Digest)?;
        if encoded.len() > crate::transport::MAX_EXPLICIT_BODY {
            return Err(TransportError::InvalidRequest);
        }
        self.encoded = encoded;
        Ok(self)
    }

    /// Placement bound to this request.
    #[must_use]
    pub const fn placement(&self) -> PlacementClass {
        self.placement
    }
    /// Canonical native body, without secret material.
    pub fn request_body(&self) -> Value {
        self.body.clone()
    }
    /// Exact resources to put in the broker intent.
    pub fn resources(&self) -> Vec<NormalizedResourceRef> {
        vec![
            NormalizedResourceRef::ModelTarget {
                provider: self.provider.clone(),
                model_id: self.model.clone(),
                locality: DataLocality::ApprovedRemote,
            },
            NormalizedResourceRef::NetworkEndpoint {
                host: self.endpoint.host_str().unwrap_or_default().into(),
                port: self.endpoint.port_or_known_default(),
                is_private_or_loopback: private_host(self.endpoint.host_str().unwrap_or_default()),
            },
        ]
    }
    /// Configured opaque secret references; resolved only inside the broker.
    pub fn secret_refs(&self) -> Vec<SecretRef> {
        self.secret_ref.iter().cloned().collect()
    }
    /// Manifest binding route, profile, auth mode, limits and complete native payload.
    pub fn action_manifest(&self) -> Value {
        json!({
            "schema":"unleash.conversation_transport.v1","endpoint":self.endpoint.as_str(),"provider":self.provider,
            "dialect":self.dialect,"model":self.model,"profile_id":self.profile.id,"profile_version":self.profile.version,"profile_digest":self.profile.digest,
            "locality":"approved_remote","secret_ref_digest":self.secret_ref.as_ref().map(|r|Sha256Digest::from_bytes(r.as_opaque_str().as_bytes())),
            "limits":self.limits,"max_response_bytes":MAX_CONVERSATION_RESPONSE_BYTES,"body":self.body,
        })
    }
    /// Digest for the exact broker intent and decision.
    /// # Errors
    /// Returns an error if canonical hashing fails.
    pub fn payload_digest(&self) -> Result<Sha256Digest, TransportError> {
        canonical_sha256(&self.action_manifest()).map_err(|_| TransportError::Digest)
    }
}
/// Finite semantic terminal state, separate from HTTP and broker success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationTerminal {
    /// Natural complete output.
    Complete,
    /// Model refusal after accepting generation.
    Refusal,
    /// Generation stopped at the native token/context limit.
    Truncated,
    /// Provider attempted unsupported tool output or violated the closed contract.
    InvalidContract,
}
/// Disjoint native token counters. Missing values are never estimated or replaced by zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConversationUsage {
    /// Noncached input.
    pub input: Option<u64>,
    /// Input read from cache.
    pub cached_input: Option<u64>,
    /// Cache creation.
    pub cache_write: Option<u64>,
    /// Native output.
    pub output: Option<u64>,
    /// Native reasoning when reported.
    pub reasoning: Option<u64>,
}
/// Text-only decoded result of one native exchange.
#[derive(Debug, Serialize)]
pub struct ConversationOutcome {
    /// Semantic terminal state.
    pub terminal: ConversationTerminal,
    /// Text actually retained by the native decoder; absent truncated text stays empty.
    pub text: String,
    /// Identity actually reported by the provider, if present.
    pub reported_model: Option<String>,
    /// Native usage, absent when missing or incoherent.
    pub usage: Option<ConversationUsage>,
    /// Provider counters were present but arithmetically inconsistent.
    pub usage_incoherent: bool,
    /// Actual route locality.
    pub locality: DataLocality,
}
/// Exact attribution persisted before broker success.
#[derive(Debug, Clone)]
pub struct ConversationObservation {
    /// Authorized action.
    pub action_id: ActionId,
    /// Physical dispatch.
    pub dispatch_id: DispatchId,
    /// Exact frozen request digest.
    pub request_digest: Sha256Digest,
    /// Digest of all bounded response bytes.
    pub response_digest: Sha256Digest,
    /// Canonical digest of the decoded outcome.
    pub outcome_digest: Sha256Digest,
    /// Actual exchange latency measured monotonically.
    pub latency_ms: u64,
    /// Observation wall clock supplied by the runtime.
    pub observed_at_ms: TimestampMs,
}
/// Store adoption boundary; an error keeps the broker outcome unknown.
pub trait ConversationObservationPort: Send + Sync {
    /// Persist the exact result before allowing an observed-success receipt.
    fn persist<'a>(
        &'a self,
        observation: &'a ConversationObservation,
        outcome: &'a ConversationOutcome,
    ) -> BoxFuture<'a, Result<(), TransportError>>;
}
/// Output released only by its matching broker receipt.
pub struct ConversationResult {
    /// Persisted observation.
    pub observation: ConversationObservation,
    /// Native semantic outcome.
    pub outcome: ConversationOutcome,
}
/// Broker receipt and separately attributed transport observations.
pub struct ConversationExecution {
    /// Actual broker response, including uncertainty.
    pub receipt: Result<ActionReceipt, ActionBrokerError>,
    /// Output when persistence and exact observed-success receipt both succeeded.
    pub result: Option<ConversationResult>,
    /// Certain HTTP refusal before generation, if observed.
    pub refusal: Option<crate::provider_answer::RefusedByProvider>,
    /// Observed rate-limit hint; no retry is attempted.
    pub rate_limited: Option<crate::transport::RateLimited>,
}

fn private_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local(),
            std::net::IpAddr::V6(v) => {
                v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local()
            }
        })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod timing_tests;

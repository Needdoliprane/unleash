// SPDX-License-Identifier: Apache-2.0
//! Strict `Hector Local Pro` (`allow_external=false`) local model guardrails (`ADR-17` & `ADR-25`).
//!
//! Enforces loopback-only endpoints (`Ollama`, `llama.cpp` / `llama-server`, `LM Studio`), rejects
//! non-loopback hosts prior to opening any socket, forbids cloud or `aifm_c14_relay` fallback,
//! and fails closed with `LocalProError::LocalModelUnavailable` when no local server answers.

#![forbid(unsafe_code)]

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unleash_domain::{DataLocality, ModelPolicy};
use unleash_platform::redact_url_for_audit;
use unleash_protocol::{from_json_str_strict, is_forbidden_remote_ip, is_loopback_ip};

use crate::aifm_relay::AifmLlmRelayRequest;
use crate::{MAX_MODEL_NAME, is_valid_reported_model};

/// Default TCP connect timeout for loopback local model servers.
pub const DEFAULT_LOCAL_PRO_CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

/// Default end-to-end request timeout for local model inference.
pub const DEFAULT_LOCAL_PRO_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum response payload read from a local model server (1 MiB).
pub const MAX_LOCAL_PRO_RESPONSE_BYTES: usize = 1024 * 1024;

/// Maximum ceiling for configurable local response size (2 MiB).
const MAX_ALLOWED_LOCAL_PRO_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

const MAX_LOCAL_PRO_MESSAGES: usize = 256;
const MAX_LOCAL_PRO_OUTPUT_TOKENS: u32 = 131_072;

/// Local inference backend supported under `Hector Local Pro` (`ADR-17`, `ADR-25`, `ADR-28`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalProBackendKind {
    /// Native Ollama server (`POST /api/chat`).
    Ollama,
    /// `llama.cpp` / `llama-server` OpenAI-compatible loopback endpoint (`POST /v1/chat/completions`).
    LlamaCpp,
    /// LM Studio OpenAI-compatible local server (`POST /v1/chat/completions`).
    LmStudio,
    /// Apple Silicon MLX (`mlx_lm.server` / `mlx-vlm`) loopback endpoint (`ADR-28`).
    Mlx,
    /// Local loopback vLLM server (`ADR-28`).
    VllmLocal,
    /// Local loopback `SGLang` server (`ADR-28`).
    SglangLocal,
    /// Local loopback `RamaLama` server (`ADR-28`).
    Ramalama,
    /// Local loopback `LocalAI` server (`ADR-28`).
    Localai,
    /// Local loopback Jan server (`ADR-28`).
    Jan,
}

impl LocalProBackendKind {
    /// Human-readable canonical backend name without secrets.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::LlamaCpp => "llama_cpp",
            Self::LmStudio => "lm_studio",
            Self::Mlx => "mlx",
            Self::VllmLocal => "vllm_local",
            Self::SglangLocal => "sglang_local",
            Self::Ramalama => "ramalama",
            Self::Localai => "localai",
            Self::Jan => "jan",
        }
    }
}

/// Fail-closed policy governing `Hector Local Pro` model dispatch (`allow_external=false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalProInferencePolicy {
    /// Effective `ModelPolicy` (`Forbidden` blocks all inference, including local).
    pub model_policy: ModelPolicy,
    /// Effective `DataLocality` (must be `LocalOnly` under `allow_external=false`).
    pub data_locality: DataLocality,
    /// Must remain `false` for `Hector Local Pro`.
    pub allow_external: bool,
    /// Cloud / C14 fallback switch (strictly forbidden when `allow_external=false` or `LocalOnly`).
    pub allow_cloud_fallback: bool,
    /// Bounded connect timeout for loopback inference calls.
    pub connect_timeout: Duration,
    /// Bounded end-to-end inference timeout.
    pub request_timeout: Duration,
    /// Maximum response payload bytes read from loopback servers.
    pub max_response_bytes: usize,
}

impl LocalProInferencePolicy {
    /// Strict default policy for `Hector Local Pro` (`LocalOnly`, `allow_external=false`,
    /// `allow_cloud_fallback=false`).
    #[must_use]
    pub const fn strict_local_pro() -> Self {
        Self {
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: DataLocality::LocalOnly,
            allow_external: false,
            allow_cloud_fallback: false,
            connect_timeout: DEFAULT_LOCAL_PRO_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_LOCAL_PRO_REQUEST_TIMEOUT,
            max_response_bytes: MAX_LOCAL_PRO_RESPONSE_BYTES,
        }
    }

    /// Validate internal consistency of the local-only guardrail policy.
    ///
    /// # Errors
    /// Returns [`LocalProError::CloudFallbackForbidden`] or [`LocalProError::InvalidConfig`]
    /// if cloud fallback is enabled alongside local-only constraints or bounds are invalid.
    pub fn validate(&self) -> Result<(), LocalProError> {
        if (!self.allow_external || self.data_locality == DataLocality::LocalOnly)
            && self.allow_cloud_fallback
        {
            return Err(LocalProError::CloudFallbackForbidden);
        }
        if self.connect_timeout.is_zero() || self.request_timeout.is_zero() {
            return Err(LocalProError::InvalidConfig {
                reason: String::from("local pro timeouts must be positive"),
            });
        }
        if self.connect_timeout > self.request_timeout {
            return Err(LocalProError::InvalidConfig {
                reason: String::from("connect_timeout must not exceed request_timeout"),
            });
        }
        if self.max_response_bytes == 0
            || self.max_response_bytes > MAX_ALLOWED_LOCAL_PRO_RESPONSE_BYTES
        {
            return Err(LocalProError::InvalidConfig {
                reason: String::from("max_response_bytes outside 1..=2MiB"),
            });
        }
        Ok(())
    }

    /// Parse and verify that `raw_endpoint` targets strictly an explicit loopback host
    /// (`localhost`, `127.0.0.0/8`, or `[::1]`) before any DNS or TCP socket call occurs.
    ///
    /// # Errors
    /// Returns [`LocalProError::LocalOnlyViolation`] for any non-loopback, wildcard, link-local,
    /// public cloud, userinfo-bearing, or malformed endpoint.
    pub fn validate_loopback_url(&self, raw_endpoint: &str) -> Result<Url, LocalProError> {
        self.validate()?;
        let trimmed = raw_endpoint.trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
            return Err(LocalProError::LocalOnlyViolation {
                reason: String::from("empty or control-character local endpoint URL"),
            });
        }
        let url = Url::parse(trimmed).map_err(|_| LocalProError::LocalOnlyViolation {
            reason: String::from("malformed local endpoint URL"),
        })?;
        if url.cannot_be_a_base()
            || !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(LocalProError::LocalOnlyViolation {
                reason: String::from("local endpoint must be http/https without userinfo/query"),
            });
        }
        let Some(host) = url.host_str() else {
            return Err(LocalProError::LocalOnlyViolation {
                reason: String::from("local endpoint missing host"),
            });
        };
        if url.port() == Some(0) || url.port_or_known_default().is_none_or(|p| p == 0) {
            return Err(LocalProError::LocalOnlyViolation {
                reason: String::from("local endpoint port 0 forbidden"),
            });
        }
        if !is_strict_loopback_host(host) {
            return Err(LocalProError::LocalOnlyViolation {
                reason: String::from(
                    "non-loopback host rejected before socket open (local-only guardrail)",
                ),
            });
        }
        Ok(url)
    }

    /// Guard against any attempt to fall back to `aifm_c14_relay` or cloud providers under this policy.
    ///
    /// # Errors
    /// Returns [`LocalProError::PolicyForbidden`] if `model_policy == ModelPolicy::Forbidden`, or
    /// [`LocalProError::CloudFallbackForbidden`] when external relay is disallowed.
    pub fn guard_aifm_c14_relay(
        &self,
        relay_req: &AifmLlmRelayRequest,
    ) -> Result<(), LocalProError> {
        if self.model_policy == ModelPolicy::Forbidden {
            return Err(LocalProError::PolicyForbidden);
        }
        if !self.allow_external
            || self.data_locality == DataLocality::LocalOnly
            || !self.allow_cloud_fallback
            || !relay_req.allow_external
        {
            return Err(LocalProError::CloudFallbackForbidden);
        }
        Ok(())
    }
}

/// Single conversational message sent to a local loopback model server (content redacted in `Debug`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalProChatMessage {
    /// Role label (`"system"`, `"user"`, `"assistant"`).
    pub role: String,
    /// Message text payload (redacted from `Debug` output).
    pub content: String,
}

impl fmt::Debug for LocalProChatMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalProChatMessage")
            .field("role", &self.role)
            .field("content", &"[REDACTED]")
            .field("content_len", &self.content.len())
            .finish()
    }
}

/// Local loopback inference request dispatched through [`LocalProClient`].
#[derive(Clone, PartialEq, Eq)]
pub struct LocalProInferenceRequest {
    /// Target local backend dialect.
    pub backend: LocalProBackendKind,
    /// Loopback base endpoint URL (e.g. `http://127.0.0.1:11434` or `http://127.0.0.1:8080/v1`).
    pub endpoint: String,
    /// Local model tag or filename to invoke.
    pub model: String,
    /// Prompt messages (content redacted from `Debug` output).
    pub messages: Vec<LocalProChatMessage>,
    /// Maximum generation output tokens.
    pub max_output_tokens: u32,
}

impl fmt::Debug for LocalProInferenceRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalProInferenceRequest")
            .field("backend", &self.backend)
            .field("endpoint", &redact_url_for_audit(&self.endpoint))
            .field("model", &self.model)
            .field("messages_count", &self.messages.len())
            .field("messages", &"[REDACTED]")
            .field("max_output_tokens", &self.max_output_tokens)
            .finish()
    }
}

impl LocalProInferenceRequest {
    /// Validate model name, message count, roles, and output token ceiling.
    ///
    /// # Errors
    /// Returns [`LocalProError::InvalidRequest`] if any input fails local bounds checks.
    pub fn validate(&self) -> Result<(), LocalProError> {
        if !is_valid_reported_model(&self.model) {
            return Err(LocalProError::InvalidRequest {
                reason: String::from("model name empty, oversized, or contains control characters"),
            });
        }
        if self.messages.is_empty() || self.messages.len() > MAX_LOCAL_PRO_MESSAGES {
            return Err(LocalProError::InvalidRequest {
                reason: String::from("messages count outside 1..=256"),
            });
        }
        for msg in &self.messages {
            if msg.role.trim().is_empty()
                || msg.role.len() > 64
                || msg.role.chars().any(char::is_control)
            {
                return Err(LocalProError::InvalidRequest {
                    reason: String::from("message role invalid"),
                });
            }
        }
        if self.max_output_tokens == 0 || self.max_output_tokens > MAX_LOCAL_PRO_OUTPUT_TOKENS {
            return Err(LocalProError::InvalidRequest {
                reason: String::from("max_output_tokens outside 1..=131072"),
            });
        }
        Ok(())
    }
}

/// Optional usage counters normalized across `Ollama`, `llama.cpp`, and `LM Studio`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalProUsage {
    /// Prompt/input token count when reported by the local backend.
    pub input_tokens: Option<u64>,
    /// Completion/output token count when reported by the local backend.
    pub output_tokens: Option<u64>,
    /// Total token count when reported by the local backend.
    pub total_tokens: Option<u64>,
}

/// Normalized local inference response returned by [`LocalProClient::infer`].
#[derive(Clone, PartialEq, Eq)]
pub struct LocalProInferenceResponse {
    /// Local backend that served the response.
    pub backend: LocalProBackendKind,
    /// Model identifier reported by the local server.
    pub model_used: String,
    /// Assistant reply text (redacted from `Debug` output).
    pub assistant_text: String,
    /// Optional completion stop reason.
    pub finish_reason: Option<String>,
    /// Optional normalized token counts.
    pub usage: Option<LocalProUsage>,
}

impl fmt::Debug for LocalProInferenceResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalProInferenceResponse")
            .field("backend", &self.backend)
            .field("model_used", &self.model_used)
            .field("assistant_text", &"[REDACTED]")
            .field("assistant_text_len", &self.assistant_text.len())
            .field("finish_reason", &self.finish_reason)
            .field("usage", &self.usage)
            .finish()
    }
}

/// Typed, fail-closed errors raised by [`LocalProClient`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LocalProError {
    /// Invalid guardrail configuration or HTTP client initialization error.
    #[error("invalid Hector Local Pro config: {reason}")]
    InvalidConfig {
        /// Static configuration diagnostic.
        reason: String,
    },
    /// Inference request violated input bounds before reaching the network.
    #[error("invalid local inference request: {reason}")]
    InvalidRequest {
        /// Static request validation diagnostic.
        reason: String,
    },
    /// `ModelPolicy::Forbidden` blocked inference.
    #[error("model inference forbidden by ModelPolicy::Forbidden")]
    PolicyForbidden,
    /// Target endpoint or redirect attempted to leave loopback.
    #[error("local-only guardrail rejected external target: {reason}")]
    LocalOnlyViolation {
        /// Reason without leaking raw credentials.
        reason: String,
    },
    /// Attempted cloud or `aifm_c14_relay` fallback was blocked under `allow_external=false`.
    #[error("cloud or AIFM C14 relay fallback is forbidden when allow_external=false")]
    CloudFallbackForbidden,
    /// Loopback model server was absent, refused connection, timed out, or returned HTTP error.
    #[error("local model backend '{}' unavailable: {reason}", backend.as_str())]
    LocalModelUnavailable {
        /// Target local backend kind.
        backend: LocalProBackendKind,
        /// Redacted unavailability detail.
        reason: String,
    },
    /// Local server returned unreadable or schema-broken JSON.
    #[error("malformed response from local model backend '{}': {reason}", backend.as_str())]
    MalformedResponse {
        /// Target local backend kind.
        backend: LocalProBackendKind,
        /// Structural error detail without response content.
        reason: String,
    },
}

#[derive(Debug, Clone, Copy)]
struct StrictLoopbackDnsResolver;

impl reqwest::dns::Resolve for StrictLoopbackDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let trimmed = host.trim_start_matches('[').trim_end_matches(']');
            let candidates: Vec<SocketAddr> = if let Ok(ip) = trimmed.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else if trimmed.eq_ignore_ascii_case("localhost") {
                tokio::net::lookup_host((trimmed, 0)).await?.collect()
            } else {
                Vec::new()
            };
            // Fail closed if DNS returns empty or ANY non-loopback address (anti DNS-poisoning).
            if candidates.is_empty()
                || candidates
                    .iter()
                    .any(|addr| !is_strict_loopback_ip(addr.ip()))
            {
                let err: Box<dyn std::error::Error + Send + Sync> = Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "resolved address rejected by Hector Local Pro loopback-only guardrail",
                ));
                return Err(err);
            }
            let addrs: reqwest::dns::Addrs = Box::new(candidates.into_iter());
            Ok(addrs)
        })
    }
}

/// Loopback-only model client enforcing strict `Hector Local Pro` (`allow_external=false`)
/// guardrails for `Ollama`, `llama.cpp`, and `LM Studio`.
pub struct LocalProClient {
    policy: LocalProInferencePolicy,
    client: Client,
}

impl fmt::Debug for LocalProClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalProClient")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl LocalProClient {
    /// Build a strictly loopback-pinned HTTP client enforcing `policy`.
    ///
    /// # Errors
    /// Returns [`LocalProError::CloudFallbackForbidden`] or [`LocalProError::InvalidConfig`]
    /// if `policy` violates local-only guardrails or HTTP client construction fails.
    pub fn new(policy: LocalProInferencePolicy) -> Result<Self, LocalProError> {
        policy.validate()?;
        let client = Client::builder()
            .tls_backend_rustls()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .retry(reqwest::retry::never())
            .dns_resolver(Arc::new(StrictLoopbackDnsResolver))
            .connect_timeout(policy.connect_timeout)
            .read_timeout(policy.request_timeout)
            .timeout(policy.request_timeout)
            .build()
            .map_err(|_| LocalProError::InvalidConfig {
                reason: String::from("failed to build LocalPro HTTP client"),
            })?;
        Ok(Self { policy, client })
    }

    /// Read the active local-only policy.
    #[must_use]
    pub const fn policy(&self) -> &LocalProInferencePolicy {
        &self.policy
    }

    /// Explicitly reject any cloud fallback or `aifm_c14_relay` escalation when `allow_external=false`.
    ///
    /// # Errors
    /// Always returns [`LocalProError::CloudFallbackForbidden`] when `allow_external=false` or
    /// `LocalOnly`, or [`LocalProError::PolicyForbidden`] if `model_policy == Forbidden`.
    pub fn reject_cloud_relay_fallback(
        &self,
        relay_req: &AifmLlmRelayRequest,
    ) -> Result<(), LocalProError> {
        self.policy.guard_aifm_c14_relay(relay_req)
    }

    /// Execute one non-retried inference request strictly against an explicit loopback server
    /// (`Ollama` `/api/chat` or `llama.cpp`/`LM Studio` `/v1/chat/completions`), failing closed as
    /// [`LocalProError::LocalModelUnavailable`] if absent.
    ///
    /// # Errors
    /// Rejects `ModelPolicy::Forbidden`, non-loopback hosts prior to socket creation, redirects,
    /// unreachable loopback ports, or malformed local responses — zero cloud fallback.
    pub async fn infer(
        &self,
        request: &LocalProInferenceRequest,
    ) -> Result<LocalProInferenceResponse, LocalProError> {
        if self.policy.model_policy == ModelPolicy::Forbidden {
            return Err(LocalProError::PolicyForbidden);
        }
        request.validate()?;
        let base_url = self.policy.validate_loopback_url(&request.endpoint)?;
        let target_url = build_backend_url(&base_url, request.backend)?;
        let payload = build_backend_request_json(request)?;
        let redacted = redact_url_for_audit(target_url.as_str());

        let fut = async {
            let mut response = self
                .client
                .post(target_url)
                .header(ACCEPT, "application/json")
                .header(CONTENT_TYPE, "application/json")
                .body(payload)
                .send()
                .await
                .map_err(|err| map_local_send_error(request.backend, &err, &redacted))?;

            let status = response.status();
            if status.is_redirection() {
                return Err(LocalProError::LocalOnlyViolation {
                    reason: format!(
                        "HTTP redirection {} from local endpoint rejected without following",
                        status.as_u16()
                    ),
                });
            }
            if status != StatusCode::OK {
                return Err(LocalProError::LocalModelUnavailable {
                    backend: request.backend,
                    reason: format!("loopback server returned HTTP {}", status.as_u16()),
                });
            }

            let text = read_bounded_local_utf8(
                &mut response,
                request.backend,
                self.policy.max_response_bytes,
            )
            .await?;
            parse_backend_response(request.backend, &request.model, &text)
        };

        tokio::time::timeout(self.policy.request_timeout, fut)
            .await
            .map_err(|_| LocalProError::LocalModelUnavailable {
                backend: request.backend,
                reason: String::from("local model request timed out"),
            })?
    }
}

fn is_strict_loopback_ip(ip: IpAddr) -> bool {
    is_loopback_ip(ip) && !is_forbidden_remote_ip(ip)
}

fn is_strict_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return is_strict_loopback_ip(ip);
    }
    bare.eq_ignore_ascii_case("localhost")
}

fn build_backend_url(base: &Url, backend: LocalProBackendKind) -> Result<Url, LocalProError> {
    let mut url = base.clone();
    let trimmed_path = base.path().trim_end_matches('/');
    match backend {
        LocalProBackendKind::LlamaCpp
        | LocalProBackendKind::LmStudio
        | LocalProBackendKind::Mlx
        | LocalProBackendKind::VllmLocal
        | LocalProBackendKind::SglangLocal
        | LocalProBackendKind::Ramalama
        | LocalProBackendKind::Localai
        | LocalProBackendKind::Jan => {
            if trimmed_path.ends_with("/v1/chat/completions") {
                return Ok(url);
            }
            let prefix = trimmed_path.strip_suffix("/v1").unwrap_or(trimmed_path);
            let mut segments =
                url.path_segments_mut()
                    .map_err(|()| LocalProError::LocalOnlyViolation {
                        reason: String::from("local endpoint URL cannot carry path segments"),
                    })?;
            segments.clear();
            for seg in prefix
                .trim_start_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
            {
                segments.push(seg);
            }
            segments.push("v1");
            segments.push("chat");
            segments.push("completions");
        }
        LocalProBackendKind::Ollama => {
            if trimmed_path.ends_with("/api/chat") {
                return Ok(url);
            }
            let mut segments =
                url.path_segments_mut()
                    .map_err(|()| LocalProError::LocalOnlyViolation {
                        reason: String::from("local endpoint URL cannot carry path segments"),
                    })?;
            segments.clear();
            for seg in trimmed_path
                .trim_start_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
            {
                segments.push(seg);
            }
            segments.push("api");
            segments.push("chat");
        }
    }
    Ok(url)
}

#[derive(Serialize)]
struct OpenAiCompatChatRequest<'a> {
    model: &'a str,
    messages: &'a [LocalProChatMessage],
    max_tokens: u32,
    stream: bool,
}

#[derive(Serialize)]
struct OllamaOptions {
    num_predict: u32,
}

#[derive(Serialize)]
struct OllamaChatRequest<'a> {
    model: &'a str,
    messages: &'a [LocalProChatMessage],
    stream: bool,
    options: OllamaOptions,
}

fn build_backend_request_json(request: &LocalProInferenceRequest) -> Result<String, LocalProError> {
    let serialized = match request.backend {
        LocalProBackendKind::LlamaCpp
        | LocalProBackendKind::LmStudio
        | LocalProBackendKind::Mlx
        | LocalProBackendKind::VllmLocal
        | LocalProBackendKind::SglangLocal
        | LocalProBackendKind::Ramalama
        | LocalProBackendKind::Localai
        | LocalProBackendKind::Jan => serde_json::to_string(&OpenAiCompatChatRequest {
            model: &request.model,
            messages: &request.messages,
            max_tokens: request.max_output_tokens,
            stream: false,
        }),
        LocalProBackendKind::Ollama => serde_json::to_string(&OllamaChatRequest {
            model: &request.model,
            messages: &request.messages,
            stream: false,
            options: OllamaOptions {
                num_predict: request.max_output_tokens,
            },
        }),
    };
    serialized.map_err(|_| LocalProError::InvalidRequest {
        reason: String::from("failed to serialize local inference request"),
    })
}

fn map_local_send_error(
    backend: LocalProBackendKind,
    err: &reqwest::Error,
    redacted_url: &str,
) -> LocalProError {
    if err.is_timeout() {
        LocalProError::LocalModelUnavailable {
            backend,
            reason: format!("timed out waiting for local server at {redacted_url}"),
        }
    } else if err.is_connect() {
        LocalProError::LocalModelUnavailable {
            backend,
            reason: format!("local server unreachable at {redacted_url}"),
        }
    } else {
        LocalProError::LocalModelUnavailable {
            backend,
            reason: format!("local HTTP exchange failed against {redacted_url}"),
        }
    }
}

async fn read_bounded_local_utf8(
    response: &mut reqwest::Response,
    backend: LocalProBackendKind,
    max_bytes: usize,
) -> Result<String, LocalProError> {
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if response
        .content_length()
        .is_some_and(|declared| declared > max_u64)
    {
        return Err(LocalProError::MalformedResponse {
            backend,
            reason: format!("declared Content-Length exceeds {max_bytes} bytes"),
        });
    }

    let mut buf = Vec::new();
    while let Some(chunk) =
        response
            .chunk()
            .await
            .map_err(|_| LocalProError::LocalModelUnavailable {
                backend,
                reason: String::from("local model response stream interrupted"),
            })?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(LocalProError::MalformedResponse {
                backend,
                reason: format!("local model response exceeds {max_bytes} bytes"),
            });
        }
        buf.extend_from_slice(&chunk);
    }

    if buf.is_empty() {
        return Err(LocalProError::MalformedResponse {
            backend,
            reason: String::from("empty local model HTTP 200 body"),
        });
    }

    String::from_utf8(buf).map_err(|_| LocalProError::MalformedResponse {
        backend,
        reason: String::from("local model response body is not valid UTF-8"),
    })
}

#[derive(Deserialize)]
struct OpenAiCompatChoiceMessage {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiCompatChoice {
    message: OpenAiCompatChoiceMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiCompatUsage {
    #[serde(default, rename = "prompt_tokens")]
    prompt: Option<u64>,
    #[serde(default, rename = "completion_tokens")]
    completion: Option<u64>,
    #[serde(default, rename = "total_tokens")]
    total: Option<u64>,
}

#[derive(Deserialize)]
struct OpenAiCompatResponse {
    #[serde(default)]
    model: Option<String>,
    choices: Vec<OpenAiCompatChoice>,
    #[serde(default)]
    usage: Option<OpenAiCompatUsage>,
}

#[derive(Deserialize)]
struct OllamaChatMessageWire {
    #[serde(default)]
    role: Option<String>,
    content: String,
}

#[derive(Deserialize)]
struct OllamaChatResponseWire {
    #[serde(default)]
    model: Option<String>,
    message: OllamaChatMessageWire,
    #[serde(default)]
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

fn parse_backend_response(
    backend: LocalProBackendKind,
    requested_model: &str,
    raw_json: &str,
) -> Result<LocalProInferenceResponse, LocalProError> {
    match backend {
        LocalProBackendKind::LlamaCpp
        | LocalProBackendKind::LmStudio
        | LocalProBackendKind::Mlx
        | LocalProBackendKind::VllmLocal
        | LocalProBackendKind::SglangLocal
        | LocalProBackendKind::Ramalama
        | LocalProBackendKind::Localai
        | LocalProBackendKind::Jan => {
            let parsed: OpenAiCompatResponse =
                from_json_str_strict(raw_json).map_err(|_| LocalProError::MalformedResponse {
                    backend,
                    reason: String::from("invalid OpenAI-compatible JSON response"),
                })?;
            let first = parsed.choices.into_iter().next().ok_or_else(|| {
                LocalProError::MalformedResponse {
                    backend,
                    reason: String::from("local completion choices array is empty"),
                }
            })?;
            if let Some(role) = first.message.role.as_deref()
                && role != "assistant"
            {
                return Err(LocalProError::MalformedResponse {
                    backend,
                    reason: String::from("unexpected assistant role in local completion"),
                });
            }
            let assistant_text = first.message.content.unwrap_or_default();
            let model_used = normalize_reported_model(backend, parsed.model, requested_model)?;
            let usage = parsed.usage.map(|u| LocalProUsage {
                input_tokens: u.prompt,
                output_tokens: u.completion,
                total_tokens: u.total,
            });
            Ok(LocalProInferenceResponse {
                backend,
                model_used,
                assistant_text,
                finish_reason: first.finish_reason,
                usage,
            })
        }
        LocalProBackendKind::Ollama => {
            let parsed: OllamaChatResponseWire =
                from_json_str_strict(raw_json).map_err(|_| LocalProError::MalformedResponse {
                    backend,
                    reason: String::from("invalid Ollama /api/chat JSON response"),
                })?;
            if let Some(role) = parsed.message.role.as_deref()
                && role != "assistant"
            {
                return Err(LocalProError::MalformedResponse {
                    backend,
                    reason: String::from("unexpected role in Ollama /api/chat response"),
                });
            }
            let model_used = normalize_reported_model(backend, parsed.model, requested_model)?;
            let usage = if parsed.prompt_eval_count.is_some() || parsed.eval_count.is_some() {
                let total = match (parsed.prompt_eval_count, parsed.eval_count) {
                    (Some(i), Some(o)) => i.checked_add(o),
                    _ => None,
                };
                Some(LocalProUsage {
                    input_tokens: parsed.prompt_eval_count,
                    output_tokens: parsed.eval_count,
                    total_tokens: total,
                })
            } else {
                None
            };
            Ok(LocalProInferenceResponse {
                backend,
                model_used,
                assistant_text: parsed.message.content,
                finish_reason: parsed.done_reason,
                usage,
            })
        }
    }
}

fn normalize_reported_model(
    backend: LocalProBackendKind,
    reported: Option<String>,
    fallback: &str,
) -> Result<String, LocalProError> {
    let model = reported.unwrap_or_else(|| fallback.to_owned());
    if !is_valid_reported_model(&model) {
        return Err(LocalProError::MalformedResponse {
            backend,
            reason: String::from("invalid model identifier reported by local server"),
        });
    }
    Ok(model)
}

const _: usize = MAX_MODEL_NAME;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_url_accepts_strict_loopback_and_rejects_external_or_malformed() {
        let policy = LocalProInferencePolicy::strict_local_pro();
        for ok in [
            "http://127.0.0.1:8080",
            "http://[::1]:11434",
            "http://localhost:1234/v1",
            "https://localhost:8443",
        ] {
            assert!(
                policy.validate_loopback_url(ok).is_ok(),
                "expected {ok} to pass"
            );
        }

        for bad in [
            "http://127.0.0.1:0",
            "https://user:pass@127.0.0.1:8080",
            "http://127.0.0.1:8080?redirect=1",
            "http://localhost.localdomain:8080",
            "http://[::]:8080",
            "http://127.0.0.1:8080#frag",
        ] {
            assert!(
                matches!(
                    policy.validate_loopback_url(bad),
                    Err(LocalProError::LocalOnlyViolation { .. })
                ),
                "expected LocalOnlyViolation for {bad}"
            );
        }
    }

    #[test]
    fn backend_url_normalizes_root_and_v1_prefixes() -> Result<(), LocalProError> {
        let policy = LocalProInferencePolicy::strict_local_pro();

        let root = policy.validate_loopback_url("http://127.0.0.1:8080")?;
        let with_v1 = policy.validate_loopback_url("http://127.0.0.1:1234/v1/")?;

        assert_eq!(
            build_backend_url(&root, LocalProBackendKind::LlamaCpp)?.as_str(),
            "http://127.0.0.1:8080/v1/chat/completions"
        );
        assert_eq!(
            build_backend_url(&with_v1, LocalProBackendKind::LmStudio)?.as_str(),
            "http://127.0.0.1:1234/v1/chat/completions"
        );
        assert_eq!(
            build_backend_url(&root, LocalProBackendKind::Ollama)?.as_str(),
            "http://127.0.0.1:8080/api/chat"
        );
        Ok(())
    }

    #[test]
    fn validate_loopback_url_propagates_invalid_policy_errors() {
        let mut bad_policy = LocalProInferencePolicy::strict_local_pro();
        bad_policy.allow_cloud_fallback = true;
        assert!(
            matches!(
                bad_policy.validate_loopback_url("http://127.0.0.1:11434"),
                Err(LocalProError::CloudFallbackForbidden)
            ),
            "validate_loopback_url MUST propagate self.validate() error when allow_cloud_fallback=true"
        );

        let mut bad_bounds = LocalProInferencePolicy::strict_local_pro();
        bad_bounds.max_response_bytes = 0;
        assert!(
            matches!(
                bad_bounds.validate_loopback_url("http://127.0.0.1:11434"),
                Err(LocalProError::InvalidConfig { .. })
            ),
            "validate_loopback_url MUST propagate self.validate() error on invalid bounds"
        );
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Standalone-safe `aifm_c14_relay` backend for Worker Zero-Secret LLM relay (`ADR-25` Lot 1).
//!
//! This module lives in `unleash-model-router` and depends ONLY on standard HTTP/TLS crates plus
//! `unleash-domain` / `unleash-platform` / `unleash-protocol` — never on `unleash-aifm-bootstrap`.
//! Callers in opt-in worker mode inject `AifmRelayTokenProvider` so a fresh projected bearer
//! token is reread on every `POST /internal/v1/worker-missions/llm-relay`.

#![forbid(unsafe_code)]

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use reqwest::{Certificate, Client, Identity, StatusCode, Url};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unleash_domain::{DataLocality, ModelPolicy};
use unleash_platform::redact_url_for_audit;
use unleash_protocol::from_json_str_strict;
use zeroize::Zeroizing;

use crate::{MAX_MODEL_NAME, is_valid_reported_model};

/// Schema identifier for `POST /internal/v1/worker-missions/llm-relay` requests.
pub const SCHEMA_LLM_RELAY_REQUEST_V2: &str = "aifm.worker-llm-relay-request.v2";

/// Schema identifier for `POST /internal/v1/worker-missions/llm-relay` responses.
pub const SCHEMA_LLM_RELAY_RESPONSE_V2: &str = "aifm.worker-llm-relay-response.v2";

/// Schema identifier for structured AIFM mission/relay error envelopes.
pub const SCHEMA_ERROR_V1: &str = "aifm.worker-mission-error.v1";

/// HTTP path appended to the AIFM base URL for C14 LLM relay requests.
pub const LLM_RELAY_PATH: &str = "/internal/v1/worker-missions/llm-relay";

/// Default TCP/TLS connect timeout for relay calls.
pub const DEFAULT_RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Default end-to-end request timeout for relay calls.
pub const DEFAULT_RELAY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum size in bytes of an outbound serialized JSON request body (512 KiB).
pub const MAX_RELAY_REQUEST_BYTES: usize = 512 * 1024;

/// Maximum size in bytes of an inbound JSON response body (1 MiB).
pub const MAX_RELAY_RESPONSE_BYTES: usize = 1024 * 1024;

/// Maximum size in bytes of a structured non-200 error body (16 KiB).
const MAX_RELAY_ERROR_BYTES: usize = 16 * 1024;

/// Maximum number of messages accepted in one relay request.
pub const MAX_RELAY_MESSAGES: usize = 256;

/// Maximum number of tool calls accepted in one relay response.
pub const MAX_RELAY_TOOL_CALLS: usize = 64;

/// Maximum allowed `max_output_tokens` ceiling.
pub const MAX_RELAY_OUTPUT_TOKENS: u32 = 131_072;

const MAX_CORRELATION_ID_LEN: usize = 128;
const MAX_ERROR_CODE_LEN: usize = 64;

/// Single conversational message carried by [`AifmLlmRelayRequest`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmRelayMessage {
    /// Closed role label (e.g. `"system"`, `"user"`, `"assistant"`, `"tool"`).
    pub role: String,
    /// Message text payload (redacted from `Debug` output).
    pub content: String,
}

impl fmt::Debug for AifmRelayMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmRelayMessage")
            .field("role", &self.role)
            .field("content", &"[REDACTED]")
            .field("content_len", &self.content.len())
            .finish()
    }
}

/// Model-proposed tool call returned by `AifmLlmRelayResponse` (arguments redacted in `Debug`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmRelayToolCall {
    /// Provider/relay-assigned correlation identifier for this tool call.
    pub id: String,
    /// Name of the invoked tool.
    pub name: String,
    /// Unexecuted JSON arguments (redacted from `Debug` output).
    pub arguments: serde_json::Value,
}

impl fmt::Debug for AifmRelayToolCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmRelayToolCall")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("arguments", &"[REDACTED]")
            .finish()
    }
}

/// Closed request DTO sent to `POST /internal/v1/worker-missions/llm-relay`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmLlmRelayRequest {
    /// Contract schema identifier (`aifm.worker-llm-relay-request.v2`).
    pub schema_version: String,
    /// Assigned AIFM mission UUID.
    pub mission_id: String,
    /// Assigned AIFM attempt UUID.
    pub attempt_id: String,
    /// Logical step identifier within the mission.
    pub step_id: String,
    /// Deterministic idempotency key scoping this LLM step call.
    pub idempotency_key: String,
    /// Optional model selector hint (e.g. `"claude-haiku-5-5"`).
    pub model_hint: Option<String>,
    /// Prompt messages (redacted from `Debug` output).
    pub messages: Vec<AifmRelayMessage>,
    /// Maximum generation output tokens requested.
    pub max_output_tokens: u32,
    /// Must be `true` to allow remote C14 relay dispatch; `false` forces local-only refusal.
    pub allow_external: bool,
}

impl fmt::Debug for AifmLlmRelayRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmLlmRelayRequest")
            .field("schema_version", &self.schema_version)
            .field("mission_id", &self.mission_id)
            .field("attempt_id", &self.attempt_id)
            .field("step_id", &self.step_id)
            .field("idempotency_key", &self.idempotency_key)
            .field("model_hint", &self.model_hint)
            .field("messages_count", &self.messages.len())
            .field("messages", &"[REDACTED]")
            .field("max_output_tokens", &self.max_output_tokens)
            .field("allow_external", &self.allow_external)
            .finish()
    }
}

impl AifmLlmRelayRequest {
    /// Validate closed schema version, correlation identifiers, and numeric bounds.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidRequest`] if any required field or bound is invalid.
    pub fn validate(&self) -> Result<(), AifmRelayError> {
        if self.schema_version != SCHEMA_LLM_RELAY_REQUEST_V2 {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("unexpected schema_version on AifmLlmRelayRequest"),
            });
        }
        validate_id_field("mission_id", &self.mission_id)?;
        validate_id_field("attempt_id", &self.attempt_id)?;
        validate_id_field("step_id", &self.step_id)?;
        validate_id_field("idempotency_key", &self.idempotency_key)?;
        if let Some(hint) = &self.model_hint
            && !is_valid_reported_model(hint)
        {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("model_hint exceeds bounds or contains control characters"),
            });
        }
        if self.messages.is_empty() || self.messages.len() > MAX_RELAY_MESSAGES {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("messages count outside 1..=256"),
            });
        }
        for msg in &self.messages {
            if msg.role.trim().is_empty()
                || msg.role.len() > 64
                || msg.role.chars().any(char::is_control)
            {
                return Err(AifmRelayError::InvalidRequest {
                    reason: String::from("message role invalid"),
                });
            }
        }
        if self.max_output_tokens == 0 || self.max_output_tokens > MAX_RELAY_OUTPUT_TOKENS {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("max_output_tokens outside 1..=131072"),
            });
        }
        Ok(())
    }
}

/// Token accounting and optional micro-USD C11 budget debit returned by C14.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmRelayUsageReceipt {
    /// Number of input prompt tokens metered by C14.
    pub input_tokens: u64,
    /// Number of output completion tokens metered by C14.
    pub output_tokens: u64,
    /// Number of cache-read tokens reported by C14.
    pub cache_read_tokens: u64,
    /// Number of cache-write tokens reported by C14.
    pub cache_write_tokens: u64,
    /// End-to-end provider/relay duration in milliseconds.
    pub duration_ms: u64,
    /// Optional C11 budget debit in micro-USD.
    pub budget_debited_micro_usd: Option<u64>,
}

/// Closed response DTO returned by `POST /internal/v1/worker-missions/llm-relay`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmLlmRelayResponse {
    /// Contract schema identifier (`aifm.worker-llm-relay-response.v2`).
    pub schema_version: String,
    /// Correlated mission identifier matching the request.
    pub mission_id: String,
    /// Correlated attempt identifier matching the request.
    pub attempt_id: String,
    /// Correlated step identifier matching the request.
    pub step_id: String,
    /// Correlated idempotency key matching the request.
    pub idempotency_key: String,
    /// Model identifier actually used by C14.
    pub model_used: String,
    /// Generated assistant text (redacted from `Debug` output).
    pub assistant_text: String,
    /// Model-proposed tool calls (arguments redacted from `Debug` output).
    pub tool_calls: Vec<AifmRelayToolCall>,
    /// Closed finish reason reported by C14 (e.g. `"stop"`, `"tool_calls"`, `"length"`).
    pub finish_reason: String,
    /// Usage and budget accounting receipt.
    pub usage_receipt: AifmRelayUsageReceipt,
}

impl fmt::Debug for AifmLlmRelayResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmLlmRelayResponse")
            .field("schema_version", &self.schema_version)
            .field("mission_id", &self.mission_id)
            .field("attempt_id", &self.attempt_id)
            .field("step_id", &self.step_id)
            .field("idempotency_key", &self.idempotency_key)
            .field("model_used", &self.model_used)
            .field("assistant_text", &"[REDACTED]")
            .field("assistant_text_len", &self.assistant_text.len())
            .field("tool_calls_count", &self.tool_calls.len())
            .field("finish_reason", &self.finish_reason)
            .field("usage_receipt", &self.usage_receipt)
            .finish()
    }
}

/// Provider trait injected by opt-in callers (e.g. reading projected pod token file) so
/// `unleash-model-router` stays completely decoupled from `unleash-aifm-bootstrap`.
pub trait AifmRelayTokenProvider: Send + Sync {
    /// Reread a fresh bearer token immediately before dispatching a relay `POST`.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::TokenUnavailable`] if the token cannot be read or is empty.
    fn read_bearer_token(&self) -> Result<Zeroizing<String>, AifmRelayError>;
}

/// Validated mTLS transport configuration for [`AifmC14RelayTransport`].
///
/// Contains strictly mTLS peer verification and client identity material — never LLM API keys
/// or OAuth credentials. Private keys are zeroized on drop and redacted from `Debug`/`Display`.
#[derive(Clone)]
pub struct AifmC14RelayConfig {
    base_url: String,
    ca_pem: Vec<u8>,
    client_identity_pem: Zeroizing<Vec<u8>>,
    connect_timeout: Duration,
    request_timeout: Duration,
    max_response_bytes: usize,
}

impl fmt::Debug for AifmC14RelayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmC14RelayConfig")
            .field("base_url", &redact_url_for_audit(&self.base_url))
            .field("has_ca_pem", &(!self.ca_pem.is_empty()))
            .field(
                "client_identity_pem",
                if self.client_identity_pem.is_empty() {
                    &"<empty>"
                } else {
                    &"[REDACTED]"
                },
            )
            .field("connect_timeout", &self.connect_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

impl fmt::Display for AifmC14RelayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AifmC14RelayConfig(base_url={}, client_identity=[REDACTED], connect_timeout_ms={}, request_timeout_ms={}, max_response_bytes={})",
            redact_url_for_audit(&self.base_url),
            self.connect_timeout.as_millis(),
            self.request_timeout.as_millis(),
            self.max_response_bytes,
        )
    }
}

impl AifmC14RelayConfig {
    /// Create a new mTLS configuration targeting `base_url` with pinned `ca_pem` and `client_identity_pem`.
    #[must_use]
    pub fn new(
        base_url: impl Into<String>,
        ca_pem: Vec<u8>,
        client_identity_pem: Zeroizing<Vec<u8>>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            ca_pem,
            client_identity_pem,
            connect_timeout: DEFAULT_RELAY_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_RELAY_REQUEST_TIMEOUT,
            max_response_bytes: MAX_RELAY_RESPONSE_BYTES,
        }
    }

    /// Override the TCP/TLS connect timeout.
    #[must_use]
    pub const fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Override the end-to-end request timeout.
    #[must_use]
    pub const fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Override the maximum response body size in bytes.
    #[must_use]
    pub const fn with_max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_bytes = max_bytes;
        self
    }

    /// Validate URL scheme, TLS material, and timeout bounds before building a client.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidConfig`] if any field violates transport constraints.
    pub fn validate(&self) -> Result<(Url, Vec<Certificate>, Identity), AifmRelayError> {
        let endpoint = validate_relay_base_url(&self.base_url)?;
        if self.connect_timeout.is_zero() || self.request_timeout.is_zero() {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("relay timeouts must be positive"),
            });
        }
        if self.connect_timeout > self.request_timeout {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("connect_timeout must not exceed request_timeout"),
            });
        }
        if self.max_response_bytes == 0 || self.max_response_bytes > MAX_RELAY_RESPONSE_BYTES {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("max_response_bytes outside 1..=1MiB"),
            });
        }
        if self.ca_pem.is_empty() {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("pinned server CA PEM cannot be empty"),
            });
        }
        let ca_certs = Certificate::from_pem_bundle(&self.ca_pem).map_err(|_| {
            AifmRelayError::InvalidConfig {
                reason: String::from("invalid server CA PEM bundle"),
            }
        })?;
        if ca_certs.is_empty() {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("server CA PEM bundle contained no certificates"),
            });
        }
        if self.client_identity_pem.is_empty() {
            return Err(AifmRelayError::InvalidConfig {
                reason: String::from("mTLS client identity PEM cannot be empty"),
            });
        }
        let identity = Identity::from_pem(&self.client_identity_pem).map_err(|_| {
            AifmRelayError::InvalidConfig {
                reason: String::from("invalid mTLS client identity PEM"),
            }
        })?;
        Ok((endpoint, ca_certs, identity))
    }
}

/// Closed, non-leaking errors emitted by [`AifmC14RelayTransport`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AifmRelayError {
    /// Relay configuration or TLS material is invalid.
    #[error("invalid AIFM C14 relay config: {reason}")]
    InvalidConfig {
        /// Human-readable static reason without secrets.
        reason: String,
    },
    /// Outbound relay request failed schema or size validation prior to network I/O.
    #[error("invalid AIFM C14 relay request: {reason}")]
    InvalidRequest {
        /// Human-readable static reason without prompt text.
        reason: String,
    },
    /// Caller's `ModelPolicy::Forbidden` blocked inference before token read or network I/O.
    #[error("model inference forbidden by ModelPolicy::Forbidden")]
    PolicyForbidden,
    /// `DataLocality::LocalOnly` or `allow_external=false` blocked cloud relay before network I/O.
    #[error("local-only data locality or allow_external=false blocks AIFM C14 relay")]
    LocalOnlyBlocksCloudRelay,
    /// Token provider failed or returned an unusable bearer token.
    #[error("AIFM relay bearer token unavailable: {reason}")]
    TokenUnavailable {
        /// Redacted token failure description.
        reason: String,
    },
    /// Connection failed cleanly prior to sending HTTP request bytes.
    #[error("failed to connect to AIFM C14 relay: {reason}")]
    ConnectFailed {
        /// Redacted connectivity description.
        reason: String,
    },
    /// Transport timeout or stream interruption after HTTP request transmission.
    ///
    /// Never treated as success and never automatically retried.
    #[error("AIFM C14 relay outcome unknown after transmission: {reason}")]
    OutcomeUnknown {
        /// Redacted interruption description.
        reason: String,
    },
    /// Relay returned a malformed response, unexpected schema, unknown field, or mismatched correlation.
    #[error("malformed AIFM C14 relay response: {reason}")]
    MalformedResponse {
        /// Description without response payload contents.
        reason: String,
    },
    /// Relay rejected authentication (`401`).
    #[error("AIFM C14 relay unauthorized (HTTP {status}, code={code})")]
    Unauthorized {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
    },
    /// Relay signaled that this mission or subject has been durably revoked.
    #[error("AIFM mission revoked (HTTP {status}, code={code})")]
    MissionRevoked {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
    },
    /// Relay rejected authorization (`403`, non-revocation).
    #[error("AIFM C14 relay forbidden (HTTP {status}, code={code})")]
    Forbidden {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
    },
    /// C11 budget exhausted or exceeded (`402`).
    #[error("AIFM C11 budget exceeded (HTTP {status}, code={code})")]
    BudgetExceeded {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
    },
    /// Relay returned `429 Too Many Requests` (non-retryable by transport).
    #[error("AIFM C14 relay rate limited (code={code}, retry_after_s={retry_after_s:?})")]
    RateLimited {
        /// Parsed `Retry-After` header in integer seconds, when present.
        retry_after_s: Option<u64>,
        /// Closed error code.
        code: String,
    },
    /// Relay returned another non-200 error status.
    #[error("AIFM C14 relay rejected request (HTTP {status}, code={code})")]
    Rejected {
        /// HTTP status code.
        status: u16,
        /// Closed error code.
        code: String,
        /// Explicit server `retryable` flag (`false` unless server states otherwise).
        retryable: bool,
    },
}

impl AifmRelayError {
    /// Indicates whether a higher-level orchestrator might retry an identical idempotent request.
    ///
    /// Always `false` for `PolicyForbidden`, `LocalOnlyBlocksCloudRelay`, `OutcomeUnknown`,
    /// `Unauthorized`, `MissionRevoked`, `Forbidden`, `BudgetExceeded`, `RateLimited`,
    /// `InvalidConfig`, `InvalidRequest`, and `MalformedResponse`.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Rejected {
                retryable: true,
                ..
            }
        )
    }
}

/// Strictly pinned mTLS HTTPS transport to AIFM C14 (`POST /internal/v1/worker-missions/llm-relay`).
pub struct AifmC14RelayTransport {
    config: AifmC14RelayConfig,
    relay_url: Url,
    client: Client,
    token_provider: Arc<dyn AifmRelayTokenProvider>,
}

impl fmt::Debug for AifmC14RelayTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmC14RelayTransport")
            .field("config", &self.config)
            .field("relay_url", &redact_url_for_audit(self.relay_url.as_str()))
            .field("token_provider", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl AifmC14RelayTransport {
    /// Construct the mTLS relay transport with pinned server CA, client identity, no proxy,
    /// no redirects, and zero automatic retries.
    ///
    /// # Errors
    /// Returns [`AifmRelayError::InvalidConfig`] if TLS material, URL, or bounds are invalid.
    pub fn new(
        config: AifmC14RelayConfig,
        token_provider: Arc<dyn AifmRelayTokenProvider>,
    ) -> Result<Self, AifmRelayError> {
        let (base, ca_certs, identity) = config.validate()?;
        let relay_url = append_relay_path(&base)?;
        let client = Client::builder()
            .tls_backend_rustls()
            .https_only(true)
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .tls_certs_only(ca_certs)
            .identity(identity)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .retry(reqwest::retry::never())
            .connect_timeout(config.connect_timeout)
            .read_timeout(config.request_timeout)
            .timeout(config.request_timeout)
            .build()
            .map_err(|_| AifmRelayError::InvalidConfig {
                reason: String::from("failed to build rustls mTLS relay HTTP client"),
            })?;

        Ok(Self {
            config,
            relay_url,
            client,
            token_provider,
        })
    }

    /// Execute one non-retried relay inference call after enforcing `model_policy`, `data_locality`,
    /// `allow_external`, request validation, and fresh bearer token loading.
    ///
    /// # Errors
    /// Refuses locally with zero HTTP traffic when policy or locality forbids cloud relay, or
    /// returns typed [`AifmRelayError`] values (`OutcomeUnknown` on post-send drop/timeout).
    pub async fn relay(
        &self,
        model_policy: ModelPolicy,
        data_locality: DataLocality,
        request: &AifmLlmRelayRequest,
    ) -> Result<AifmLlmRelayResponse, AifmRelayError> {
        if model_policy == ModelPolicy::Forbidden {
            return Err(AifmRelayError::PolicyForbidden);
        }
        if data_locality == DataLocality::LocalOnly || !request.allow_external {
            return Err(AifmRelayError::LocalOnlyBlocksCloudRelay);
        }
        request.validate()?;

        let body_json =
            serde_json::to_string(request).map_err(|_| AifmRelayError::InvalidRequest {
                reason: String::from("failed to serialize AifmLlmRelayRequest"),
            })?;
        if body_json.len() > MAX_RELAY_REQUEST_BYTES {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("serialized relay request exceeds 512 KiB"),
            });
        }

        // Reread projected bearer token fresh on EVERY POST (ADR-24 / ADR-25).
        let token = self.read_fresh_token().await?;
        if !token.is_empty() && body_json.contains(token.as_str()) {
            return Err(AifmRelayError::InvalidRequest {
                reason: String::from("relay request payload must never contain bearer token"),
            });
        }
        let auth_header = build_sensitive_bearer_header(&token)?;

        let redacted_url = redact_url_for_audit(self.relay_url.as_str());
        let fut = async {
            let mut response = self
                .client
                .post(self.relay_url.clone())
                .header(ACCEPT, "application/json")
                .header(CONTENT_TYPE, "application/json")
                .header(AUTHORIZATION, auth_header)
                .body(body_json)
                .send()
                .await
                .map_err(|err| map_send_error(&err, &redacted_url))?;

            let status = response.status();
            if status.is_redirection() {
                return Err(AifmRelayError::MalformedResponse {
                    reason: format!("unexpected HTTP redirection {}", status.as_u16()),
                });
            }

            if status == StatusCode::OK {
                validate_json_content_type(&response)?;
                let text =
                    read_bounded_utf8(&mut response, self.config.max_response_bytes, false).await?;
                let parsed: AifmLlmRelayResponse =
                    from_json_str_strict(&text).map_err(|_| AifmRelayError::MalformedResponse {
                        reason: String::from("relay response JSON failed strict schema decoding"),
                    })?;
                validate_relay_response(&parsed, request)?;
                return Ok(parsed);
            }

            let headers = response.headers().clone();
            let err_text = read_bounded_utf8(&mut response, MAX_RELAY_ERROR_BYTES, true)
                .await
                .unwrap_or_default();
            Err(classify_error_reply(status, &headers, &err_text))
        };

        tokio::time::timeout(self.config.request_timeout, fut)
            .await
            .map_err(|_| AifmRelayError::OutcomeUnknown {
                reason: format!("request timed out talking to {redacted_url}"),
            })?
    }

    async fn read_fresh_token(&self) -> Result<Zeroizing<String>, AifmRelayError> {
        let provider = Arc::clone(&self.token_provider);
        let token = tokio::task::spawn_blocking(move || provider.read_bearer_token())
            .await
            .map_err(|err| AifmRelayError::TokenUnavailable {
                reason: format!("token reader task failed: {err}"),
            })??;
        if token.trim().is_empty() || token.bytes().any(|b| b.is_ascii_control()) {
            return Err(AifmRelayError::TokenUnavailable {
                reason: String::from("bearer token is empty or contains control characters"),
            });
        }
        Ok(token)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AifmRelayErrorEnvelope {
    schema_version: String,
    code: String,
    #[serde(default)]
    retryable: bool,
    #[serde(default)]
    message: Option<String>,
}

fn build_sensitive_bearer_header(token: &Zeroizing<String>) -> Result<HeaderValue, AifmRelayError> {
    let raw = Zeroizing::new(format!("Bearer {}", token.as_str()));
    let mut header =
        HeaderValue::from_str(raw.as_str()).map_err(|_| AifmRelayError::TokenUnavailable {
            reason: String::from("bearer token cannot be represented as HTTP Authorization header"),
        })?;
    header.set_sensitive(true);
    Ok(header)
}

fn map_send_error(err: &reqwest::Error, redacted_url: &str) -> AifmRelayError {
    if err.is_connect() && !err.is_timeout() {
        AifmRelayError::ConnectFailed {
            reason: format!("mTLS connect refused or unreachable for {redacted_url}"),
        }
    } else if err.is_timeout() {
        AifmRelayError::OutcomeUnknown {
            reason: format!("HTTP timeout waiting for {redacted_url}"),
        }
    } else {
        AifmRelayError::OutcomeUnknown {
            reason: format!("connection dropped or failed mid-exchange with {redacted_url}"),
        }
    }
}

fn validate_json_content_type(response: &reqwest::Response) -> Result<(), AifmRelayError> {
    let Some(raw) = response.headers().get(CONTENT_TYPE) else {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("missing Content-Type header"),
        });
    };
    let Ok(ct) = raw.to_str() else {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("non-ASCII Content-Type header"),
        });
    };
    let media = ct.split(';').next().unwrap_or("").trim();
    if media.eq_ignore_ascii_case("application/json")
        || media.to_ascii_lowercase().ends_with("+json")
    {
        Ok(())
    } else {
        Err(AifmRelayError::MalformedResponse {
            reason: String::from("non-JSON Content-Type rejected"),
        })
    }
}

async fn read_bounded_utf8(
    response: &mut reqwest::Response,
    max_bytes: usize,
    allow_empty: bool,
) -> Result<String, AifmRelayError> {
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if response
        .content_length()
        .is_some_and(|declared| declared > max_u64)
    {
        return Err(AifmRelayError::MalformedResponse {
            reason: format!("declared Content-Length exceeds {max_bytes} bytes"),
        });
    }

    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| AifmRelayError::OutcomeUnknown {
            reason: String::from("HTTP response body truncated or interrupted mid-stream"),
        })?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AifmRelayError::MalformedResponse {
                reason: format!("response body exceeds {max_bytes} bytes"),
            });
        }
        buf.extend_from_slice(&chunk);
    }

    if buf.is_empty() {
        return if allow_empty {
            Ok(String::new())
        } else {
            Err(AifmRelayError::MalformedResponse {
                reason: String::from("empty HTTP 200 relay response body"),
            })
        };
    }

    String::from_utf8(buf).map_err(|_| AifmRelayError::MalformedResponse {
        reason: String::from("relay response body is not valid UTF-8"),
    })
}

fn validate_relay_response(
    resp: &AifmLlmRelayResponse,
    req: &AifmLlmRelayRequest,
) -> Result<(), AifmRelayError> {
    if resp.schema_version != SCHEMA_LLM_RELAY_RESPONSE_V2 {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("unexpected response schema_version"),
        });
    }
    if resp.mission_id != req.mission_id
        || resp.attempt_id != req.attempt_id
        || resp.step_id != req.step_id
        || resp.idempotency_key != req.idempotency_key
    {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("relay response correlation fields mismatch request"),
        });
    }
    if !is_valid_reported_model(&resp.model_used) {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("invalid model_used in relay response"),
        });
    }
    if resp.finish_reason.trim().is_empty()
        || resp.finish_reason.len() > 64
        || resp.finish_reason.chars().any(char::is_control)
    {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("invalid finish_reason in relay response"),
        });
    }
    if resp.tool_calls.len() > MAX_RELAY_TOOL_CALLS {
        return Err(AifmRelayError::MalformedResponse {
            reason: String::from("tool_calls exceeds bounded limit"),
        });
    }
    for tc in &resp.tool_calls {
        validate_response_id("tool_call.id", &tc.id)?;
        validate_response_id("tool_call.name", &tc.name)?;
    }
    Ok(())
}

fn validate_response_id(label: &str, value: &str) -> Result<(), AifmRelayError> {
    if value.trim().is_empty()
        || value.len() > MAX_CORRELATION_ID_LEN
        || value.chars().any(char::is_control)
    {
        return Err(AifmRelayError::MalformedResponse {
            reason: format!("invalid '{label}' field in relay response"),
        });
    }
    Ok(())
}

fn classify_error_reply(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &str,
) -> AifmRelayError {
    let parsed = (!body.trim().is_empty())
        .then(|| from_json_str_strict::<AifmRelayErrorEnvelope>(body).ok())
        .flatten()
        .filter(|env| {
            env.schema_version == SCHEMA_ERROR_V1
                && is_closed_error_code(&env.code)
                && env.message.as_deref().is_none_or(|m| m.len() <= 512)
        });

    let code = parsed.as_ref().map_or_else(
        || format!("HTTP_{}", status.as_u16()),
        |env| env.code.clone(),
    );
    let retry_after_s = parse_retry_after_secs(headers);
    let status_u16 = status.as_u16();

    if code == "MISSION_REVOKED" || code == "SUBJECT_REVOKED" {
        return AifmRelayError::MissionRevoked {
            status: status_u16,
            code,
        };
    }

    match status {
        StatusCode::UNAUTHORIZED => AifmRelayError::Unauthorized {
            status: status_u16,
            code,
        },
        StatusCode::PAYMENT_REQUIRED => AifmRelayError::BudgetExceeded {
            status: status_u16,
            code,
        },
        StatusCode::FORBIDDEN => AifmRelayError::Forbidden {
            status: status_u16,
            code,
        },
        StatusCode::TOO_MANY_REQUESTS => AifmRelayError::RateLimited {
            retry_after_s,
            code,
        },
        _ => AifmRelayError::Rejected {
            status: status_u16,
            code,
            retryable: parsed.is_some_and(|env| env.retryable),
        },
    }
}

fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let mut values = headers.get_all(RETRY_AFTER).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()?.trim().parse::<u64>().ok()
}

fn is_closed_error_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_ERROR_CODE_LEN
        && code
            .bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
}

fn validate_id_field(label: &str, value: &str) -> Result<(), AifmRelayError> {
    if value.trim().is_empty()
        || value.len() > MAX_CORRELATION_ID_LEN
        || value.chars().any(char::is_control)
    {
        return Err(AifmRelayError::InvalidRequest {
            reason: format!("invalid '{label}' field"),
        });
    }
    Ok(())
}

fn validate_relay_base_url(raw: &str) -> Result<Url, AifmRelayError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from("relay base_url empty or contains control characters"),
        });
    }
    let url = Url::parse(trimmed).map_err(|_| AifmRelayError::InvalidConfig {
        reason: String::from("invalid relay base_url syntax"),
    })?;
    if url.cannot_be_a_base()
        || url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from(
                "relay base_url must be HTTPS without userinfo, query, or fragment",
            ),
        });
    }
    let Some(host) = url.host_str() else {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from("relay base_url missing host"),
        });
    };
    if host.is_empty()
        || url.port() == Some(0)
        || url.port_or_known_default().is_none_or(|p| p == 0)
    {
        return Err(AifmRelayError::InvalidConfig {
            reason: String::from("relay base_url host or port invalid"),
        });
    }
    Ok(url)
}

fn append_relay_path(base: &Url) -> Result<Url, AifmRelayError> {
    let mut url = base.clone();
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|()| AifmRelayError::InvalidConfig {
                reason: String::from("relay base_url cannot take path segments"),
            })?;
        segments.pop_if_empty();
        for seg in LLM_RELAY_PATH.trim_start_matches('/').split('/') {
            segments.push(seg);
        }
    }
    Ok(url)
}

const _: usize = MAX_MODEL_NAME;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_rejects_non_https_empty_pem_and_invalid_bounds() {
        let bad_http = AifmC14RelayConfig::new(
            "http://127.0.0.1:8443",
            b"ca".to_vec(),
            Zeroizing::new(b"id".to_vec()),
        );
        assert!(matches!(
            bad_http.validate(),
            Err(AifmRelayError::InvalidConfig { .. })
        ));

        let empty_ca = AifmC14RelayConfig::new(
            "https://127.0.0.1:8443",
            Vec::new(),
            Zeroizing::new(b"id".to_vec()),
        );
        assert!(matches!(
            empty_ca.validate(),
            Err(AifmRelayError::InvalidConfig { .. })
        ));

        let inverted_timeouts = AifmC14RelayConfig::new(
            "https://127.0.0.1:8443",
            b"invalid".to_vec(),
            Zeroizing::new(b"invalid".to_vec()),
        )
        .with_connect_timeout(Duration::from_secs(10))
        .with_request_timeout(Duration::from_secs(2));
        assert!(matches!(
            inverted_timeouts.validate(),
            Err(AifmRelayError::InvalidConfig { .. })
        ));

        let zero_bytes = AifmC14RelayConfig::new(
            "https://127.0.0.1:8443",
            b"invalid".to_vec(),
            Zeroizing::new(b"invalid".to_vec()),
        )
        .with_max_response_bytes(0);
        assert!(matches!(
            zero_bytes.validate(),
            Err(AifmRelayError::InvalidConfig { .. })
        ));
    }

    #[test]
    fn validate_request_enforces_schema_messages_and_token_bounds() {
        let base = AifmLlmRelayRequest {
            schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
            mission_id: String::from("m-1"),
            attempt_id: String::from("a-1"),
            step_id: String::from("s-1"),
            idempotency_key: String::from("k-1"),
            model_hint: Some(String::from("claude-haiku-5-5")),
            messages: vec![AifmRelayMessage {
                role: String::from("user"),
                content: String::from("hello"),
            }],
            max_output_tokens: 128,
            allow_external: true,
        };
        assert!(base.validate().is_ok());

        let mut bad_schema = base.clone();
        bad_schema.schema_version = String::from("wrong.v1");
        assert!(matches!(
            bad_schema.validate(),
            Err(AifmRelayError::InvalidRequest { .. })
        ));

        let mut empty_msgs = base.clone();
        empty_msgs.messages.clear();
        assert!(matches!(
            empty_msgs.validate(),
            Err(AifmRelayError::InvalidRequest { .. })
        ));

        let mut zero_tokens = base;
        zero_tokens.max_output_tokens = 0;
        assert!(matches!(
            zero_tokens.validate(),
            Err(AifmRelayError::InvalidRequest { .. })
        ));
    }
}

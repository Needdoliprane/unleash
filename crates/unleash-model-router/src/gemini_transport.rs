// SPDX-License-Identifier: Apache-2.0
//! Native Google Gemini `reqwest` + `rustls` transport (`ADR-28` Axe B).
//!
//! Provides both:
//! - Hardened direct operations via `GeminiTransport` for streaming
//!   (`:streamGenerateContent?alt=sse`), non-streaming (`:generateContent`), and explicit passive
//!   model inventory (`GET .../models` decoded into `GeminiModelsInventory`).
//! - Single-attempt `ActionBroker`-authorized execution via `GeminiRequest` and
//!   `execute_gemini`, matching the effect-boundary guarantees of `anthropic_transport` and
//!   `transport`.
//!
//! ## Security & INV-052 invariants
//! - Credentials are ALWAYS injected via HTTP headers (`x-goog-api-key` for Google AI Studio or
//!   `Authorization: Bearer` for Vertex AI), marked `set_sensitive(true)` and stored in
//!   `zeroize::Zeroizing`.
//! - **INV-052 hard guard**: any URL containing `key=` or any query parameter other than
//!   `alt=sse` (for streaming generation) is rejected fail-closed BEFORE any socket is opened.
//! - TLS uses `rustls` exclusively (`https_only(true)`, `no_proxy()`, `redirect(Policy::none())`,
//!   `retry(never())`), with optional private CA roots (`reqwest::Certificate`) and ZERO
//!   `danger_accept_invalid_certs`.
//! - Responses are bounded to 1 MiB (`MAX_GEMINI_RESPONSE_BYTES`).
//! - Never leaks credentials, raw URLs with query strings, or untrusted response bodies in
//!   `Debug` or error values.

#![forbid(unsafe_code)]

use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use reqwest::{Certificate, Client, Url};
use serde_json::{Value, json};
use thiserror::Error;
use unleash_action_broker::{
    ActionBrokerError, ActionExecutionFailure, ActionExecutionResult, ActionExecutorPort,
    ActionIntent, ActionReceipt, AuthorizationDecision, BoxFuture, EffectsClass, ExecutorKind,
    NormalizedResourceRef, ResolvedSecret,
};
use unleash_domain::{
    ActionId, ActionState, AuthorizationEvaluationId, ClockPort, DataLocality, DispatchId,
    SecretRef, Sha256Digest,
};
use unleash_platform::redact_url_for_audit;
use unleash_protocol::provider_inventory::{GeminiModelsInventory, MAX_INVENTORY_LIST_BYTES};
use unleash_protocol::provider_profile::ProviderEndpointDestination;
use unleash_protocol::{canonical_sha256, from_json_str_strict};
use zeroize::Zeroizing;

use crate::gemini::{
    GeminiGenerateRequestBody, GeminiOutcome, GeminiRefusalReason, GeminiStream,
    GeminiThoughtSignature, GeminiUsage, decode_generate_content_response,
    validate_gemini_model_id,
};
use crate::provider_answer::{
    ModelDivergence, ProviderAnswer, ProviderRefusal, RefusedByProvider, classify_provider_answer,
};
use crate::transport::{
    BrokerDispatch, ProfileRef, RateLimited, RemoteHttpsDnsResolver, RetryAfter, TransportError,
    parse_retry_after,
};

/// Default base URL for the Google Gemini Developer API.
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// Distinct broker verb for streaming Gemini generation.
pub const GEMINI_STREAM_VERB: &str = "model.gemini.stream";
/// Distinct broker verb for non-streaming Gemini generation.
pub const GEMINI_GENERATE_VERB: &str = "model.gemini.generate";
/// Distinct broker verb for passive Gemini model inventory discovery.
pub const GEMINI_INVENTORY_VERB: &str = "model.gemini.inventory";
/// Maximum response body size accepted from Gemini endpoints (1 MiB).
pub const MAX_GEMINI_RESPONSE_BYTES: usize = MAX_INVENTORY_LIST_BYTES;
/// Default TCP/TLS connect timeout.
pub const DEFAULT_GEMINI_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Default socket read timeout.
pub const DEFAULT_GEMINI_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Default whole-request timeout.
pub const DEFAULT_GEMINI_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);

const HEADER_X_GOOG_API_KEY: HeaderName = HeaderName::from_static("x-goog-api-key");

/// Authentication header strategy for native Google Gemini endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeminiAuthMode {
    /// Google AI Studio / Gemini Developer API: injects `x-goog-api-key: <secret>`.
    GoogleApiKey,
    /// Google Cloud Vertex AI: injects `Authorization: Bearer <token>`.
    VertexBearer,
}

impl GeminiAuthMode {
    const fn manifest_label(self) -> &'static str {
        match self {
            Self::GoogleApiKey => "x-goog-api-key",
            Self::VertexBearer => "authorization_bearer",
        }
    }

    const fn provider_label(self) -> &'static str {
        match self {
            Self::GoogleApiKey => "google_gemini",
            Self::VertexBearer => "google_vertex",
        }
    }
}

/// Zeroized, redacted credential container for native Gemini HTTP header authentication.
pub struct GeminiCredential {
    secret: Zeroizing<String>,
}

impl fmt::Debug for GeminiCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GeminiCredential([REDACTED])")
    }
}

impl GeminiCredential {
    /// Construct a validated, zeroized credential; never placed in URLs or logs.
    ///
    /// # Errors
    /// Rejects empty or control-character credentials.
    pub fn new(secret: impl Into<String>) -> Result<Self, GeminiTransportError> {
        let secret = Zeroizing::new(secret.into());
        if secret.is_empty() || secret.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(GeminiTransportError::InvalidCredential);
        }
        Ok(Self { secret })
    }

    /// Borrow a broker-resolved secret into a zeroized credential buffer.
    ///
    /// # Errors
    /// Rejects empty or control-character secrets.
    pub fn from_resolved_secret(secret: &ResolvedSecret) -> Result<Self, GeminiTransportError> {
        Self::new(secret.expose_for_transport())
    }

    fn expose(&self) -> &str {
        self.secret.as_str()
    }
}

/// Closed, non-leaking errors returned by [`GeminiTransport`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GeminiTransportError {
    /// **INV-052**: URL carried `key=` or a secret-bearing query parameter; rejected pre-network.
    #[error("INV-052 violation: secret or key query parameter forbidden in Gemini URL")]
    SecretQueryForbidden,
    /// **INV-052**: URL carried a query parameter other than the allowed `alt=sse` streaming flag.
    #[error("INV-052 violation: unsupported query parameter in Gemini URL")]
    ForbiddenQueryParameter,
    /// Endpoint URL is not a valid pinned HTTPS destination.
    #[error("invalid Gemini HTTPS endpoint URL")]
    InvalidUrl,
    /// Transport configuration or timeouts are invalid.
    #[error("invalid Gemini transport configuration: {reason}")]
    InvalidConfig {
        /// Static, non-secret diagnostic message.
        reason: &'static str,
    },
    /// Outbound model ID or request body failed pre-network validation.
    #[error("invalid Gemini request: {reason}")]
    InvalidRequest {
        /// Static, non-secret diagnostic message.
        reason: &'static str,
    },
    /// Credential is empty or cannot be encoded as a valid HTTP header value.
    #[error("invalid Gemini credential")]
    InvalidCredential,
    /// Provider explicitly refused the request before generation (`400`/`401`/`403`/`404`/`413`/`415`/`422`).
    #[error("Gemini provider refused request (HTTP {status}: {refusal:?})")]
    ProviderRefused {
        /// HTTP status code received.
        status: u16,
        /// Closed refusal classification.
        refusal: ProviderRefusal,
    },
    /// Provider returned `429 Too Many Requests` (no automatic retry performed).
    #[error("Gemini provider rate limited (retry_after={retry_after:?})")]
    RateLimited {
        /// Bounded interpretation of `Retry-After`.
        retry_after: RetryAfter,
    },
    /// Transient server error (`5xx`), disconnect, timeout, redirect, or malformed/truncated stream.
    #[error("Gemini transport outcome unknown: {reason}")]
    OutcomeUnknown {
        /// Closed, non-secret reason code.
        reason: &'static str,
    },
}

/// Enforce the **INV-052** hard guard on a Gemini URL before any network I/O.
///
/// Rejects:
/// - Any raw or parsed query containing `key=` (case-insensitive) → [`GeminiTransportError::SecretQueryForbidden`].
/// - Any query parameter other than exact `alt=sse` (only when `allow_alt_sse` is `true`) → [`GeminiTransportError::ForbiddenQueryParameter`].
/// - Non-HTTPS scheme, credentials in URL (`user:pass@host`), fragments, missing host, or
///   forbidden remote IP literals (`unleash_protocol::is_forbidden_remote_ip`).
///
/// # Errors
/// Returns a closed [`GeminiTransportError`] without echoing any secret query value.
pub fn validate_gemini_url(
    raw_url: &str,
    allow_alt_sse: bool,
) -> Result<Url, GeminiTransportError> {
    if let Some((_, raw_query)) = raw_url.split_once('?') {
        let query_only = raw_query.split('#').next().unwrap_or(raw_query);
        if contains_key_query_param(query_only) {
            return Err(GeminiTransportError::SecretQueryForbidden);
        }
    }

    let url = Url::parse(raw_url).map_err(|_| GeminiTransportError::InvalidUrl)?;

    if let Some(query) = url.query() {
        if contains_key_query_param(query) {
            return Err(GeminiTransportError::SecretQueryForbidden);
        }
        if !allow_alt_sse {
            return Err(GeminiTransportError::ForbiddenQueryParameter);
        }
        let pairs: Vec<_> = url.query_pairs().collect();
        let is_exact_alt_sse = query == "alt=sse"
            && pairs.len() == 1
            && pairs
                .first()
                .is_some_and(|(k, v)| k.as_ref() == "alt" && v.as_ref() == "sse");
        if !is_exact_alt_sse {
            return Err(GeminiTransportError::ForbiddenQueryParameter);
        }
    }

    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.host_str().is_some_and(|host| {
            host.trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(unleash_protocol::is_forbidden_remote_ip)
        })
    {
        return Err(GeminiTransportError::InvalidUrl);
    }

    Ok(url)
}

fn contains_key_query_param(query: &str) -> bool {
    for part in query.split('&') {
        let name = part.split_once('=').map_or(part, |(k, _)| k);
        if name.trim().eq_ignore_ascii_case("key") || name.trim().eq_ignore_ascii_case("api_key") {
            return true;
        }
    }
    false
}

/// Derive a hardened Gemini generation endpoint URL (`:streamGenerateContent?alt=sse` or
/// `:generateContent`) from a base URL and arbitrary validated model ID.
///
/// # Errors
/// Rejects `?key=` / invalid query parameters (`INV-052`), non-HTTPS URLs, or invalid model IDs.
pub fn build_gemini_generate_url(
    base_url: &str,
    model: &str,
    stream: bool,
) -> Result<Url, GeminiTransportError> {
    let mut url = validate_gemini_url(base_url, false)?;
    let clean_model =
        validate_gemini_model_id(model).map_err(|_| GeminiTransportError::InvalidRequest {
            reason: "invalid Gemini model identifier",
        })?;
    let action = if stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let trimmed = url.path().trim_end_matches('/');
    let target_path =
        if clean_model.starts_with("projects/") || clean_model.starts_with("endpoints/") {
            if trimmed.is_empty() {
                format!("/v1/{clean_model}:{action}")
            } else {
                format!("{trimmed}/{clean_model}:{action}")
            }
        } else if trimmed.is_empty() {
            format!("/v1beta/models/{clean_model}:{action}")
        } else if trimmed.ends_with("/models") || trimmed.ends_with("/endpoints") {
            format!("{trimmed}/{clean_model}:{action}")
        } else {
            format!("{trimmed}/models/{clean_model}:{action}")
        };
    url.set_path(&target_path);
    url.set_query(if stream { Some("alt=sse") } else { None });
    validate_gemini_url(url.as_str(), stream)
}

/// Derive a hardened Gemini generation URL from a validated [`ProviderEndpointDestination`].
///
/// # Errors
/// Returns [`GeminiTransportError::InvalidUrl`] or [`GeminiTransportError::InvalidRequest`] if
/// the destination or model cannot form an HTTPS Gemini generation endpoint.
pub fn build_gemini_generate_url_from_destination(
    destination: &ProviderEndpointDestination,
    model: &str,
    stream: bool,
) -> Result<Url, GeminiTransportError> {
    let raw = destination
        .gemini_generate_endpoint(model, stream)
        .ok_or(GeminiTransportError::InvalidUrl)?;
    validate_gemini_url(&raw, stream)
}

/// Derive the passive Gemini model inventory endpoint (`GET {base}/v1beta/models` or
/// `{prefix}/models`), strictly forbidding any query parameters (`INV-052`).
///
/// # Errors
/// Rejects `?key=` / any query parameter, non-HTTPS URLs, or forbidden IP literals.
pub fn build_gemini_inventory_url(base_url: &str) -> Result<Url, GeminiTransportError> {
    let mut url = validate_gemini_url(base_url, false)?;
    let trimmed = url.path().trim_end_matches('/');
    let target_path = if trimmed.is_empty() {
        "/v1beta/models".to_owned()
    } else if trimmed.ends_with("/models") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/models")
    };
    url.set_path(&target_path);
    url.set_query(None);
    validate_gemini_url(url.as_str(), false)
}

/// Derive the passive Gemini model inventory URL from a [`ProviderEndpointDestination`].
///
/// # Errors
/// Rejects non-HTTPS or forbidden destinations.
pub fn build_gemini_inventory_url_from_destination(
    destination: &ProviderEndpointDestination,
) -> Result<Url, GeminiTransportError> {
    let raw = destination
        .gemini_models_inventory_endpoint()
        .ok_or(GeminiTransportError::InvalidUrl)?;
    validate_gemini_url(&raw, false)
}

/// Configuration for [`GeminiTransport`].
#[derive(Clone)]
pub struct GeminiTransportConfig {
    /// Base HTTPS URL (defaults to [`DEFAULT_GEMINI_BASE_URL`], or a Vertex AI / proxy base).
    pub base_url: String,
    /// Authentication header mode (`x-goog-api-key` vs `Authorization: Bearer`).
    pub auth_mode: GeminiAuthMode,
    /// Optional private CA root certificates (e.g. self-hosted proxy or test fixture CA).
    /// When non-empty, only these roots are trusted; `danger_accept_invalid_certs` is NEVER used.
    pub custom_ca_certs: Vec<Certificate>,
    /// TCP/TLS connect timeout.
    pub connect_timeout: Duration,
    /// Per-read idle timeout.
    pub read_timeout: Duration,
    /// Total request deadline.
    pub total_timeout: Duration,
    /// Maximum response size in bytes (bounded at [`MAX_GEMINI_RESPONSE_BYTES`]).
    pub max_response_bytes: usize,
}

impl fmt::Debug for GeminiTransportConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiTransportConfig")
            .field("base_url", &redact_url_for_audit(&self.base_url))
            .field("auth_mode", &self.auth_mode)
            .field("custom_ca_certs_count", &self.custom_ca_certs.len())
            .field("connect_timeout", &self.connect_timeout)
            .field("read_timeout", &self.read_timeout)
            .field("total_timeout", &self.total_timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

impl GeminiTransportConfig {
    /// Build a default Google AI Studio configuration (`https://generativelanguage.googleapis.com`,
    /// `x-goog-api-key`).
    #[must_use]
    pub fn google_ai_default() -> Self {
        Self::new(DEFAULT_GEMINI_BASE_URL, GeminiAuthMode::GoogleApiKey)
    }

    /// Build a transport configuration for a given base HTTPS URL and authentication mode.
    #[must_use]
    pub fn new(base_url: impl Into<String>, auth_mode: GeminiAuthMode) -> Self {
        Self {
            base_url: base_url.into(),
            auth_mode,
            custom_ca_certs: Vec::new(),
            connect_timeout: DEFAULT_GEMINI_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_GEMINI_READ_TIMEOUT,
            total_timeout: DEFAULT_GEMINI_TOTAL_TIMEOUT,
            max_response_bytes: MAX_GEMINI_RESPONSE_BYTES,
        }
    }

    /// Pin custom private CA root certificates (zero `danger_accept_invalid_certs`).
    #[must_use]
    pub fn with_custom_ca_certs(mut self, certs: Vec<Certificate>) -> Self {
        self.custom_ca_certs = certs;
        self
    }

    /// Override connect, read, and total timeouts.
    #[must_use]
    pub const fn with_timeouts(
        mut self,
        connect_timeout: Duration,
        read_timeout: Duration,
        total_timeout: Duration,
    ) -> Self {
        self.connect_timeout = connect_timeout;
        self.read_timeout = read_timeout;
        self.total_timeout = total_timeout;
        self
    }

    /// Override the maximum response body bound (must be in `1..=MAX_GEMINI_RESPONSE_BYTES`).
    #[must_use]
    pub const fn with_max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }
}

/// Completed result of a direct [`GeminiTransport`] generation call.
#[derive(Debug, Clone, PartialEq)]
pub struct GeminiGenerateResponse {
    /// Validated terminal outcome (`Complete`, `Truncated`, `Refusal`, or `InvalidSchema`).
    pub outcome: GeminiOutcome,
    /// Last validated `usageMetadata` snapshot, if observed.
    pub observed_usage: Option<GeminiUsage>,
    /// Reported-vs-requested model divergence signal, if the provider named a different model.
    pub divergence: Option<ModelDivergence>,
    /// Reported `responseId`, if present.
    pub response_id: Option<String>,
    /// Sanitized provider request correlation header, if present.
    pub provider_request_id: Option<String>,
}

/// Hardened native Google Gemini `reqwest` + `rustls` transport.
pub struct GeminiTransport {
    base_url: Url,
    auth_mode: GeminiAuthMode,
    max_response_bytes: usize,
    client: Client,
}

impl fmt::Debug for GeminiTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiTransport")
            .field("base_url", &redact_url_for_audit(self.base_url.as_str()))
            .field("auth_mode", &self.auth_mode)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish_non_exhaustive()
    }
}

fn build_hardened_client(
    connect_timeout: Duration,
    read_timeout: Duration,
    total_timeout: Duration,
    custom_ca_certs: Vec<Certificate>,
) -> Result<Client, GeminiTransportError> {
    let mut builder = Client::builder()
        .tls_backend_rustls()
        .https_only(true)
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .dns_resolver(Arc::new(RemoteHttpsDnsResolver {
            allow_loopback: cfg!(test),
        }))
        .connect_timeout(connect_timeout)
        .read_timeout(read_timeout)
        .timeout(total_timeout);
    if !custom_ca_certs.is_empty() {
        builder = builder.tls_certs_only(custom_ca_certs);
    }
    builder
        .build()
        .map_err(|_| GeminiTransportError::InvalidConfig {
            reason: "failed to construct hardened rustls HTTP client",
        })
}

fn build_auth_header(
    auth_mode: GeminiAuthMode,
    credential: &GeminiCredential,
) -> Result<(HeaderName, HeaderValue), GeminiTransportError> {
    match auth_mode {
        GeminiAuthMode::GoogleApiKey => {
            let mut val = HeaderValue::from_str(credential.expose())
                .map_err(|_| GeminiTransportError::InvalidCredential)?;
            val.set_sensitive(true);
            Ok((HEADER_X_GOOG_API_KEY, val))
        }
        GeminiAuthMode::VertexBearer => {
            let bearer = Zeroizing::new(format!("Bearer {}", credential.expose()));
            let mut val = HeaderValue::from_str(bearer.as_str())
                .map_err(|_| GeminiTransportError::InvalidCredential)?;
            val.set_sensitive(true);
            Ok((AUTHORIZATION, val))
        }
    }
}

fn extract_provider_request_id(
    headers: &reqwest::header::HeaderMap,
    credential: &GeminiCredential,
) -> Option<String> {
    for name in ["x-request-id", "x-goog-request-id", "request-id"] {
        if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| {
            !v.is_empty()
                && v.len() <= 256
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b))
                && !v.contains(credential.expose())
        }) {
            return Some(value.to_owned());
        }
    }
    None
}

fn check_http_status(response: &reqwest::Response) -> Result<(), GeminiTransportError> {
    let status = response.status().as_u16();
    if status == 429 {
        return Err(GeminiTransportError::RateLimited {
            retry_after: parse_retry_after(response.headers()),
        });
    }
    if let ProviderAnswer::Refused { refusal, .. } = classify_provider_answer(status) {
        return Err(GeminiTransportError::ProviderRefused { status, refusal });
    }
    if !response.status().is_success() {
        return Err(GeminiTransportError::OutcomeUnknown {
            reason: "gemini_http_non_success",
        });
    }
    Ok(())
}

async fn read_bounded_bytes(
    response: &mut reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, GeminiTransportError> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(GeminiTransportError::OutcomeUnknown {
            reason: "gemini_response_too_large",
        });
    }
    let mut buf = Vec::new();
    while let Some(chunk) =
        response
            .chunk()
            .await
            .map_err(|_| GeminiTransportError::OutcomeUnknown {
                reason: "gemini_response_read_failed",
            })?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(GeminiTransportError::OutcomeUnknown {
                reason: "gemini_response_too_large",
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

impl GeminiTransport {
    /// Construct a hardened native Gemini transport client.
    ///
    /// # Errors
    /// Rejects non-HTTPS base URLs, `?key=` or any query parameters (`INV-052`), invalid timeout
    /// bounds, or invalid response size ceilings.
    pub fn new(config: GeminiTransportConfig) -> Result<Self, GeminiTransportError> {
        let base_url = validate_gemini_url(&config.base_url, false)?;
        if config.connect_timeout.is_zero()
            || config.read_timeout.is_zero()
            || config.total_timeout.is_zero()
            || config.connect_timeout > config.total_timeout
        {
            return Err(GeminiTransportError::InvalidConfig {
                reason: "timeouts must be positive with connect_timeout <= total_timeout",
            });
        }
        if !(1..=MAX_GEMINI_RESPONSE_BYTES).contains(&config.max_response_bytes) {
            return Err(GeminiTransportError::InvalidConfig {
                reason: "max_response_bytes must be within 1..=1MiB",
            });
        }
        let client = build_hardened_client(
            config.connect_timeout,
            config.read_timeout,
            config.total_timeout,
            config.custom_ca_certs,
        )?;
        Ok(Self {
            base_url,
            auth_mode: config.auth_mode,
            max_response_bytes: config.max_response_bytes,
            client,
        })
    }

    /// Execute one streaming generation request (`POST {base}/v1beta/models/{model}:streamGenerateContent?alt=sse`).
    ///
    /// # Errors
    /// Rejects invalid model IDs, invalid request payloads, or INV-052 URL violations prior to
    /// opening any socket. Maps HTTP refusals, `429` rate limits, and `5xx`/disconnects to typed
    /// [`GeminiTransportError`] variants without automatic retries.
    ///
    /// # Cancellation safety
    /// Dropping the future after transmission leaves remote execution state unknown; callers must
    /// never blindly retry.
    pub async fn stream_generate(
        &self,
        model: &str,
        request: &GeminiGenerateRequestBody,
        credential: &GeminiCredential,
    ) -> Result<GeminiGenerateResponse, GeminiTransportError> {
        let url = build_gemini_generate_url(self.base_url.as_str(), model, true)?;
        self.stream_generate_inner(url, model, request, credential)
            .await
    }

    /// Execute one streaming generation request against an explicit target URL (e.g. derived from
    /// [`ProviderEndpointDestination::gemini_generate_endpoint`]).
    ///
    /// Enforces the **INV-052** hard guard on `target_url` before any socket creation.
    ///
    /// # Errors
    /// Same as [`Self::stream_generate`], plus [`GeminiTransportError::SecretQueryForbidden`] or
    /// [`GeminiTransportError::ForbiddenQueryParameter`] if `target_url` violates `INV-052`.
    pub async fn stream_generate_at_url(
        &self,
        target_url: &str,
        model: &str,
        request: &GeminiGenerateRequestBody,
        credential: &GeminiCredential,
    ) -> Result<GeminiGenerateResponse, GeminiTransportError> {
        let url = validate_gemini_url(target_url, true)?;
        let _ =
            validate_gemini_model_id(model).map_err(|_| GeminiTransportError::InvalidRequest {
                reason: "invalid Gemini model identifier",
            })?;
        self.stream_generate_inner(url, model, request, credential)
            .await
    }

    async fn stream_generate_inner(
        &self,
        url: Url,
        model: &str,
        request: &GeminiGenerateRequestBody,
        credential: &GeminiCredential,
    ) -> Result<GeminiGenerateResponse, GeminiTransportError> {
        let body_value =
            request
                .to_json_value()
                .map_err(|_| GeminiTransportError::InvalidRequest {
                    reason: "request body failed validation",
                })?;
        let (auth_name, auth_val) = build_auth_header(self.auth_mode, credential)?;
        let contracts = request.tool_contracts();
        let mut parser =
            GeminiStream::new(contracts).map_err(|_| GeminiTransportError::InvalidRequest {
                reason: "invalid tool JSON Schema contract",
            })?;

        let mut response = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header(auth_name, auth_val)
            .body(body_value.to_string())
            .send()
            .await
            .map_err(|_| GeminiTransportError::OutcomeUnknown {
                reason: "gemini_stream_dispatch_failed",
            })?;

        check_http_status(&response)?;

        let is_sse = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"));
        if !is_sse
            || response
                .content_length()
                .is_some_and(|len| len > self.max_response_bytes as u64)
        {
            return Err(GeminiTransportError::OutcomeUnknown {
                reason: "gemini_unexpected_stream_content_type_or_size",
            });
        }

        let provider_request_id = extract_provider_request_id(response.headers(), credential);
        let mut total_bytes = 0_usize;
        while let Some(chunk) =
            response
                .chunk()
                .await
                .map_err(|_| GeminiTransportError::OutcomeUnknown {
                    reason: "gemini_stream_read_interrupted",
                })?
        {
            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > self.max_response_bytes {
                return Err(GeminiTransportError::OutcomeUnknown {
                    reason: "gemini_stream_response_too_large",
                });
            }
            parser
                .push(&chunk)
                .map_err(|_| GeminiTransportError::OutcomeUnknown {
                    reason: "gemini_stream_decode_failed",
                })?;
        }

        let outcome = parser
            .finish()
            .map_err(|_| GeminiTransportError::OutcomeUnknown {
                reason: "gemini_stream_incomplete",
            })?
            .ok_or(GeminiTransportError::OutcomeUnknown {
                reason: "gemini_stream_missing_outcome",
            })?;

        let divergence = ModelDivergence::between(model, parser.reported_model());
        Ok(GeminiGenerateResponse {
            outcome,
            observed_usage: parser.observed_usage(),
            divergence,
            response_id: parser.response_id().map(str::to_owned),
            provider_request_id,
        })
    }

    /// Execute one non-streaming generation request (`POST {base}/v1beta/models/{model}:generateContent`).
    ///
    /// # Errors
    /// Same pre-network and HTTP classification guarantees as [`Self::stream_generate`].
    pub async fn generate(
        &self,
        model: &str,
        request: &GeminiGenerateRequestBody,
        credential: &GeminiCredential,
    ) -> Result<GeminiGenerateResponse, GeminiTransportError> {
        let url = build_gemini_generate_url(self.base_url.as_str(), model, false)?;
        self.generate_inner(url, model, request, credential).await
    }

    /// Execute one non-streaming generation request against an explicit target URL.
    ///
    /// Enforces **INV-052** (zero query parameters permitted on `:generateContent`).
    ///
    /// # Errors
    /// Rejects `?key=` or any query parameter before opening a socket.
    pub async fn generate_at_url(
        &self,
        target_url: &str,
        model: &str,
        request: &GeminiGenerateRequestBody,
        credential: &GeminiCredential,
    ) -> Result<GeminiGenerateResponse, GeminiTransportError> {
        let url = validate_gemini_url(target_url, false)?;
        let _ =
            validate_gemini_model_id(model).map_err(|_| GeminiTransportError::InvalidRequest {
                reason: "invalid Gemini model identifier",
            })?;
        self.generate_inner(url, model, request, credential).await
    }

    async fn generate_inner(
        &self,
        url: Url,
        model: &str,
        request: &GeminiGenerateRequestBody,
        credential: &GeminiCredential,
    ) -> Result<GeminiGenerateResponse, GeminiTransportError> {
        let body_value =
            request
                .to_json_value()
                .map_err(|_| GeminiTransportError::InvalidRequest {
                    reason: "request body failed validation",
                })?;
        let (auth_name, auth_val) = build_auth_header(self.auth_mode, credential)?;
        let contracts = request.tool_contracts();

        let mut response = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header(auth_name, auth_val)
            .body(body_value.to_string())
            .send()
            .await
            .map_err(|_| GeminiTransportError::OutcomeUnknown {
                reason: "gemini_generate_dispatch_failed",
            })?;

        check_http_status(&response)?;
        let provider_request_id = extract_provider_request_id(response.headers(), credential);
        let bytes = read_bounded_bytes(&mut response, self.max_response_bytes).await?;

        let (outcome, reported_model, response_id) =
            decode_generate_content_response(&bytes, contracts).map_err(|_| {
                GeminiTransportError::OutcomeUnknown {
                    reason: "gemini_generate_decode_failed",
                }
            })?;

        let observed_usage = Some(outcome_usage(&outcome).clone());
        let divergence = ModelDivergence::between(model, reported_model.as_deref());
        Ok(GeminiGenerateResponse {
            outcome,
            observed_usage,
            divergence,
            response_id,
            provider_request_id,
        })
    }

    /// Execute an explicit passive model inventory query (`GET {base}/v1beta/models`).
    ///
    /// Bounded strictly to 1 MiB (`MAX_GEMINI_RESPONSE_BYTES`), injects credentials only via HTTP
    /// header (`INV-052`), and never triggers silent model loading.
    ///
    /// # Errors
    /// Maps HTTP refusals, `429` rate limits, oversized bodies, and malformed JSON cleanly.
    pub async fn list_models(
        &self,
        credential: &GeminiCredential,
    ) -> Result<GeminiModelsInventory, GeminiTransportError> {
        let url = build_gemini_inventory_url(self.base_url.as_str())?;
        self.list_models_inner(url, credential).await
    }

    /// Execute an explicit passive model inventory query against an explicit URL.
    ///
    /// Enforces **INV-052** (no `?key=` or query parameters) before opening a socket.
    ///
    /// # Errors
    /// Same as [`Self::list_models`], plus INV-052 URL validation errors.
    pub async fn list_models_at_url(
        &self,
        target_url: &str,
        credential: &GeminiCredential,
    ) -> Result<GeminiModelsInventory, GeminiTransportError> {
        let url = validate_gemini_url(target_url, false)?;
        self.list_models_inner(url, credential).await
    }

    async fn list_models_inner(
        &self,
        url: Url,
        credential: &GeminiCredential,
    ) -> Result<GeminiModelsInventory, GeminiTransportError> {
        let (auth_name, auth_val) = build_auth_header(self.auth_mode, credential)?;
        let mut response = self
            .client
            .get(url)
            .header(auth_name, auth_val)
            .send()
            .await
            .map_err(|_| GeminiTransportError::OutcomeUnknown {
                reason: "gemini_inventory_dispatch_failed",
            })?;

        check_http_status(&response)?;
        let bytes = read_bounded_bytes(&mut response, self.max_response_bytes).await?;
        let text =
            std::str::from_utf8(&bytes).map_err(|_| GeminiTransportError::OutcomeUnknown {
                reason: "gemini_inventory_invalid_utf8",
            })?;
        from_json_str_strict::<GeminiModelsInventory>(text).map_err(|_| {
            GeminiTransportError::OutcomeUnknown {
                reason: "gemini_inventory_invalid_json",
            }
        })
    }
}

const fn outcome_usage(outcome: &GeminiOutcome) -> &GeminiUsage {
    match outcome {
        GeminiOutcome::Complete { usage, .. }
        | GeminiOutcome::Truncated { usage, .. }
        | GeminiOutcome::Refusal { usage, .. }
        | GeminiOutcome::InvalidSchema { usage, .. } => usage,
    }
}

/// Canonical JSON representation of a [`GeminiOutcome`] for deterministic broker receipt digests.
#[must_use]
pub fn output_value(outcome: &GeminiOutcome) -> Value {
    let usage_json = |u: &GeminiUsage| {
        json!({
            "prompt_tokens": u.prompt_tokens,
            "candidates_tokens": u.candidates_tokens,
            "cached_content_tokens": u.cached_content_tokens,
            "thoughts_tokens": u.thoughts_tokens,
            "total_tokens": u.total_tokens,
        })
    };
    let sigs_json = |sigs: &[GeminiThoughtSignature]| {
        sigs.iter()
            .map(|s| {
                json!({
                    "tool_call_index": s.tool_call_index,
                    "signature": s.signature,
                })
            })
            .collect::<Vec<_>>()
    };
    match outcome {
        GeminiOutcome::Complete {
            text,
            tool_calls,
            thought_signatures,
            usage,
            model_version,
        } => json!({
            "kind": "complete",
            "text": text,
            "tool_calls": tool_calls.iter().map(|t| json!({"id": t.id, "name": t.name, "arguments": t.arguments})).collect::<Vec<_>>(),
            "thought_signatures": sigs_json(thought_signatures),
            "usage": usage_json(usage),
            "model_version": model_version,
        }),
        GeminiOutcome::Truncated {
            text,
            tool_calls,
            thought_signatures,
            usage,
            model_version,
        } => json!({
            "kind": "truncated",
            "text": text,
            "tool_calls": tool_calls.iter().map(|t| json!({"id": t.id, "name": t.name, "arguments": t.arguments})).collect::<Vec<_>>(),
            "thought_signatures": sigs_json(thought_signatures),
            "usage": usage_json(usage),
            "model_version": model_version,
        }),
        GeminiOutcome::Refusal {
            reason,
            usage,
            model_version,
        } => json!({
            "kind": "refusal",
            "reason": refusal_value(reason),
            "usage": usage_json(usage),
            "model_version": model_version,
        }),
        GeminiOutcome::InvalidSchema {
            detail,
            usage,
            model_version,
        } => json!({
            "kind": "invalid_schema",
            "detail": detail,
            "usage": usage_json(usage),
            "model_version": model_version,
        }),
    }
}

fn refusal_value(reason: &GeminiRefusalReason) -> Value {
    match reason {
        GeminiRefusalReason::Safety => json!({"kind": "SAFETY"}),
        GeminiRefusalReason::Recitation => json!({"kind": "RECITATION"}),
        GeminiRefusalReason::Blocklist => json!({"kind": "BLOCKLIST"}),
        GeminiRefusalReason::ProhibitedContent => json!({"kind": "PROHIBITED_CONTENT"}),
        GeminiRefusalReason::Spii => json!({"kind": "SPII"}),
        GeminiRefusalReason::ImageSafety => json!({"kind": "IMAGE_SAFETY"}),
        GeminiRefusalReason::PromptBlocked { block_reason } => {
            json!({"kind": "PROMPT_BLOCKED", "block_reason": block_reason})
        }
    }
}

/// Immutable, broker-bindable Gemini generation request carrying only an opaque [`SecretRef`].
pub struct GeminiRequest {
    endpoint: Url,
    model: String,
    stream: bool,
    auth_mode: GeminiAuthMode,
    request_body: GeminiGenerateRequestBody,
    encoded_body: Value,
    profile: ProfileRef,
    secret_ref: SecretRef,
}

impl fmt::Debug for GeminiRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiRequest")
            .field("endpoint", &redact_url_for_audit(self.endpoint.as_str()))
            .field("model", &self.model)
            .field("stream", &self.stream)
            .field("auth_mode", &self.auth_mode)
            .finish_non_exhaustive()
    }
}

impl GeminiRequest {
    /// Freeze a streaming or non-streaming Gemini request from a base URL, model ID, body,
    /// authentication mode, profile reference, and opaque [`SecretRef`].
    ///
    /// # Errors
    /// Enforces `INV-052` (rejects `?key=` or extraneous query params), validates the model ID,
    /// and validates the explicit request body prior to freezing.
    pub fn new(
        base_url: &str,
        model: &str,
        stream: bool,
        auth_mode: GeminiAuthMode,
        request_body: GeminiGenerateRequestBody,
        profile: ProfileRef,
        secret_ref: SecretRef,
    ) -> Result<Self, TransportError> {
        let endpoint = build_gemini_generate_url(base_url, model, stream)
            .map_err(|_| TransportError::InvalidRequest)?;
        let encoded_body = request_body
            .to_json_value()
            .map_err(|_| TransportError::InvalidRequest)?;
        Ok(Self {
            endpoint,
            model: model.to_owned(),
            stream,
            auth_mode,
            request_body,
            encoded_body,
            profile,
            secret_ref,
        })
    }

    /// Freeze a Gemini request from a [`ProviderEndpointDestination`].
    ///
    /// # Errors
    /// Rejects non-HTTPS endpoints, invalid models, INV-052 query violations, or invalid bodies.
    pub fn from_destination(
        destination: &ProviderEndpointDestination,
        model: &str,
        stream: bool,
        auth_mode: GeminiAuthMode,
        request_body: GeminiGenerateRequestBody,
        profile: ProfileRef,
        secret_ref: SecretRef,
    ) -> Result<Self, TransportError> {
        let endpoint = build_gemini_generate_url_from_destination(destination, model, stream)
            .map_err(|_| TransportError::InvalidRequest)?;
        let encoded_body = request_body
            .to_json_value()
            .map_err(|_| TransportError::InvalidRequest)?;
        Ok(Self {
            endpoint,
            model: model.to_owned(),
            stream,
            auth_mode,
            request_body,
            encoded_body,
            profile,
            secret_ref,
        })
    }

    /// Deterministic JSON request body frozen for this attempt.
    #[must_use]
    pub fn request_body(&self) -> Value {
        self.encoded_body.clone()
    }

    /// Broker verb bound to this request (`model.gemini.stream` or `model.gemini.generate`).
    #[must_use]
    pub const fn verb(&self) -> &'static str {
        if self.stream {
            GEMINI_STREAM_VERB
        } else {
            GEMINI_GENERATE_VERB
        }
    }

    fn manifest(&self) -> Value {
        json!({
            "schema": "unleash.gemini_transport.v1",
            "provider": self.auth_mode.provider_label(),
            "dialect": "google_gemini_native",
            "verb": self.verb(),
            "endpoint": self.endpoint.as_str(),
            "stream": self.stream,
            "profile_id": self.profile.id,
            "profile_version": self.profile.version,
            "profile_digest": self.profile.digest,
            "secret_ref_digest": Sha256Digest::from_bytes(self.secret_ref.as_opaque_str().as_bytes()),
            "auth": self.auth_mode.manifest_label(),
            "max_response_bytes": MAX_GEMINI_RESPONSE_BYTES,
            "body": self.encoded_body,
        })
    }

    /// Exact canonical RFC 8785 SHA-256 digest to bind in `ActionIntent`; contains no secret.
    ///
    /// # Errors
    /// Returns [`TransportError::Digest`] if canonical serialization fails.
    pub fn payload_digest(&self) -> Result<Sha256Digest, TransportError> {
        canonical_sha256(&self.manifest()).map_err(|_| TransportError::Digest)
    }
}

/// Last validated usage snapshot attributed to a physical broker dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiUsageObservation {
    /// Owning action.
    pub action_id: ActionId,
    /// Physical dispatch.
    pub dispatch_id: DispatchId,
    /// Observed usage counters.
    pub usage: GeminiUsage,
}

/// Broker result and separate non-durable observations for a single Gemini attempt.
pub struct GeminiExecution {
    /// Authoritative broker receipt.
    pub receipt: Result<ActionReceipt, ActionBrokerError>,
    /// Native Gemini outcome released only on matching `ObservedSuccess` receipt.
    pub outcome: Result<Option<GeminiOutcome>, TransportError>,
    /// Last valid usage observation, possibly partial even on failure.
    pub observed_usage: Result<Option<GeminiUsageObservation>, TransportError>,
    /// Local `429` observation; never grants an automatic retry.
    pub rate_limited: Result<Option<RateLimited>, TransportError>,
    /// Pre-generation provider refusal observation, if received.
    pub refusal: Result<Option<RefusedByProvider>, TransportError>,
    /// Reported-vs-requested model divergence signal, if observed.
    pub divergence: Result<Option<ModelDivergence>, TransportError>,
}

impl fmt::Debug for GeminiExecution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiExecution").finish_non_exhaustive()
    }
}

struct StagedGemini {
    action: ActionId,
    evaluation: AuthorizationEvaluationId,
    dispatch: DispatchId,
    decision: String,
    digest: Sha256Digest,
    outcome: GeminiOutcome,
}

#[derive(Default)]
struct GeminiObservations {
    staged: Option<StagedGemini>,
    usage: Option<GeminiUsageObservation>,
    rate_limit: Option<RateLimited>,
    refusal: Option<RefusedByProvider>,
    divergence: Option<ModelDivergence>,
}

impl GeminiObservations {
    fn take(&mut self, receipt: &ActionReceipt) -> Result<Option<GeminiOutcome>, TransportError> {
        let value = self
            .staged
            .as_ref()
            .ok_or(TransportError::StagingUnavailable)?;
        if receipt.state != ActionState::ObservedSuccess
            || receipt.action_id != value.action
            || receipt.evaluation_id != value.evaluation
            || receipt.dispatch_id != value.dispatch
            || receipt.decision_ref.as_str() != value.decision
            || receipt.output_digest != Some(value.digest)
        {
            return Err(TransportError::ReceiptMismatch);
        }
        Ok(self.staged.take().map(|v| v.outcome))
    }
}

struct GeminiExecutor {
    request: GeminiRequest,
    action: ActionId,
    digest: Sha256Digest,
    clock: Arc<dyn ClockPort>,
    observations: Arc<Mutex<GeminiObservations>>,
    consumed: AtomicBool,
    custom_ca_certs: Vec<Certificate>,
}

/// Execute one authorized Gemini generation attempt through the caller's `ActionBroker`.
///
/// # Errors
/// Returns a local digest or staging lock error; broker failures remain in `receipt`.
///
/// # Cancellation safety
/// Cancellation after broker dispatch leaves reconciliation to the broker, never another POST.
pub async fn execute_gemini(
    request: GeminiRequest,
    dispatch: BrokerDispatch<'_>,
    custom_ca_certs: Vec<Certificate>,
) -> Result<GeminiExecution, TransportError> {
    let observations = Arc::new(Mutex::new(GeminiObservations::default()));
    let executor = GeminiExecutor {
        digest: request.payload_digest()?,
        request,
        action: dispatch.action,
        clock: dispatch.clock,
        observations: Arc::clone(&observations),
        consumed: AtomicBool::new(false),
        custom_ca_certs,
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
    let mut obs = observations
        .lock()
        .map_err(|_| TransportError::StagingUnavailable)?;
    let outcome = match &receipt {
        Ok(receipt) => obs.take(receipt),
        Err(_) => Ok(None),
    };
    Ok(GeminiExecution {
        receipt,
        outcome,
        observed_usage: Ok(obs.usage.clone()),
        rate_limited: Ok(obs.rate_limit),
        refusal: Ok(obs.refusal),
        divergence: Ok(obs.divergence.clone()),
    })
}

impl GeminiExecutor {
    fn matches(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> bool {
        let Some(host) = self.request.endpoint.host_str() else {
            return false;
        };
        let port = self.request.endpoint.port_or_known_default();
        let expected_provider = self.request.auth_mode.provider_label();
        let target_matches = intent
            .resource_refs
            .iter()
            .filter(|r| {
                matches!(
                    r,
                    NormalizedResourceRef::ModelTarget {
                        provider,
                        model_id,
                        locality: DataLocality::ApprovedRemote
                    } if provider == expected_provider && model_id == &self.request.model
                )
            })
            .count()
            == 1;
        let endpoint_matches = intent
            .resource_refs
            .iter()
            .filter(|r| {
                matches!(
                    r,
                    NormalizedResourceRef::NetworkEndpoint {
                        host: name,
                        port: p,
                        ..
                    } if name == host && *p == port
                )
            })
            .count()
            == 1;
        intent.action_id == self.action
            && decision.action_id == self.action
            && intent.payload_digest == self.digest
            && decision.payload_digest == self.digest
            && intent.scope_revision == decision.scope_revision
            && intent.policy_revision == decision.policy_revision
            && intent.effects_class == EffectsClass::ModelDispatch
            && intent.verb == self.request.verb()
            && decision.executor == ExecutorKind::Unleash
            && intent.resource_refs.len() == 2
            && target_matches
            && endpoint_matches
            && secrets.len() == 1
            && intent.secret_refs.as_slice() == std::slice::from_ref(&self.request.secret_ref)
            && self.clock.now_ms() < intent.action_deadline
            && decision
                .expiry
                .is_none_or(|expiry| self.clock.now_ms() < expiry)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Linear single-dispatch effect boundary keeps authorization, TLS, and staging auditable"
    )]
    async fn run(
        &self,
        dispatch_id: DispatchId,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> Result<ActionExecutionResult, ActionExecutionFailure> {
        let denied = || ActionExecutionFailure::ConfirmedFailureNoEffect {
            dispatch_id,
            reason: "gemini_request_binding_rejected".into(),
        };
        let unknown = || ActionExecutionFailure::OutcomeUnknown {
            dispatch_id,
            reason: "gemini_transport_outcome_unknown".into(),
        };
        if !self.matches(intent, decision, secrets) {
            return Err(denied());
        }
        if validate_gemini_url(self.request.endpoint.as_str(), self.request.stream).is_err() {
            return Err(denied());
        }
        if self.consumed.swap(true, Ordering::SeqCst) {
            return Err(unknown());
        }
        let secret = secrets.first().ok_or_else(denied)?;
        let credential = GeminiCredential::from_resolved_secret(secret).map_err(|_| denied())?;
        let (auth_name, auth_val) =
            build_auth_header(self.request.auth_mode, &credential).map_err(|_| denied())?;

        let deadline = decision
            .expiry
            .map_or(intent.action_deadline.as_i64(), |expiry| {
                expiry.as_i64().min(intent.action_deadline.as_i64())
            });
        let remaining_ms = deadline
            .checked_sub(self.clock.now_ms().as_i64())
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(denied)?;
        let capped = Duration::from_millis(remaining_ms.min(60_000));
        let client = build_hardened_client(
            DEFAULT_GEMINI_CONNECT_TIMEOUT.min(capped),
            capped,
            capped,
            self.custom_ca_certs.clone(),
        )
        .map_err(|_| denied())?;

        let mut response = client
            .post(self.request.endpoint.clone())
            .header(CONTENT_TYPE, "application/json")
            .header(auth_name, auth_val)
            .body(self.request.encoded_body.to_string())
            .send()
            .await
            .map_err(|_| unknown())?;

        let status = response.status().as_u16();
        if status == 429 {
            let retry_after = parse_retry_after(response.headers());
            self.observations.lock().map_err(|_| unknown())?.rate_limit = Some(RateLimited {
                action_id: self.action,
                dispatch_id,
                retry_after,
            });
            return Err(ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: "gemini_provider_rate_limited_unmapped".into(),
            });
        }
        if let ProviderAnswer::Refused { refusal, .. } = classify_provider_answer(status) {
            self.observations.lock().map_err(|_| unknown())?.refusal = Some(RefusedByProvider {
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

        let provider_request_id = extract_provider_request_id(response.headers(), &credential);
        let contracts = self.request.request_body.tool_contracts();

        let (outcome, reported_model) = if self.request.stream {
            let is_sse = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"));
            if !is_sse
                || response
                    .content_length()
                    .is_some_and(|len| len > MAX_GEMINI_RESPONSE_BYTES as u64)
            {
                return Err(unknown());
            }
            let mut parser = GeminiStream::new(contracts).map_err(|_| unknown())?;
            let mut size = 0_usize;
            while let Some(chunk) = response.chunk().await.map_err(|_| unknown())? {
                size = size.saturating_add(chunk.len());
                if size > MAX_GEMINI_RESPONSE_BYTES {
                    return Err(unknown());
                }
                let accepted = parser.push(&chunk);
                if let Some(usage) = parser.observed_usage() {
                    self.observations.lock().map_err(|_| unknown())?.usage =
                        Some(GeminiUsageObservation {
                            action_id: self.action,
                            dispatch_id,
                            usage,
                        });
                }
                accepted.map_err(|_| unknown())?;
            }
            let outcome = parser
                .finish()
                .map_err(|_| unknown())?
                .ok_or_else(unknown)?;
            (outcome, parser.reported_model().map(str::to_owned))
        } else {
            let bytes = read_bounded_bytes(&mut response, MAX_GEMINI_RESPONSE_BYTES)
                .await
                .map_err(|_| unknown())?;
            let (outcome, reported_model, _) =
                decode_generate_content_response(&bytes, contracts).map_err(|_| unknown())?;
            self.observations.lock().map_err(|_| unknown())?.usage = Some(GeminiUsageObservation {
                action_id: self.action,
                dispatch_id,
                usage: outcome_usage(&outcome).clone(),
            });
            (outcome, reported_model)
        };

        let divergence = ModelDivergence::between(&self.request.model, reported_model.as_deref());
        let digest = canonical_sha256(&output_value(&outcome)).map_err(|_| unknown())?;
        let mut obs = self.observations.lock().map_err(|_| unknown())?;
        if obs.staged.is_some() {
            return Err(unknown());
        }
        obs.divergence = divergence;
        obs.staged = Some(StagedGemini {
            action: self.action,
            evaluation: decision.evaluation_id,
            dispatch: dispatch_id,
            decision: decision.decision_ref.as_str().to_owned(),
            digest,
            outcome,
        });
        Ok(ActionExecutionResult {
            dispatch_id,
            provider_request_id,
            output_digest: digest,
            observed_at_ms: self.clock.now_ms(),
        })
    }
}

impl ActionExecutorPort for GeminiExecutor {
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

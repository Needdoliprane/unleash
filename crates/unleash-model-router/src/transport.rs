// SPDX-License-Identifier: Apache-2.0
//! Single-attempt Responses executor, callable through the existing broker port.
//!
//! The caller owns admission, durable intent/dispatch and result persistence.
//! This module does not provide an authorization, budget or retry mechanism.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionExecutionFailure, ActionExecutionResult,
    ActionExecutorPort, ActionIntent, ActionReceipt, AuthorizationDecision, BoxFuture,
    EffectiveAuthority, EffectsClass, ExecutorKind, GuardDecisionRef, NormalizedResourceRef,
    ResolvedSecret, SecretStore,
};
use unleash_domain::{
    ActionId, ActionState, ClockPort, DataLocality, DispatchId, LineageFence, SecretRef,
    Sha256Digest,
};
use unleash_protocol::canonical_sha256;
use zeroize::Zeroizing;

use crate::MAX_MODEL_NAME;
use crate::context_v2::{
    ContextV2Error, ProviderRequestOptions, ValidatedExplicitContext, merge_safe_extensions,
    reject_remote_continuation_in_json, validate_provider_request_options,
};
use crate::openai::{OpenAiOutcome, OpenAiStream, OpenAiUsage};
use crate::provider_answer::{
    ModelDivergence, ProviderAnswer, RefusedByProvider, classify_provider_answer,
};

const MAX_INPUT: usize = 65_536;
pub(crate) const MAX_EXPLICIT_BODY: usize = 524_288;
pub(crate) const MAX_RESPONSE: usize = 1_048_576;
const VERB: &str = "model.responses.stream";

/// Invalid immutable request or unavailable response staging.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// The endpoint, model, or input is outside this executor's supported subset.
    #[error("invalid model request")]
    InvalidRequest,
    /// A forbidden remote continuation reference was rejected before network.
    #[error("remote context continuation reference forbidden")]
    RemoteContextReferenceForbidden,
    /// Explicit Context v2 validation or lineage verification failed before network.
    #[error("explicit context v2 validation failed: {0}")]
    ContextV2(ContextV2Error),
    /// The request or result could not be canonically hashed.
    #[error("canonical model digest unavailable")]
    Digest,
    /// The supplied broker receipt does not match the staged result.
    #[error("broker receipt does not match model result")]
    ReceiptMismatch,
    /// Staging cannot be read safely.
    #[error("model result staging unavailable")]
    StagingUnavailable,
}

impl From<ContextV2Error> for TransportError {
    fn from(err: ContextV2Error) -> Self {
        match err {
            ContextV2Error::RemoteContextReferenceForbidden { .. }
            | ContextV2Error::UnsupportedContextMode { .. } => {
                Self::RemoteContextReferenceForbidden
            }
            other => Self::ContextV2(other),
        }
    }
}

/// Immutable, bounded input for a single Responses call; no secret is stored here.
pub struct FrozenRequest {
    endpoint: reqwest::Url,
    model: String,
    input: String,
    custom_body: Option<Value>,
    profile: ProfileRef,
    secret_ref: SecretRef,
}

impl fmt::Debug for FrozenRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenRequest").finish_non_exhaustive()
    }
}

/// Immutable identity supplied by the owner of the resolved provider profile.
pub struct ProfileRef {
    pub(crate) id: String,
    pub(crate) version: u64,
    pub(crate) digest: Sha256Digest,
}

// Shared security policy only; native request bodies, credentials and parsers stay distinct.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RemoteHttpsDnsResolver {
    pub(crate) allow_loopback: bool,
}

impl RemoteHttpsDnsResolver {
    fn allows_ip(self, ip: std::net::IpAddr) -> bool {
        if unleash_protocol::is_forbidden_remote_ip(ip) {
            return false;
        }
        self.allow_loopback || !unleash_protocol::is_loopback_ip(ip)
    }
}

impl reqwest::dns::Resolve for RemoteHttpsDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let policy = *self;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let trimmed = host.trim_start_matches('[').trim_end_matches(']');
            let candidates: Vec<std::net::SocketAddr> =
                if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
                    vec![std::net::SocketAddr::new(ip, 0)]
                } else {
                    tokio::net::lookup_host((trimmed, 0)).await?.collect()
                };
            let allowed: Vec<std::net::SocketAddr> = candidates
                .into_iter()
                .filter(|addr| policy.allows_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                let err: Box<dyn std::error::Error + Send + Sync> = Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "resolved remote endpoint IP address rejected by SSRF policy",
                ));
                return Err(err);
            }
            let addrs: reqwest::dns::Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

pub(crate) fn https_client_builder(remaining_ms: u64) -> reqwest::ClientBuilder {
    https_client_builder_without_read_timeout(remaining_ms)
        .read_timeout(Duration::from_millis(remaining_ms.min(60_000)))
}

pub(crate) fn https_client_builder_without_read_timeout(
    remaining_ms: u64,
) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .tls_backend_rustls()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .dns_resolver(Arc::new(RemoteHttpsDnsResolver {
            allow_loopback: cfg!(test),
        }))
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_millis(remaining_ms.min(60_000)))
}

impl fmt::Debug for ProfileRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileRef").finish_non_exhaustive()
    }
}

impl ProfileRef {
    /// Construct a versioned profile reference; validation of the durable record
    /// remains the caller's responsibility.
    ///
    /// # Errors
    /// Rejects an empty, oversized or unversioned profile reference.
    pub fn new(id: &str, version: u64, digest: Sha256Digest) -> Result<Self, TransportError> {
        if id.trim().is_empty() || id.len() > 256 || version == 0 {
            return Err(TransportError::InvalidRequest);
        }
        Ok(Self {
            id: id.to_owned(),
            version,
            digest,
        })
    }
}

pub(crate) fn is_safe_prefixed_route(path: &str, expected_suffix: &str) -> bool {
    if !path.starts_with('/')
        || path.contains("..")
        || path.contains("//")
        || path.contains('\\')
        || path
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    path == expected_suffix || path.ends_with(expected_suffix)
}

pub(crate) fn is_allowed_gemini_query(url: &reqwest::Url) -> bool {
    let Some(raw_query) = url.query() else {
        return true;
    };
    if raw_query.is_empty() {
        return false;
    }
    let mut pairs = url.query_pairs();
    match (pairs.next(), pairs.next()) {
        (Some((k, v)), None) => k == "alt" && v == "sse",
        _ => false,
    }
}

pub(crate) fn is_safe_gemini_stream_path(path: &str) -> bool {
    if !path.starts_with('/')
        || path.contains("..")
        || path.contains("//")
        || path.contains('\\')
        || path
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    if path == "/v1beta/models" {
        return true;
    }
    let Some(before_action) = path.strip_suffix(":streamGenerateContent") else {
        return false;
    };
    before_action.contains("/models/") || before_action.contains("/endpoints/")
}

pub(crate) fn is_forbidden_or_loopback_ip_literal(host: Option<&str>) -> bool {
    host.is_some_and(|raw| {
        raw.trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| {
                unleash_protocol::is_forbidden_remote_ip(ip) || unleash_protocol::is_loopback_ip(ip)
            })
    })
}

/// Environment variable names carrying Cloud LLM provider API keys or ESO secret paths,
/// strictly forbidden whenever Airgap / local-only mode is enforced (`ARB-2`, M189).
pub const CLOUD_LLM_API_KEY_ENV_NAMES: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "OPENROUTER_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "COHERE_API_KEY",
    "GROQ_API_KEY",
    "TOGETHER_API_KEY",
    "XAI_API_KEY",
    "DEEPSEEK_API_KEY",
    "UNLEASH_DEV_OPENAI_API_KEY",
    "UNLEASH_DEV_ANTHROPIC_API_KEY",
    "UNLEASH_LLM_PROVIDERS_DIR",
    "UNLEASH_LLM_PROVIDERS_FILE",
    "LLM_PROVIDERS_SECRET_DIR",
    "LLM_PROVIDERS_SECRET_FILE",
];

const MAX_CLOUD_LLM_KEY_FILE_BYTES: usize = 16 * 1024;

/// Returns `true` when the supplied environment map enforces Airgap / local-only mode
/// (`OVPT_STACK=airgap`, `AIFM_ALLOW_EXTERNAL=false|0|no|off`, or `AIFM_EGRESS_CLOUD_ALLOWED=false|0|no|off`).
#[must_use]
pub fn is_airgap_local_only_from_vars<I, K, V>(vars: I) -> bool
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut airgap = false;
    for (k, v) in vars {
        let key = k.as_ref();
        let val = v.as_ref().trim();
        let is_airgap_var = (key == "OVPT_STACK" && val.eq_ignore_ascii_case("airgap"))
            || (matches!(key, "AIFM_ALLOW_EXTERNAL" | "AIFM_EGRESS_CLOUD_ALLOWED")
                && matches!(
                    val.to_ascii_lowercase().as_str(),
                    "false" | "0" | "no" | "off"
                ));
        if is_airgap_var {
            airgap = true;
        }
    }
    airgap
}

/// Returns `true` when `name` identifies a Cloud LLM provider API key or `llm-providers` secret
/// binding forbidden in Airgap mode (`ARB-2`).
#[must_use]
pub fn is_forbidden_airgap_cloud_llm_env_name(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    CLOUD_LLM_API_KEY_ENV_NAMES.contains(&upper.as_str())
        || upper.ends_with("_LLM_API_KEY")
        || upper.starts_with("UNLEASH_LLM_PROVIDERS_")
}

/// Fail-closed Airgap `ARB-2` guard: when Airgap / local-only mode is active in `vars` (or
/// forced via `force_airgap`), rejects any non-empty Cloud LLM provider API key or `llm-providers`
/// secret variable without ever logging or returning the secret value.
///
/// # Errors
/// Returns a redacted diagnostic string naming only the offending variable when `ARB-2` is violated.
pub fn enforce_airgap_zero_cloud_llm_env<I, K, V>(vars: I, force_airgap: bool) -> Result<(), String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let collected: Vec<(String, String)> = vars
        .into_iter()
        .map(|(k, v)| (k.as_ref().to_owned(), v.as_ref().to_owned()))
        .collect();
    let airgap = force_airgap
        || is_airgap_local_only_from_vars(collected.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    if !airgap {
        return Ok(());
    }
    for (name, value) in &collected {
        if !value.trim().is_empty() && is_forbidden_airgap_cloud_llm_env_name(name) {
            return Err(format!(
                "invariant Airgap ARB-2 violé : variable LLM Cloud interdite en mode Airgap ({name})"
            ));
        }
    }
    Ok(())
}

/// Fail-closed Airgap `ARB-2` directory guard: refuses any mounted non-empty `llm-providers`
/// secret directory when Airgap mode is active.
///
/// # Errors
/// Returns a diagnostic message when Airgap mode is active and `dir` exposes any secret entry.
pub fn enforce_airgap_zero_cloud_llm_dir(
    dir: &std::path::Path,
    airgap_enforced: bool,
) -> Result<(), String> {
    if !airgap_enforced || !dir.exists() {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir).map_err(|_| {
        String::from("invariant Airgap ARB-2 violé : répertoire llm-providers monté en mode Airgap")
    })?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with('.') {
            return Err(String::from(
                "invariant Airgap ARB-2 violé : secret llm-providers présent en mode Airgap",
            ));
        }
    }
    Ok(())
}

/// Hot-reloads a Cloud LLM provider API key from an ESO-mounted secret directory (`..data`
/// atomic symlink compatible) with strict confinement and `Zeroizing` memory hygiene.
///
/// Always fails closed when `airgap_enforced` is `true` (`ARB-2`: 0 Cloud LLM key in Airgap).
///
/// # Errors
/// Returns [`TransportError::InvalidRequest`] when Airgap mode is active, the key name is invalid,
/// the file escapes `dir` via symlink, permissions are too wide on Unix, or the file is empty/oversized.
pub fn load_cloud_llm_provider_key_from_dir(
    dir: &std::path::Path,
    key_name: &str,
    airgap_enforced: bool,
) -> Result<Zeroizing<String>, TransportError> {
    if airgap_enforced {
        return Err(TransportError::InvalidRequest);
    }
    if key_name.is_empty()
        || key_name.len() > 128
        || key_name.starts_with('.')
        || key_name.contains("..")
        || !key_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(TransportError::InvalidRequest);
    }
    let canon_dir = std::fs::canonicalize(dir).map_err(|_| TransportError::InvalidRequest)?;
    let target = dir.join(key_name);
    let canon_target =
        std::fs::canonicalize(&target).map_err(|_| TransportError::InvalidRequest)?;
    if !canon_target.starts_with(&canon_dir) {
        return Err(TransportError::InvalidRequest);
    }
    let meta = std::fs::metadata(&canon_target).map_err(|_| TransportError::InvalidRequest)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_CLOUD_LLM_KEY_FILE_BYTES as u64 {
        return Err(TransportError::InvalidRequest);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o7777;
        if (mode & 0o7000) != 0 || (mode & 0o037) != 0 || (mode & 0o400) == 0 {
            return Err(TransportError::InvalidRequest);
        }
    }
    let raw =
        Zeroizing::new(std::fs::read(&canon_target).map_err(|_| TransportError::InvalidRequest)?);
    if raw.is_empty() || raw.len() > MAX_CLOUD_LLM_KEY_FILE_BYTES {
        return Err(TransportError::InvalidRequest);
    }
    let text = std::str::from_utf8(&raw).map_err(|_| TransportError::InvalidRequest)?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.trim().is_empty() {
        return Err(TransportError::InvalidRequest);
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

/// Returns `true` when the process environment enforces Airgap / local-only mode
/// (`OVPT_STACK=airgap`, `AIFM_ALLOW_EXTERNAL=false|0|no|off`, or `AIFM_EGRESS_CLOUD_ALLOWED=false|0|no|off`).
#[must_use]
pub fn is_airgap_local_only_env() -> bool {
    let airgap_stack =
        std::env::var("OVPT_STACK").is_ok_and(|raw| raw.trim().eq_ignore_ascii_case("airgap"));
    let flag_false = |name: &str| {
        std::env::var(name).is_ok_and(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "false" | "0" | "no" | "off"
            )
        })
    };
    airgap_stack || flag_false("AIFM_ALLOW_EXTERNAL") || flag_false("AIFM_EGRESS_CLOUD_ALLOWED")
}

/// Returns `true` when `OPENROUTER_FREE_ONLY` is explicitly enabled in the process environment
/// (`1`, `true`, `yes`, or `on`, case-insensitive).
#[must_use]
pub fn is_openrouter_free_only_env() -> bool {
    std::env::var("OPENROUTER_FREE_ONLY").is_ok_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Returns `true` when the request targets `OpenRouter` (either by provider name or endpoint host).
#[must_use]
pub fn is_openrouter_endpoint_or_provider(endpoint: &reqwest::Url, provider: &str) -> bool {
    if provider.trim().eq_ignore_ascii_case("openrouter") {
        return true;
    }
    endpoint.host_str().is_some_and(|host| {
        let lower = host.trim().to_ascii_lowercase();
        lower == "openrouter.ai" || lower.ends_with(".openrouter.ai")
    })
}

/// Returns `true` when an `OpenRouter` model identifier is explicitly free (`*:free` or `openrouter/free`).
#[must_use]
pub fn is_openrouter_free_model(model: &str) -> bool {
    let trimmed = model.trim();
    !trimmed.is_empty()
        && (trimmed.ends_with(":free") || trimmed.eq_ignore_ascii_case("openrouter/free"))
}

/// Fail-closed budget guard for `OpenRouter`: when `enforced` is `true`, rejects any `OpenRouter`
/// model that is not strictly `:free` (or `openrouter/free`) before any network dispatch.
///
/// # Errors
/// Returns [`TransportError::InvalidRequest`] when `enforced` is `true` and an `OpenRouter`
/// target requests a non-free model.
pub fn enforce_openrouter_free_only(
    endpoint: &reqwest::Url,
    provider: &str,
    model: &str,
    enforced: bool,
) -> Result<(), TransportError> {
    if enforced
        && is_openrouter_endpoint_or_provider(endpoint, provider)
        && !is_openrouter_free_model(model)
    {
        return Err(TransportError::InvalidRequest);
    }
    Ok(())
}

/// String-endpoint variant of [`enforce_openrouter_free_only`] for callers that do not depend on `reqwest`.
///
/// # Errors
/// Returns [`TransportError::InvalidRequest`] when `enforced` is `true` and an `OpenRouter`
/// endpoint or provider requests a non-free model.
pub fn enforce_openrouter_free_only_str(
    endpoint: &str,
    provider: &str,
    model: &str,
    enforced: bool,
) -> Result<(), TransportError> {
    if !enforced {
        return Ok(());
    }
    if let Ok(parsed) = reqwest::Url::parse(endpoint) {
        return enforce_openrouter_free_only(&parsed, provider, model, true);
    }
    if provider.trim().eq_ignore_ascii_case("openrouter") && !is_openrouter_free_model(model) {
        return Err(TransportError::InvalidRequest);
    }
    Ok(())
}

pub(crate) fn parse_https_route(
    endpoint: &str,
    expected_path: &str,
    model: &str,
) -> Result<reqwest::Url, TransportError> {
    let url = reqwest::Url::parse(endpoint).map_err(|_| TransportError::InvalidRequest)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || !is_safe_prefixed_route(url.path(), expected_path)
        || url.query().is_some()
        || url.fragment().is_some()
        || model.trim().is_empty()
        || model.len() > MAX_MODEL_NAME
        || is_forbidden_or_loopback_ip_literal(url.host_str())
    {
        return Err(TransportError::InvalidRequest);
    }
    Ok(url)
}

pub(crate) fn parse_https_gemini_route(
    endpoint: &str,
    model: &str,
) -> Result<reqwest::Url, TransportError> {
    let url = reqwest::Url::parse(endpoint).map_err(|_| TransportError::InvalidRequest)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || !is_safe_gemini_stream_path(url.path())
        || !is_allowed_gemini_query(&url)
        || url.fragment().is_some()
        || crate::gemini::validate_gemini_model_id(model).is_err()
        || is_forbidden_or_loopback_ip_literal(url.host_str())
    {
        return Err(TransportError::InvalidRequest);
    }
    Ok(url)
}

pub(crate) fn finalize_explicit_body(
    mut body: Map<String, Value>,
    options: &ProviderRequestOptions,
    reserved: &[&str],
    body_label: &str,
) -> Result<Value, TransportError> {
    merge_safe_extensions(&mut body, &options.provider_extensions, reserved)?;
    let body = Value::Object(body);
    reject_remote_continuation_in_json(&body, body_label)?;
    if body.to_string().len() > MAX_EXPLICIT_BODY {
        return Err(TransportError::InvalidRequest);
    }
    Ok(body)
}

pub(crate) fn check_approved_remote_context(
    context: &ValidatedExplicitContext,
    profile: &ProfileRef,
) -> Result<(), TransportError> {
    if context.target_locality() != DataLocality::ApprovedRemote {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "cannot dispatch {:?} context over remote HTTPS transport",
                context.target_locality()
            ),
        }
        .into());
    }
    if context.manifest.provider_profile_ref != profile.id
        || context.target_provider_profile_ref() != profile.id
    {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "context profile '{}' does not match transport profile '{}'",
                context.manifest.provider_profile_ref, profile.id
            ),
        }
        .into());
    }
    Ok(())
}

impl FrozenRequest {
    /// Fix an HTTPS Responses endpoint, profile, input and opaque credential reference.
    ///
    /// # Errors
    /// Rejects credentials in URLs, query/fragment, unsupported paths and oversized input.
    pub fn new(
        endpoint: &str,
        model: &str,
        input: &str,
        profile: ProfileRef,
        secret_ref: SecretRef,
    ) -> Result<Self, TransportError> {
        let url = parse_https_route(endpoint, "/v1/responses", model)?;
        if input.len() > MAX_INPUT {
            return Err(TransportError::InvalidRequest);
        }
        Ok(Self {
            endpoint: url,
            model: model.to_owned(),
            input: input.to_owned(),
            custom_body: None,
            profile,
            secret_ref,
        })
    }

    /// Fix an HTTPS Responses request with options validated pre-network against remote
    /// context continuation fields (`previous_response_id`, `conversation`, etc.).
    ///
    /// # Errors
    /// Rejects forbidden continuation fields in options or nested extensions, `store=true`,
    /// invalid endpoints, and oversized payloads.
    pub fn new_with_options(
        endpoint: &str,
        model: &str,
        input: &str,
        options: &ProviderRequestOptions,
        profile: ProfileRef,
        secret_ref: SecretRef,
    ) -> Result<Self, TransportError> {
        validate_provider_request_options(options)?;
        if options.store == Some(true) || input.len() > MAX_INPUT {
            return Err(TransportError::InvalidRequest);
        }
        let url = parse_https_route(endpoint, "/v1/responses", model)?;
        let mut body = Map::new();
        body.insert("model".to_owned(), Value::String(model.to_owned()));
        body.insert("input".to_owned(), Value::String(input.to_owned()));
        body.insert(
            "stream".to_owned(),
            Value::Bool(options.stream.unwrap_or(true)),
        );
        body.insert("store".to_owned(), Value::Bool(false));
        body.insert(
            "max_output_tokens".to_owned(),
            json!(options.max_output_tokens.unwrap_or(256)),
        );
        let body = finalize_explicit_body(
            body,
            options,
            &["model", "input", "stream", "store", "max_output_tokens"],
            "responses.body",
        )?;
        Ok(Self {
            endpoint: url,
            model: model.to_owned(),
            input: input.to_owned(),
            custom_body: Some(body),
            profile,
            secret_ref,
        })
    }

    /// Freeze an HTTPS Responses request from a validated Context v2 explicit history bundle.
    ///
    /// # Errors
    /// Rejects non-remote (`local_only`) contexts, mismatched profiles or dialects, forbidden
    /// continuation references, invalid endpoints, and oversized payloads before any dispatch.
    pub fn from_explicit_context(
        endpoint: &str,
        model: &str,
        context: &ValidatedExplicitContext,
        options: &ProviderRequestOptions,
        profile: ProfileRef,
        secret_ref: SecretRef,
    ) -> Result<Self, TransportError> {
        validate_provider_request_options(options)?;
        let url = parse_https_route(endpoint, "/v1/responses", model)?;
        check_approved_remote_context(context, &profile)?;
        let body = context.to_openai_responses_body(model, options)?;
        if body.to_string().len() > MAX_EXPLICIT_BODY {
            return Err(TransportError::InvalidRequest);
        }
        Ok(Self {
            endpoint: url,
            model: model.to_owned(),
            input: String::new(),
            custom_body: Some(body),
            profile,
            secret_ref,
        })
    }

    /// Deterministic JSON request body frozen for this Responses attempt.
    #[must_use]
    pub fn request_body(&self) -> Value {
        self.body()
    }

    fn body(&self) -> Value {
        if let Some(body) = &self.custom_body {
            return body.clone();
        }
        json!({"model":self.model,"input":self.input,"stream":true,"store":false,"max_output_tokens":256})
    }

    fn manifest(&self) -> Value {
        json!({"schema":"unleash.responses_transport.v1","endpoint":self.endpoint.as_str(),"provider":"openai","profile_id":self.profile.id,"profile_version":self.profile.version,"profile_digest":self.profile.digest,"dialect":"responses","auth":"bearer","secret_ref_digest":Sha256Digest::from_bytes(self.secret_ref.as_opaque_str().as_bytes()),"connect_timeout_ms":2000,"read_timeout_ms":10000,"total_timeout_ms":60000,"max_response_bytes":MAX_RESPONSE,"body":self.body()})
    }

    /// Digest to bind into the broker's exact `ActionIntent` and decision.
    ///
    /// # Errors
    /// Returns `Digest` if canonical serialization fails.
    pub fn payload_digest(&self) -> Result<Sha256Digest, TransportError> {
        canonical_sha256(&self.manifest()).map_err(|_| TransportError::Digest)
    }
}

struct Staged {
    action: ActionId,
    dispatch: DispatchId,
    digest: Sha256Digest,
    outcome: OpenAiOutcome,
}

/// Bounded interpretation of a provider's `Retry-After` header (integers up to 300s).
pub(crate) fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> RetryAfter {
    match headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        Some(value) if value <= 300 => RetryAfter::Seconds(value),
        Some(_) => RetryAfter::BeyondLimit,
        None => RetryAfter::Unavailable,
    }
}

/// Bounded interpretation of a provider's `Retry-After` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryAfter {
    /// An integer delay no greater than 300 seconds.
    Seconds(u64),
    /// The provider requested more than 300 seconds.
    BeyondLimit,
    /// The field was absent, malformed, or uses an unsupported date format.
    Unavailable,
}

/// Attributed local rate-limit observation; it is not a durable receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimited {
    /// Action owning the dispatch.
    pub action_id: ActionId,
    /// Exact physical dispatch.
    pub dispatch_id: DispatchId,
    /// Bounded provider retry hint; no retry is performed here.
    pub retry_after: RetryAfter,
}

struct ResultHandle {
    staged: Arc<Mutex<Option<Staged>>>,
    rate_limit: Arc<Mutex<Option<RateLimited>>>,
    refusal: Arc<Mutex<Option<RefusedByProvider>>>,
    divergence: Arc<Mutex<Option<ModelDivergence>>>,
}
impl ResultHandle {
    fn rate_limited(&self) -> Result<Option<RateLimited>, TransportError> {
        self.rate_limit
            .lock()
            .map(|value| *value)
            .map_err(|_| TransportError::StagingUnavailable)
    }
    fn refusal(&self) -> Result<Option<RefusedByProvider>, TransportError> {
        self.refusal
            .lock()
            .map(|value| *value)
            .map_err(|_| TransportError::StagingUnavailable)
    }
    fn divergence(&self) -> Result<Option<ModelDivergence>, TransportError> {
        let value = self
            .divergence
            .lock()
            .map_err(|_| TransportError::StagingUnavailable)?;
        Ok(value.clone())
    }
    fn take(&self, receipt: &ActionReceipt) -> Result<Option<OpenAiOutcome>, TransportError> {
        let mut slot = self
            .staged
            .lock()
            .map_err(|_| TransportError::StagingUnavailable)?;
        let Some(value) = slot.as_ref() else {
            return Err(TransportError::StagingUnavailable);
        };
        if receipt.state != ActionState::ObservedSuccess
            || receipt.action_id != value.action
            || receipt.dispatch_id != value.dispatch
            || receipt.output_digest != Some(value.digest)
        {
            return Err(TransportError::ReceiptMismatch);
        }
        Ok(slot.take().map(|value| value.outcome))
    }
}

struct ModelExecutor {
    request: FrozenRequest,
    action: ActionId,
    digest: Sha256Digest,
    clock: Arc<dyn ClockPort>,
    staged: Arc<Mutex<Option<Staged>>>,
    rate_limit: Arc<Mutex<Option<RateLimited>>>,
    refusal: Arc<Mutex<Option<RefusedByProvider>>>,
    divergence: Arc<Mutex<Option<ModelDivergence>>>,
    consumed: AtomicBool,
    #[cfg(test)]
    fixture_ca: Option<reqwest::Certificate>,
}

/// Inputs to the existing broker dispatch; none independently grants authority.
pub struct BrokerDispatch<'a> {
    /// The broker that already owns the action and durable journal.
    pub broker: &'a ActionBroker,
    /// Exact authorized action.
    pub action: ActionId,
    /// Broker-issued decision reference.
    pub decision: &'a GuardDecisionRef,
    /// Current lineage fence revalidated by the broker.
    pub fence: LineageFence,
    /// Effective authority revalidated by the broker.
    pub authority: &'a EffectiveAuthority,
    /// Clock supplied by the runtime.
    pub clock: Arc<dyn ClockPort>,
    /// Secret store used only by the broker after authorization.
    pub secrets: &'a dyn SecretStore,
}

impl fmt::Debug for BrokerDispatch<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrokerDispatch")
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

/// Broker result and explicitly separate non-durable transport observation.
pub struct BrokerExecution {
    /// Actual broker response; an error may indicate an uncertain durable observation.
    pub receipt: Result<ActionReceipt, ActionBrokerError>,
    /// Model output, released only with a matching observed-success broker receipt.
    pub outcome: Result<Option<OpenAiOutcome>, TransportError>,
    /// Attributed local 429, if observed; it is not a durable receipt or retry grant.
    pub rate_limited: Result<Option<RateLimited>, TransportError>,
    /// Refusal the provider stated before generating, if observed; a local observation, not a
    /// durable receipt.
    pub refusal: Result<Option<RefusedByProvider>, TransportError>,
    /// Another model than the requested one, when the provider named one; a signal, not a failure.
    pub divergence: Result<Option<ModelDivergence>, TransportError>,
}

impl fmt::Debug for BrokerExecution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrokerExecution").finish_non_exhaustive()
    }
}

/// Run one request exclusively through `ActionBroker::execute_authorized`.
/// The caller must provide the runtime broker backed by its durable journal;
/// the broker owns dispatch and authorization checks. Test-memory brokers do
/// not prove this production precondition.
///
/// # Errors
/// Returns a local staging or digest error. Broker failures remain in `receipt`.
///
/// # Cancellation safety
/// Once broker dispatch is committed, cancellation leaves reconciliation to the broker.
pub async fn execute(
    request: FrozenRequest,
    dispatch: BrokerDispatch<'_>,
) -> Result<BrokerExecution, TransportError> {
    execute_inner(
        request,
        dispatch,
        #[cfg(test)]
        None,
    )
    .await
}

async fn execute_inner(
    request: FrozenRequest,
    dispatch: BrokerDispatch<'_>,
    #[cfg(test)] fixture_ca: Option<reqwest::Certificate>,
) -> Result<BrokerExecution, TransportError> {
    let (executor, handle) = build_executor(
        request,
        dispatch.action,
        dispatch.clock,
        #[cfg(test)]
        fixture_ca,
    )?;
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
    let rate_limited = handle.rate_limited();
    let refusal = handle.refusal();
    let divergence = handle.divergence();
    let outcome = match &receipt {
        Ok(receipt) => handle.take(receipt),
        Err(_) => Ok(None),
    };
    Ok(BrokerExecution {
        receipt,
        outcome,
        rate_limited,
        refusal,
        divergence,
    })
}

fn build_executor(
    request: FrozenRequest,
    action: ActionId,
    clock: Arc<dyn ClockPort>,
    #[cfg(test)] fixture_ca: Option<reqwest::Certificate>,
) -> Result<(ModelExecutor, ResultHandle), TransportError> {
    let digest = request.payload_digest()?;
    let staged = Arc::new(Mutex::new(None));
    let rate_limit = Arc::new(Mutex::new(None));
    let refusal = Arc::new(Mutex::new(None));
    let divergence = Arc::new(Mutex::new(None));
    Ok((
        ModelExecutor {
            request,
            action,
            digest,
            clock,
            staged: Arc::clone(&staged),
            rate_limit: Arc::clone(&rate_limit),
            refusal: Arc::clone(&refusal),
            divergence: Arc::clone(&divergence),
            consumed: AtomicBool::new(false),
            #[cfg(test)]
            fixture_ca,
        },
        ResultHandle {
            staged,
            rate_limit,
            refusal,
            divergence,
        },
    ))
}

#[cfg(test)]
pub(crate) async fn execute_fixture(
    request: FrozenRequest,
    dispatch: BrokerDispatch<'_>,
    ca: Option<reqwest::Certificate>,
) -> Result<BrokerExecution, TransportError> {
    execute_inner(request, dispatch, ca).await
}

pub(crate) fn output_value(outcome: &OpenAiOutcome) -> Value {
    fn usage(value: Option<&OpenAiUsage>) -> Value {
        value.map_or(Value::Null, |u| json!({"input":u.input,"output":u.output,"total":u.total,"cache":u.cache,"cache_write":u.cache_write,"reasoning":u.reasoning}))
    }
    match outcome {
        OpenAiOutcome::Success {
            text,
            tools,
            usage: u,
        } => {
            json!({"kind":"complete","text":text,"tools":tools.iter().map(|t| json!({"id":t.id,"name":t.name,"arguments":t.arguments})).collect::<Vec<_>>(),"usage":usage(u.as_ref())})
        }
        OpenAiOutcome::Refusal { reason, usage: u } => {
            json!({"kind":"refusal","reason":reason,"usage":usage(u.as_ref())})
        }
        OpenAiOutcome::Truncated { usage: u } => {
            json!({"kind":"truncated","usage":usage(u.as_ref())})
        }
        OpenAiOutcome::InvalidSchema { usage: u } => {
            json!({"kind":"invalid_contract","usage":usage(u.as_ref())})
        }
    }
}

impl ModelExecutor {
    fn matches_intent(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> bool {
        let Some(host) = self.request.endpoint.host_str() else {
            return false;
        };
        let port = self.request.endpoint.port_or_known_default();
        let targets = intent.resource_refs.iter().filter(|r| matches!(r, NormalizedResourceRef::ModelTarget { provider, model_id, locality: DataLocality::ApprovedRemote } if provider == "openai" && model_id == &self.request.model)).count();
        let endpoints = intent.resource_refs.iter().filter(|r| matches!(r, NormalizedResourceRef::NetworkEndpoint { host: name, port: p, .. } if name == host && *p == port)).count();
        intent.action_id == self.action
            && decision.action_id == self.action
            && intent.payload_digest == self.digest
            && decision.payload_digest == self.digest
            && intent.scope_revision == decision.scope_revision
            && intent.policy_revision == decision.policy_revision
            && intent.effects_class == EffectsClass::ModelDispatch
            && intent.verb == VERB
            && decision.executor == ExecutorKind::Unleash
            && targets == 1
            && endpoints == 1
            && intent.resource_refs.len() == 2
            && secrets.len() == 1
            && intent.secret_refs.as_slice() == std::slice::from_ref(&self.request.secret_ref)
            && self.clock.now_ms() < intent.action_deadline
            && decision
                .expiry
                .is_none_or(|deadline| self.clock.now_ms() < deadline)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Linear validation, one dispatch and outcome staging preserve the effect boundary"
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
            reason: "model_request_binding_rejected".into(),
        };
        let unknown = || ActionExecutionFailure::OutcomeUnknown {
            dispatch_id,
            reason: "model_transport_outcome_unknown".into(),
        };
        if !self.matches_intent(intent, decision, secrets) {
            return Err(denied());
        }
        if self.consumed.swap(true, Ordering::SeqCst) {
            return Err(unknown());
        }
        let mut authorization = None;
        if let Some(secret) = secrets.first() {
            if secret.expose_for_transport().is_empty() {
                return Err(denied());
            }
            let value = Zeroizing::new(format!("Bearer {}", secret.expose_for_transport()));
            let mut header =
                reqwest::header::HeaderValue::from_str(value.as_str()).map_err(|_| denied())?;
            header.set_sensitive(true);
            authorization = Some(header);
        }
        let now = self.clock.now_ms().as_i64();
        let deadline = decision
            .expiry
            .map_or(intent.action_deadline.as_i64(), |expiry| {
                expiry.as_i64().min(intent.action_deadline.as_i64())
            });
        let remaining = deadline
            .checked_sub(now)
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(denied)?;
        let builder = https_client_builder(remaining);
        #[cfg(test)]
        let builder = if let Some(ca) = &self.fixture_ca {
            builder.tls_certs_only([ca.clone()])
        } else {
            builder
        };
        let client = builder.build().map_err(|_| denied())?;
        let mut request = client
            .post(self.request.endpoint.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(self.request.body().to_string());
        if let Some(header) = authorization {
            request = request.header(reqwest::header::AUTHORIZATION, header);
        }
        let mut response = request.send().await.map_err(|_| unknown())?;
        let status = response.status().as_u16();
        if status == 429 {
            let retry_after = parse_retry_after(response.headers());
            *self.rate_limit.lock().map_err(|_| unknown())? = Some(RateLimited {
                action_id: self.action,
                dispatch_id,
                retry_after,
            });
            // The current broker executor port cannot carry a typed rate-limit
            // result; retain uncertainty rather than report ContractViolation.
            return Err(ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: unleash_protocol::provider_probe::REMOTE_PROBE_RATE_LIMITED_UNMAPPED.into(),
            });
        }
        if let ProviderAnswer::Refused { refusal, .. } = classify_provider_answer(status) {
            // REQ-MODEL-012: the provider refused before generating. This is a certain failure
            // without effect, not an unknown issue. No retry is decided here.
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
                .is_some_and(|n| n > MAX_RESPONSE as u64)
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
                    && !secrets
                        .iter()
                        .any(|secret| v.contains(secret.expose_for_transport()))
            })
            .map(str::to_owned);
        let mut parser = OpenAiStream::new(BTreeMap::new()).map_err(|_| unknown())?;
        let mut size = 0_usize;
        while let Some(chunk) = response.chunk().await.map_err(|_| unknown())? {
            size = size.saturating_add(chunk.len());
            if size > MAX_RESPONSE {
                return Err(unknown());
            }
            parser.push(&chunk).map_err(|_| unknown())?;
        }
        let outcome = parser
            .finish()
            .map_err(|_| unknown())?
            .ok_or_else(unknown)?;
        // REQ-MODEL-017: keep the reported identity as it came; never infer one.
        let divergence = ModelDivergence::between(&self.request.model, parser.reported_model());
        let digest = canonical_sha256(&output_value(&outcome)).map_err(|_| unknown())?;
        *self.divergence.lock().map_err(|_| unknown())? = divergence;
        let mut stage = self.staged.lock().map_err(|_| unknown())?;
        if stage.is_some() {
            return Err(unknown());
        }
        *stage = Some(Staged {
            action: self.action,
            dispatch: dispatch_id,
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

impl ActionExecutorPort for ModelExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        resolved_secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(self.run(dispatch_id, intent, decision, resolved_secrets))
    }
}

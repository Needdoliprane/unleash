// SPDX-License-Identifier: Apache-2.0
//! One generation probe to an approved remote destination, through the caller's broker.
//! The caller owns admission, placement evidence, budget and final resource disposition.
//! REQ-MODEL-015 : la destination est celle de la preuve de placement ; le transport n'ajoute
//! ni proxy implicite, ni redirection suivie, ni essai renouvelé.
//!
//! Deux responsabilités, deux frontières : ce module fige la requête, lie l'intention du
//! courtier à cette requête et prend le permis du dispatch avant tout effet ; l'échange
//! HTTP+SSE lui-même vit dans `exchange`, délégué et remplaçable sans toucher aux témoins.

mod exchange;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use unleash_action_broker::{
    ActionBrokerError, ActionExecutionFailure, ActionExecutionResult, ActionExecutorPort,
    ActionIntent, ActionReceipt, AuthorizationDecision, BoxFuture, EffectsClass, ExecutorKind,
    NormalizedResourceRef, ResolvedSecret,
};
use unleash_domain::{ActionId, ClockPort, DataLocality, DispatchId, SecretRef, Sha256Digest};
use unleash_protocol::provider_probe::{
    ProbeTerminalKind, ProbeUsage, REMOTE_PROBE_OUTCOME_UNKNOWN, REMOTE_PROBE_PERMIT_UNAVAILABLE,
    REMOTE_PROBE_RATE_LIMITED, REMOTE_PROBE_RATE_LIMITED_UNMAPPED, RemoteProbeDialect,
    RemoteProbePlacement, RemoteProbeRequestBinding, admitted_remote_probe_digest,
};
use unleash_protocol::{PlacementClass, ProviderTlsConfig};
use zeroize::Zeroizing;

use crate::provider_answer::{ModelDivergence, RefusedByProvider};
use crate::transport::{
    BrokerDispatch, ProfileRef, RateLimited, RetryAfter, TransportError, is_allowed_gemini_query,
    is_safe_gemini_stream_path, is_safe_prefixed_route,
};

use exchange::{ExchangeFailure, Exchanged, FrozenExchange, exchange};

const MAX_BODY: usize = 65_536;
const MAX_MODEL: usize = 256;
const PROVIDER_PROBE_VERB: &str = "model.provider_probe";
const BINDING_REJECTED: &str = "remote_probe_binding_rejected";

/// Limites temporelles d'une sonde admise.
#[derive(Debug, Clone, Copy)]
pub struct ProbeLimits {
    /// Délai maximal d'établissement de la connexion, en millisecondes.
    pub connect_ms: u64,
    /// Délai maximal de l'échange entier, en millisecondes.
    pub total_ms: u64,
}

/// Entrées exactes d'une admission distante que le transport fige.
pub struct AdmittedProbe<'a> {
    /// Placement retenu par l'admission durable.
    pub placement: &'a RemoteProbePlacement,
    /// Dialecte qualifié.
    pub dialect: RemoteProbeDialect,
    /// Hôte autorisé.
    pub host: &'a str,
    /// Fournisseur configuré.
    pub provider: &'a str,
    /// Modèle exact.
    pub model: &'a str,
    /// Identité de version du profil.
    pub profile: ProfileRef,
    /// Bornes temporelles réduites.
    pub limits: ProbeLimits,
    /// Octets canoniques du corps natif.
    pub body: Vec<u8>,
    /// Référence opaque du secret, ou `None` en mode `self_hosted_private` sans secret (mTLS).
    pub secret_ref: Option<SecretRef>,
}

impl fmt::Debug for AdmittedProbe<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdmittedProbe").finish_non_exhaustive()
    }
}

/// Immutable native probe request bound to an approved remote placement. It stores only an
/// opaque credential reference.
#[derive(Clone)]
pub struct FrozenProbeRequest {
    url: reqwest::Url,
    provider: String,
    model: String,
    body: Vec<u8>,
    body_digest: Sha256Digest,
    dialect: RemoteProbeDialect,
    secret_ref: Option<SecretRef>,
    custom_auth_header: Option<String>,
    use_bearer_auth: bool,
    tls: Option<ProviderTlsConfig>,
    extra_headers: BTreeMap<String, String>,
    placement: PlacementClass,
    connect_ms: u64,
    total_ms: u64,
    digest: Sha256Digest,
}

impl fmt::Debug for FrozenProbeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenProbeRequest").finish_non_exhaustive()
    }
}

impl FrozenProbeRequest {
    /// Freeze the native request of an admitted probe on its approved remote placement.
    ///
    /// # Errors
    /// Rejects a route, host, port or dialect that differs from the placement, an oversized
    /// body or model, and inconsistent time bounds.
    pub fn from_admitted_body(admitted: AdmittedProbe<'_>) -> Result<Self, TransportError> {
        let AdmittedProbe {
            placement,
            dialect,
            host,
            provider,
            model,
            profile,
            limits,
            body,
            secret_ref,
        } = admitted;
        let url =
            reqwest::Url::parse(&placement.endpoint).map_err(|_| TransportError::InvalidRequest)?;
        let route_ok = match dialect {
            RemoteProbeDialect::GoogleGeminiNative => {
                is_safe_gemini_stream_path(url.path()) && is_allowed_gemini_query(&url)
            }
            RemoteProbeDialect::OpenaiResponses
            | RemoteProbeDialect::AnthropicMessages
            | RemoteProbeDialect::OpenaiChatCompletions => {
                is_safe_prefixed_route(url.path(), dialect.route()) && url.query().is_none()
            }
        };
        if url.scheme() != "https"
            || url.host_str() != Some(host)
            || host != placement.host
            || crate::transport::is_forbidden_or_loopback_ip_literal(url.host_str())
            || url.port_or_known_default() != Some(placement.port)
            || !route_ok
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || provider.trim().is_empty()
            || model.trim().is_empty()
            || model.len() > MAX_MODEL
            || body.len() > MAX_BODY
            || !(1..=limits.total_ms).contains(&limits.connect_ms)
        {
            return Err(TransportError::InvalidRequest);
        }
        crate::transport::enforce_openrouter_free_only(
            &url,
            provider,
            model,
            crate::transport::is_openrouter_free_only_env(),
        )?;
        let body_digest = Sha256Digest::from_bytes(&body);
        let request = RemoteProbeRequestBinding {
            dialect,
            endpoint: url.as_str(),
            host,
            port: placement.port,
            profile_id: profile.id.as_str(),
            profile_version: profile.version,
            profile_digest: profile.digest,
            connect_ms: limits.connect_ms,
            total_ms: limits.total_ms,
            body_digest,
            secret_ref_digest: secret_ref
                .as_ref()
                .map(|r| Sha256Digest::from_bytes(r.as_opaque_str().as_bytes())),
        }
        .digest()
        .map_err(|_| TransportError::Digest)?;
        let digest =
            admitted_remote_probe_digest(request, placement).map_err(|_| TransportError::Digest)?;
        Ok(Self {
            url,
            provider: provider.to_owned(),
            model: model.to_owned(),
            body,
            body_digest,
            dialect,
            secret_ref,
            custom_auth_header: None,
            use_bearer_auth: false,
            tls: None,
            extra_headers: BTreeMap::new(),
            placement: PlacementClass::ExternalCloud,
            connect_ms: limits.connect_ms,
            total_ms: limits.total_ms,
            digest,
        })
    }

    /// Configure an explicit custom HTTP header name (`ProviderAuthentication::CustomHeader`)
    /// so the secret is transmitted verbatim in that header instead of `Authorization: Bearer`.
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

    /// Force `Authorization: Bearer <secret>` authentication (e.g. Vertex AI `OAuth2` Bearer
    /// on [`RemoteProbeDialect::GoogleGeminiNative`], aligned with conversation and inventory;
    /// `CDX-UNL-020`).
    #[must_use]
    pub const fn with_bearer_auth(mut self, use_bearer: bool) -> Self {
        self.use_bearer_auth = use_bearer;
        self
    }

    /// Attach profile private CA PEM / mTLS client identity configuration (`ADR-28`, `CDX-UNL-020`).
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

    /// Set the effective placement class for placement-aware DNS/TLS checks (`CDX-UNL-020`).
    #[must_use]
    pub const fn with_placement_class(mut self, placement: PlacementClass) -> Self {
        self.placement = placement;
        self
    }

    /// Digest binding the native request, the placement and the durable admission.
    pub const fn payload_digest(&self) -> Sha256Digest {
        self.digest
    }

    /// Digest of the exact frozen body, bound into the probe's broker intent.
    pub const fn body_digest(&self) -> Sha256Digest {
        self.body_digest
    }
}

/// Exact attribution of a completed remote probe exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeObservation {
    /// Action owning the exchange.
    pub action_id: ActionId,
    /// Transport dispatch actually executed.
    pub dispatch_id: DispatchId,
    /// Admitted request, as recorded by the durable dispatch marker.
    pub request_digest: Sha256Digest,
    /// Bounded response body actually received.
    pub response_digest: Sha256Digest,
    /// Canonical digest of the observed outcome.
    pub outcome_digest: Sha256Digest,
    /// Closed semantic terminal variant preserved from the stream.
    pub terminal_kind: ProbeTerminalKind,
    /// Model identifier reported by the provider when present.
    pub reported_model: Option<String>,
    /// Usage reported by the provider, when reported and arithmetically coherent.
    pub usage: Option<ProbeUsage>,
    /// True when the provider reported arithmetically incoherent usage counters.
    pub usage_incoherent: bool,
    /// Local time at which the response was observed.
    pub observed_at_ms: unleash_domain::TimestampMs,
}

/// Identity the transport must obtain from its owner immediately before any exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeDispatchPermit {
    /// Action whose dispatch was committed.
    pub action_id: ActionId,
    /// Transport dispatch recorded by the writer.
    pub dispatch_id: DispatchId,
    /// Admitted native request.
    pub request_digest: Sha256Digest,
}

type TakePermit = Box<dyn FnOnce(ProbeDispatchPermit) -> Result<(), ProbeTransportError> + Send>;

/// Adopts the observation before broker success is published.
pub trait ProbeObservationPort: Send + Sync {
    /// Acknowledge exact adoption or preserve an unknown outcome.
    ///
    /// # Errors
    /// Returns [`ProbeTransportError::StagingUnavailable`] (or another [`ProbeTransportError`])
    /// when the observation cannot be durably staged for the committed dispatch, forcing the
    /// caller to preserve an unknown outcome instead of claiming success.
    ///
    /// # Cancellation safety
    /// Dropping the returned future before completion leaves the adoption status uncertain;
    /// callers must treat a cancelled call as an unknown outcome and reconcile before retrying.
    fn persist<'a>(
        &'a self,
        observation: &'a ProbeObservation,
    ) -> BoxFuture<'a, Result<(), ProbeTransportError>>;
}

/// Failure detected before a usable broker result was obtained.
#[derive(Debug, thiserror::Error)]
pub enum ProbeTransportError {
    /// Invalid request or action binding.
    #[error("invalid remote probe request")]
    InvalidRequest,
    /// Unable to build the canonical identity.
    #[error("remote probe digest unavailable")]
    Digest,
    /// The result could not be staged.
    #[error("remote probe staging unavailable")]
    StagingUnavailable,
}

/// Trust roots applied to the TLS validation of a remote probe.
#[derive(Debug, Clone, Default)]
pub struct ProbeTlsRoots {
    pinned: Vec<reqwest::Certificate>,
}

impl ProbeTlsRoots {
    /// Validation of the platform store; no root is added or replaced.
    #[must_use]
    pub const fn platform() -> Self {
        Self { pinned: Vec::new() }
    }

    /// Replace the platform validation by these DER roots only. Reserved for tests and
    /// isolation: the product validates remote providers with the platform store.
    ///
    /// # Errors
    /// Rejects an unreadable DER certificate.
    pub fn pinned(der_roots: &[Vec<u8>]) -> Result<Self, TransportError> {
        let pinned = der_roots
            .iter()
            .map(|der| {
                reqwest::Certificate::from_der(der).map_err(|_| TransportError::InvalidRequest)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { pinned })
    }

    /// Indique si la validation de plateforme est remplacée par des racines épinglées.
    #[must_use]
    pub fn is_pinned(&self) -> bool {
        !self.pinned.is_empty()
    }

    pub(crate) fn pinned_certs(&self) -> &[reqwest::Certificate] {
        &self.pinned
    }
}

/// Diagnostics complémentaires locaux alloués sur le tas lors d'une sonde distante.
#[derive(Debug)]
pub struct ProbeExecutionDiagnostics {
    /// Refus que le fournisseur a déclaré avant génération (`400`/`401`/`403`/`404`/`413`/`415`/`422`),
    /// si observé ; observation locale, jamais corps fournisseur brut.
    pub refusal: Result<Option<RefusedByProvider>, ProbeTransportError>,
    /// Observation locale attribuée de limitation 429 ; ne vaut jamais reprise durable.
    pub rate_limited: Result<Option<RateLimited>, ProbeTransportError>,
    /// Autre modèle que celui demandé lorsque le fournisseur en nomme un ; signal, non échec.
    pub divergence: Result<Option<ModelDivergence>, ProbeTransportError>,
}

/// Broker result of one probe exchange.
pub struct ProbeExecution {
    /// Actual broker response; an error may indicate an uncertain durable observation.
    pub receipt: Result<ActionReceipt, ActionBrokerError>,
    /// Diagnostics locaux complémentaires de l'échange (refus, 429, divergence de modèle).
    pub diagnostics: Box<ProbeExecutionDiagnostics>,
}

impl fmt::Debug for ProbeExecution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProbeExecution").finish_non_exhaustive()
    }
}

/// Execute one admitted probe through the caller's broker and its journal.
///
/// The broker journal must carry the probe's dispatch marker; the permit owner takes the exact
/// live Store permit when `take_permit` receives the committed identity, before any exchange.
///
/// # Errors
/// Returns a local error only when the request cannot be frozen; broker failures stay in
/// `receipt`. A permit not taken, or an intent diverging from the frozen body, is reported by
/// the broker as a refusal without effect, before any request.
///
/// # Cancellation safety
/// After the dispatch commit, cancellation requires reconciliation, never another POST.
pub async fn execute_remote_probe(
    request: FrozenProbeRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn ProbeObservationPort,
    take_permit: impl FnOnce(ProbeDispatchPermit) -> Result<(), ProbeTransportError> + Send + 'static,
    roots: &ProbeTlsRoots,
) -> Result<ProbeExecution, ProbeTransportError> {
    execute_remote_probe_inner(request, dispatch, port, take_permit, roots, false).await
}

/// Exécute une sonde distante avec reprise bornée sur HTTP 429 (`F012-R02` / `Q-07`) :
/// au plus 3 tentatives, respect de `Retry-After` (<= 300 s) ou backoff exponentiel borné,
/// puis échec terminal certain sans effet (`provider_rate_limited`).
///
/// # Errors
/// Même contrat d'erreur locale que [`execute_remote_probe`].
pub async fn execute_remote_probe_with_retry(
    request: FrozenProbeRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn ProbeObservationPort,
    take_permit: impl FnOnce(ProbeDispatchPermit) -> Result<(), ProbeTransportError> + Send + 'static,
    roots: &ProbeTlsRoots,
) -> Result<ProbeExecution, ProbeTransportError> {
    execute_remote_probe_inner(request, dispatch, port, take_permit, roots, true).await
}

async fn execute_remote_probe_inner(
    request: FrozenProbeRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn ProbeObservationPort,
    take_permit: impl FnOnce(ProbeDispatchPermit) -> Result<(), ProbeTransportError> + Send + 'static,
    roots: &ProbeTlsRoots,
    retry_on_rate_limit: bool,
) -> Result<ProbeExecution, ProbeTransportError> {
    Box::pin(async move {
        let executor = ProbeExecutor {
            digest: request.digest,
            request,
            action: dispatch.action,
            clock: dispatch.clock,
            port,
            take_permit: Mutex::new(Some(Box::new(take_permit) as TakePermit)),
            roots: roots.clone(),
            retry_on_rate_limit,
            consumed: AtomicBool::new(false),
            refusal: Mutex::new(None),
            rate_limit: Mutex::new(None),
            divergence: Mutex::new(None),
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
        let refusal = executor
            .refusal
            .lock()
            .map(|slot| *slot)
            .map_err(|_| ProbeTransportError::StagingUnavailable);
        let rate_limited = executor
            .rate_limit
            .lock()
            .map(|slot| *slot)
            .map_err(|_| ProbeTransportError::StagingUnavailable);
        let divergence = executor
            .divergence
            .lock()
            .map(|slot| slot.clone())
            .map_err(|_| ProbeTransportError::StagingUnavailable);
        Ok(ProbeExecution {
            receipt,
            diagnostics: Box::new(ProbeExecutionDiagnostics {
                refusal,
                rate_limited,
                divergence,
            }),
        })
    })
    .await
}

struct ProbeExecutor<'a> {
    request: FrozenProbeRequest,
    action: ActionId,
    /// Requête native liée au placement et à l'admission, attendue sur le marqueur de dispatch.
    digest: Sha256Digest,
    clock: Arc<dyn ClockPort>,
    port: &'a dyn ProbeObservationPort,
    take_permit: Mutex<Option<TakePermit>>,
    roots: ProbeTlsRoots,
    retry_on_rate_limit: bool,
    consumed: AtomicBool,
    refusal: Mutex<Option<RefusedByProvider>>,
    rate_limit: Mutex<Option<RateLimited>>,
    divergence: Mutex<Option<ModelDivergence>>,
}

impl ProbeExecutor<'_> {
    /// L'intention et la décision du courtier lient exactement le corps figé, la destination
    /// autorisée et la seule référence opaque du secret.
    fn bound(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> bool {
        let Some(host) = self.request.url.host_str() else {
            return false;
        };
        let Some(port) = self.request.url.port_or_known_default() else {
            return false;
        };
        let provider = self.request.provider.as_str();
        let model = self.request.model.as_str();
        let targets = intent
            .resource_refs
            .iter()
            .filter(|resource| {
                matches!(
                    resource,
                    NormalizedResourceRef::ModelTarget {
                        provider: declared,
                        model_id,
                        locality: DataLocality::ApprovedRemote,
                    } if declared == provider && model_id == model
                )
            })
            .count();
        let endpoints = intent
            .resource_refs
            .iter()
            .filter(|resource| {
                matches!(
                    resource,
                    NormalizedResourceRef::NetworkEndpoint { host: name, port: declared, .. }
                        if name == host && *declared == Some(port)
                )
            })
            .count();
        intent.action_id == self.action
            && decision.action_id == self.action
            && intent.payload_digest == self.request.body_digest
            && decision.payload_digest == self.request.body_digest
            && intent.scope_revision == decision.scope_revision
            && intent.policy_revision == decision.policy_revision
            && intent.effects_class == EffectsClass::ModelDispatch
            && intent.verb == PROVIDER_PROBE_VERB
            && decision.executor == ExecutorKind::Unleash
            && intent.resource_refs.len() == 2
            && targets == 1
            && endpoints == 1
            && (self.request.secret_ref.is_some()
                || self.request.placement == PlacementClass::SelfHostedPrivate)
            && intent.secret_refs.as_slice() == self.request.secret_ref.as_slice()
            && secrets.len() == intent.secret_refs.len()
            && self.clock.now_ms() < intent.action_deadline
            && decision
                .expiry
                .is_none_or(|expiry| self.clock.now_ms() < expiry)
    }

    /// Délai restant borné par l'échéance de l'action et celle de la décision.
    fn remaining_ms(&self, intent: &ActionIntent, decision: &AuthorizationDecision) -> Option<u64> {
        let deadline = decision.expiry.map_or(intent.action_deadline, |expiry| {
            expiry.min(intent.action_deadline)
        });
        u64::try_from(
            deadline
                .as_i64()
                .checked_sub(self.clock.now_ms().as_i64())?,
        )
        .ok()
        .filter(|remaining| *remaining > 0)
    }

    /// En-tête d'authentification du dialecte, marqué sensible ; jamais journalisé.
    fn credential(&self, secret: &ResolvedSecret) -> Option<reqwest::header::HeaderValue> {
        let value = Zeroizing::new(if self.request.custom_auth_header.is_some() {
            secret.expose_for_transport().to_owned()
        } else if self.request.use_bearer_auth {
            format!("Bearer {}", secret.expose_for_transport())
        } else {
            match self.request.dialect {
                RemoteProbeDialect::OpenaiResponses | RemoteProbeDialect::OpenaiChatCompletions => {
                    format!("Bearer {}", secret.expose_for_transport())
                }
                RemoteProbeDialect::AnthropicMessages | RemoteProbeDialect::GoogleGeminiNative => {
                    secret.expose_for_transport().to_owned()
                }
            }
        });
        let mut credential = reqwest::header::HeaderValue::from_str(value.as_str()).ok()?;
        credential.set_sensitive(true);
        Some(credential)
    }

    fn record_exchange_failure(
        &self,
        dispatch_id: DispatchId,
        failure: &ExchangeFailure,
    ) -> ActionExecutionFailure {
        let unknown = || ActionExecutionFailure::OutcomeUnknown {
            dispatch_id,
            reason: REMOTE_PROBE_OUTCOME_UNKNOWN.into(),
        };
        match *failure {
            ExchangeFailure::Refused { status, refusal } => {
                let Ok(mut slot) = self.refusal.lock() else {
                    return unknown();
                };
                *slot = Some(RefusedByProvider {
                    action_id: self.action,
                    dispatch_id,
                    status,
                    refusal,
                });
                ActionExecutionFailure::ConfirmedFailureNoEffect {
                    dispatch_id,
                    reason: refusal.reason().into(),
                }
            }
            ExchangeFailure::RateLimited { retry_after } => {
                let Ok(mut slot) = self.rate_limit.lock() else {
                    return unknown();
                };
                *slot = Some(RateLimited {
                    action_id: self.action,
                    dispatch_id,
                    retry_after,
                });
                if self.retry_on_rate_limit {
                    ActionExecutionFailure::ConfirmedFailureNoEffect {
                        dispatch_id,
                        reason: REMOTE_PROBE_RATE_LIMITED.into(),
                    }
                } else {
                    ActionExecutionFailure::OutcomeUnknown {
                        dispatch_id,
                        reason: REMOTE_PROBE_RATE_LIMITED_UNMAPPED.into(),
                    }
                }
            }
            ExchangeFailure::Unknown => unknown(),
        }
    }

    fn rate_limit_retry_delay_ms(&self, attempt: u32, retry_after: RetryAfter) -> Option<u64> {
        if !self.retry_on_rate_limit || attempt >= 3 {
            return None;
        }
        match retry_after {
            RetryAfter::BeyondLimit => None,
            RetryAfter::Seconds(secs) => Some(secs.saturating_mul(1_000)),
            RetryAfter::Unavailable => {
                let base_ms = 1_000_u64
                    .checked_shl(attempt.saturating_sub(1))
                    .unwrap_or(4_000);
                let min_jitter = 50_u64.min(base_ms);
                let span = base_ms.saturating_sub(min_jitter).saturating_add(1);
                let seed = self.clock.now_ms().as_i64().unsigned_abs()
                    ^ (u64::from(attempt).wrapping_mul(0x9e37_79b9_7f4a_7c15));
                Some(min_jitter.saturating_add(seed % span))
            }
        }
    }
}

impl ProbeExecutor<'_> {
    async fn execute_with_rate_limit_retries(
        &self,
        dispatch_id: DispatchId,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secret: Option<&ResolvedSecret>,
    ) -> Result<Exchanged, ActionExecutionFailure> {
        let denied = || ActionExecutionFailure::ConfirmedFailureNoEffect {
            dispatch_id,
            reason: BINDING_REJECTED.into(),
        };
        let unknown = || ActionExecutionFailure::OutcomeUnknown {
            dispatch_id,
            reason: REMOTE_PROBE_OUTCOME_UNKNOWN.into(),
        };
        let mut attempt = 1_u32;
        loop {
            if !self.bound(intent, decision, secret.map_or(&[], std::slice::from_ref)) {
                return Err(denied());
            }
            let credential = match secret {
                Some(resolved) => Some(self.credential(resolved).ok_or_else(denied)?),
                None => None,
            };
            let remaining_ms = self.remaining_ms(intent, decision).ok_or_else(unknown)?;
            match exchange(
                FrozenExchange {
                    url: &self.request.url,
                    dialect: self.request.dialect,
                    body: &self.request.body,
                    credential,
                    custom_auth_header: self.request.custom_auth_header.as_deref(),
                    use_bearer_auth: self.request.use_bearer_auth,
                    tls: self.request.tls.as_ref(),
                    extra_headers: &self.request.extra_headers,
                    placement: self.request.placement,
                    connect_ms: self.request.connect_ms,
                    total_ms: self.request.total_ms,
                },
                remaining_ms,
                &self.roots,
            )
            .await
            {
                Ok(exchanged) => return Ok(exchanged),
                Err(failure @ ExchangeFailure::RateLimited { retry_after }) => {
                    let mapped = self.record_exchange_failure(dispatch_id, &failure);
                    let Some(delay_ms) = self.rate_limit_retry_delay_ms(attempt, retry_after)
                    else {
                        return Err(mapped);
                    };
                    let Some(left_ms) = self.remaining_ms(intent, decision) else {
                        return Err(mapped);
                    };
                    if delay_ms >= left_ms {
                        return Err(mapped);
                    }
                    if delay_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    }
                    attempt = attempt.saturating_add(1);
                }
                Err(failure) => {
                    return Err(self.record_exchange_failure(dispatch_id, &failure));
                }
            }
        }
    }
}

impl ActionExecutorPort for ProbeExecutor<'_> {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            let denied = || ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id,
                reason: BINDING_REJECTED.into(),
            };
            let unknown = || ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: REMOTE_PROBE_OUTCOME_UNKNOWN.into(),
            };
            let refused = || ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id,
                reason: REMOTE_PROBE_PERMIT_UNAVAILABLE.into(),
            };
            if !self.bound(intent, decision, secrets) {
                return Err(denied());
            }
            if self.consumed.swap(true, Ordering::SeqCst) {
                return Err(unknown());
            }
            // Le permis exact du dispatch est pris avant toute ouverture de transport.
            let take_permit = self
                .take_permit
                .lock()
                .map_err(|_| unknown())?
                .take()
                .ok_or_else(refused)?;
            take_permit(ProbeDispatchPermit {
                action_id: self.action,
                dispatch_id,
                request_digest: self.digest,
            })
            .map_err(|_| refused())?;
            let secret = match secrets.first() {
                Some(resolved) => {
                    if resolved.expose_for_transport().is_empty() {
                        return Err(denied());
                    }
                    Some(resolved)
                }
                None if self.request.secret_ref.is_none() => None,
                None => return Err(denied()),
            };

            let Exchanged {
                body_digest,
                outcome_digest,
                terminal_kind,
                reported_model,
                usage,
                usage_incoherent,
            } = self
                .execute_with_rate_limit_retries(dispatch_id, intent, decision, secret)
                .await?;
            *self.divergence.lock().map_err(|_| unknown())? =
                ModelDivergence::between(&self.request.model, reported_model.as_deref());
            let observation = ProbeObservation {
                action_id: self.action,
                dispatch_id,
                request_digest: self.digest,
                response_digest: body_digest,
                outcome_digest,
                terminal_kind,
                reported_model,
                usage,
                usage_incoherent,
                observed_at_ms: self.clock.now_ms(),
            };
            // L'observation est adoptée par le propriétaire du marqueur avant le succès publié.
            self.port
                .persist(&observation)
                .await
                .map_err(|_| unknown())?;
            Ok(ActionExecutionResult {
                dispatch_id,
                provider_request_id: None,
                output_digest: outcome_digest,
                observed_at_ms: observation.observed_at_ms,
            })
        })
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Passive extended provider inventory (`F-FUNC-04a`, `ADR-28`):
//! - `OpenAI`-compatible local, self-hosted, and cloud endpoints (`GET .../models`, including
//!   `OpenRouter` `/api/v1/models` and safe base path prefixes).
//! - Native Google Gemini endpoints (`GET .../v1beta/models`, strictly via `x-goog-api-key`
//!   header or Vertex `Bearer` — NEVER `?key=` query parameters; strict HTTPS + TLS 1.2+).
//! - Honors `ProviderTlsConfig` (private CA PEM + mTLS, zero TLS bypass), anti-IMDS/SSRF DNS
//!   guard, and strict sovereignty (`model_policy=forbidden` refuses ALL probes; `local_only`
//!   never contacts non-loopback hosts).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, HeaderName, HeaderValue,
};
use serde::Deserialize;
use tokio::time::Instant;
use unleash_action_broker::{
    ActionExecutionFailure, ActionExecutionResult, ActionExecutorPort, ActionIntent,
    AuthorizationDecision, BoxFuture, EffectsClass, ExecutorKind, NormalizedResourceRef,
    ResolvedSecret,
};
use unleash_domain::{
    ActionId, ActionState, ClockPort, DataLocality, DispatchId, ModelPolicy, SecretRef,
    Sha256Digest,
};
use unleash_protocol::provider_inventory::{
    ExtendedInventoryAuthBinding, ExtendedInventoryDialect, ExtendedInventoryDigestInput,
    GeminiListedModel, GeminiModelsInventory, MAX_INVENTORY_FACT_BYTES, MAX_INVENTORY_LIST_BYTES,
    OllamaInventory, OpenAiListedModel, OpenAiModelsInventory, extended_inventory_request_digest,
    is_safe_inventory_path,
};
use unleash_protocol::{
    PlacementClass, ProviderTlsConfig, canonicalize_to_vec, is_forbidden_remote_ip, is_loopback_ip,
};
use zeroize::Zeroizing;

use super::{
    INVENTORY_VERB, InventoryAttemptError, InventoryError, InventoryExecution,
    InventoryObservation, InventoryObservationPort, InventoryOutcome, ObservedInventory, Stage,
};
use crate::connect_transport::CertificateValidation;
use crate::probe_transport::ProbeTlsRoots;
use crate::tls::{
    ProviderTransportSecurity, SovereigntyError, build_provider_http_client_with_fixture_roots,
    validate_endpoint_url_for_placement,
};
use crate::transport::{BrokerDispatch, ProfileRef};

const MAX_INVENTORY_TIMEOUT_MS: u64 = 60_000;
const MAX_MODEL_ID_BYTES: usize = 256;

/// Mode d'authentification d'une requête d'inventaire passif étendu (zéro secret stocké).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtendedInventoryAuth {
    /// Aucune authentification (`local_loopback` ou `self_hosted_private` uniquement).
    None,
    /// `Authorization: Bearer <secret>` résolu via le courtier au seul moment du dispatch.
    Bearer {
        /// Référence opaque au coffre.
        secret_ref: SecretRef,
    },
    /// En-tête natif Google AI Studio `x-goog-api-key: <secret>` (jamais `?key=`).
    GoogleApiKey {
        /// Référence opaque au coffre.
        secret_ref: SecretRef,
    },
    /// En-tête HTTP explicite (`ProviderAuthentication::CustomHeader`).
    CustomHeader {
        /// Nom exact de l'en-tête HTTP.
        header_name: String,
        /// Référence opaque au coffre.
        secret_ref: SecretRef,
    },
}

impl ExtendedInventoryAuth {
    /// Référence opaque au coffre si cette authentification exige un secret.
    #[must_use]
    pub const fn secret_ref(&self) -> Option<&SecretRef> {
        match self {
            Self::None => None,
            Self::Bearer { secret_ref }
            | Self::GoogleApiKey { secret_ref }
            | Self::CustomHeader { secret_ref, .. } => Some(secret_ref),
        }
    }

    fn as_binding(&self) -> ExtendedInventoryAuthBinding<'_> {
        match self {
            Self::None => ExtendedInventoryAuthBinding::None,
            Self::Bearer { secret_ref } => ExtendedInventoryAuthBinding::Bearer(secret_ref),
            Self::GoogleApiKey { secret_ref } => {
                ExtendedInventoryAuthBinding::GoogleApiKey(secret_ref)
            }
            Self::CustomHeader {
                header_name,
                secret_ref,
            } => ExtendedInventoryAuthBinding::CustomHeader {
                header_name: header_name.as_str(),
                secret_ref,
            },
        }
    }
}

/// Spécification immuable d'une sonde d'inventaire passif étendu (`F-FUNC-04a`).
pub struct ExtendedInventorySpec {
    /// URL complète de la route passive (`.../models` ou `.../v1beta/models`), sans query.
    pub endpoint: String,
    /// Dialecte filaire (`OpenAiModels` ou `GoogleGeminiModels`).
    pub dialect: ExtendedInventoryDialect,
    /// Classe de placement souveraine effective.
    pub placement: PlacementClass,
    /// Contrainte de localité de données de la sonde.
    pub locality: DataLocality,
    /// Politique modèle effective : `ModelPolicy::Forbidden` refuse TOUTE sonde avant réseau.
    pub model_policy: ModelPolicy,
    /// Identité versionnée du profil configuré.
    pub profile: ProfileRef,
    /// Mode d'authentification opaque (zéro secret brut).
    pub auth: ExtendedInventoryAuth,
    /// Configuration TLS/mTLS optionnelle (CA privée PEM et/ou identité client mTLS).
    pub tls: Option<ProviderTlsConfig>,
    /// En-têtes HTTP non-secrets optionnels (ex. `HTTP-Referer`, `X-Title`).
    pub extra_headers: BTreeMap<String, String>,
    /// Délai de connexion TCP/TLS en millisecondes.
    pub connect_timeout_ms: u64,
    /// Délai global de l'échange en millisecondes.
    pub timeout_ms: u64,
    /// Plafond strict de la réponse en octets (`<= MAX_INVENTORY_LIST_BYTES`).
    pub max_response_bytes: usize,
}

impl fmt::Debug for ExtendedInventorySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtendedInventorySpec")
            .field("dialect", &self.dialect)
            .field("placement", &self.placement)
            .field("locality", &self.locality)
            .field("model_policy", &self.model_policy)
            .finish_non_exhaustive()
    }
}

/// Vérifie la souveraineté d'une sonde d'inventaire passif avant toute préparation réseau (`F-FUNC-04a`).
///
/// - `model_policy = forbidden` interdit **toute** sonde (locale, auto-hébergée ou cloud).
/// - `data_locality = local_only` interdit tout placement non `local_loopback` (zéro repli silencieux).
///
/// # Errors
/// Retourne [`SovereigntyError::ModelPolicyForbidden`] ou [`SovereigntyError::ForbiddenPlacementFallback`].
pub const fn validate_inventory_sovereignty(
    placement: PlacementClass,
    locality: DataLocality,
    model_policy: ModelPolicy,
) -> Result<(), SovereigntyError> {
    if matches!(model_policy, ModelPolicy::Forbidden) {
        return Err(SovereigntyError::ModelPolicyForbidden);
    }
    if matches!(locality, DataLocality::LocalOnly)
        && !matches!(placement, PlacementClass::LocalLoopback)
    {
        return Err(SovereigntyError::ForbiddenPlacementFallback {
            primary: PlacementClass::LocalLoopback.as_str(),
            target: placement.as_str(),
        });
    }
    Ok(())
}

/// Requête figée d'inventaire passif étendu (`OpenAI`-compat / `OpenRouter` / Self-Hosted / Google Gemini).
pub struct FrozenExtendedInventoryRequest {
    url: reqwest::Url,
    host: String,
    port: u16,
    dialect: ExtendedInventoryDialect,
    placement: PlacementClass,
    locality: DataLocality,
    model_policy: ModelPolicy,
    auth: ExtendedInventoryAuth,
    tls: Option<ProviderTlsConfig>,
    extra_headers: BTreeMap<String, String>,
    connect_timeout_ms: u64,
    timeout_ms: u64,
    max_response_bytes: usize,
    digest: Sha256Digest,
    fixture_tls_roots: ProbeTlsRoots,
}

impl fmt::Debug for FrozenExtendedInventoryRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenExtendedInventoryRequest")
            .field("dialect", &self.dialect)
            .field("placement", &self.placement)
            .field("locality", &self.locality)
            .finish_non_exhaustive()
    }
}

fn is_loopback_host_str(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(is_loopback_ip)
}

fn validate_extra_headers_non_secret(
    headers: &BTreeMap<String, String>,
) -> Result<(), InventoryError> {
    for (raw_name, raw_val) in headers {
        let lower = raw_name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "authorization"
                | "proxy-authorization"
                | "cookie"
                | "set-cookie"
                | "x-api-key"
                | "x-goog-api-key"
                | "api-key"
                | "x-auth-token"
        ) || lower.contains("secret")
            || lower.contains("token")
            || lower.contains("password")
        {
            return Err(InventoryError::InvalidRequest);
        }
        HeaderName::from_bytes(raw_name.as_bytes()).map_err(|_| InventoryError::InvalidRequest)?;
        HeaderValue::from_str(raw_val).map_err(|_| InventoryError::InvalidRequest)?;
    }
    Ok(())
}

impl FrozenExtendedInventoryRequest {
    /// Fige et valide pré-réseau une requête d'inventaire passif étendu (`F-FUNC-04a`).
    ///
    /// # Errors
    /// Refuse toute violation de souveraineté (`model_policy=forbidden`, `local_only` vers hôte
    /// distant), schéma non HTTPS hors loopback ou sur Gemini, paramètre query (`?key=`),
    /// authentification `None` sur `ExternalCloud`, chemin hors `/models`, ou bornes hors plage.
    pub fn new(spec: ExtendedInventorySpec) -> Result<Self, InventoryError> {
        validate_inventory_sovereignty(spec.placement, spec.locality, spec.model_policy)
            .map_err(|_| InventoryError::InvalidRequest)?;

        if !(1..=MAX_INVENTORY_TIMEOUT_MS).contains(&spec.timeout_ms)
            || !(1..=spec.timeout_ms).contains(&spec.connect_timeout_ms)
            || !(1..=MAX_INVENTORY_LIST_BYTES).contains(&spec.max_response_bytes)
        {
            return Err(InventoryError::InvalidRequest);
        }

        let url = validate_endpoint_url_for_placement(&spec.endpoint, spec.placement)
            .map_err(|_| InventoryError::InvalidRequest)?;
        if url.query().is_some() || !is_safe_inventory_path(url.path(), spec.dialect) {
            return Err(InventoryError::InvalidRequest);
        }
        if spec.dialect == ExtendedInventoryDialect::GoogleGeminiModels && url.scheme() != "https" {
            return Err(InventoryError::InvalidRequest);
        }

        let host = url
            .host_str()
            .ok_or(InventoryError::InvalidRequest)?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = url
            .port_or_known_default()
            .filter(|p| *p != 0)
            .ok_or(InventoryError::InvalidRequest)?;

        if host.parse::<IpAddr>().is_ok_and(|ip| {
            is_forbidden_remote_ip(ip)
                || (spec.placement != PlacementClass::LocalLoopback && is_loopback_ip(ip))
        }) {
            return Err(InventoryError::InvalidRequest);
        }
        if (spec.locality == DataLocality::LocalOnly
            || spec.placement == PlacementClass::LocalLoopback)
            && !is_loopback_host_str(&host)
        {
            return Err(InventoryError::InvalidRequest);
        }

        match &spec.auth {
            ExtendedInventoryAuth::None if spec.placement == PlacementClass::ExternalCloud => {
                return Err(InventoryError::InvalidRequest);
            }
            ExtendedInventoryAuth::CustomHeader { header_name, .. } => {
                let trimmed = header_name.trim();
                if trimmed.is_empty()
                    || trimmed.len() > 64
                    || HeaderName::from_bytes(trimmed.as_bytes()).is_err()
                {
                    return Err(InventoryError::InvalidRequest);
                }
            }
            ExtendedInventoryAuth::None
            | ExtendedInventoryAuth::Bearer { .. }
            | ExtendedInventoryAuth::GoogleApiKey { .. } => {}
        }

        validate_extra_headers_non_secret(&spec.extra_headers)?;

        let tls = spec.tls.filter(|cfg| !cfg.is_empty());
        let max_response_u64 =
            u64::try_from(spec.max_response_bytes).map_err(|_| InventoryError::InvalidRequest)?;
        let digest = extended_inventory_request_digest(&ExtendedInventoryDigestInput {
            dialect: spec.dialect,
            endpoint: url.as_str(),
            placement: spec.placement,
            locality: spec.locality,
            profile_id: spec.profile.id.as_str(),
            profile_version: spec.profile.version,
            profile_digest: spec.profile.digest,
            auth: spec.auth.as_binding(),
            tls: tls.as_ref(),
            extra_headers: &spec.extra_headers,
            connect_timeout_ms: spec.connect_timeout_ms,
            timeout_ms: spec.timeout_ms,
            max_response_bytes: max_response_u64,
        })
        .map_err(|_| InventoryError::DigestUnavailable)?;

        Ok(Self {
            url,
            host,
            port,
            dialect: spec.dialect,
            placement: spec.placement,
            locality: spec.locality,
            model_policy: spec.model_policy,
            auth: spec.auth,
            tls,
            extra_headers: spec.extra_headers,
            connect_timeout_ms: spec.connect_timeout_ms,
            timeout_ms: spec.timeout_ms,
            max_response_bytes: spec.max_response_bytes,
            digest,
            fixture_tls_roots: ProbeTlsRoots::platform(),
        })
    }

    /// Attache les racines TLS de fixture du daemon (tests d'intégration locaux uniquement ;
    /// vide en production).
    #[must_use]
    pub fn with_fixture_tls_roots(mut self, roots: ProbeTlsRoots) -> Self {
        self.fixture_tls_roots = roots;
        self
    }

    /// Empreinte canonique `unleash.extended_inventory.v1` liée dans l'intention et la décision.
    #[must_use]
    pub const fn payload_digest(&self) -> Sha256Digest {
        self.digest
    }

    /// Ressource réseau que le courtier doit autoriser indépendamment.
    #[must_use]
    pub fn resource(&self) -> NormalizedResourceRef {
        NormalizedResourceRef::NetworkEndpoint {
            host: self.host.clone(),
            port: Some(self.port),
            is_private_or_loopback: self.host == "localhost"
                || self.host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()),
        }
    }

    /// Référence opaque de secret liée, si présente.
    #[must_use]
    pub const fn secret_ref(&self) -> Option<&SecretRef> {
        self.auth.secret_ref()
    }

    /// Dialecte d'inventaire figé.
    #[must_use]
    pub const fn dialect(&self) -> ExtendedInventoryDialect {
        self.dialect
    }
}

#[derive(Deserialize)]
struct StrictOpenAiModelsResponse {
    data: Vec<OpenAiListedModel>,
}

#[derive(Deserialize)]
struct StrictGeminiModelsResponse {
    models: Vec<GeminiListedModel>,
    #[serde(default, rename = "nextPageToken")]
    next_page_token: Option<String>,
}

fn is_clean_model_id(raw: &str) -> bool {
    !raw.trim().is_empty() && raw.len() <= MAX_MODEL_ID_BYTES && !raw.chars().any(char::is_control)
}

fn parse_extended_response(
    dialect: ExtendedInventoryDialect,
    body: &[u8],
) -> Result<OllamaInventory, InventoryError> {
    match dialect {
        ExtendedInventoryDialect::OpenAiModels => {
            let decoded: StrictOpenAiModelsResponse =
                serde_json::from_slice(body).map_err(|_| InventoryError::InvalidResponse)?;
            if decoded.data.iter().any(|m| !is_clean_model_id(&m.id)) {
                return Err(InventoryError::InvalidResponse);
            }
            Ok(OpenAiModelsInventory { data: decoded.data }.into_canonical_inventory())
        }
        ExtendedInventoryDialect::GoogleGeminiModels => {
            let decoded: StrictGeminiModelsResponse =
                serde_json::from_slice(body).map_err(|_| InventoryError::InvalidResponse)?;
            if decoded.models.iter().any(|m| !is_clean_model_id(&m.name)) {
                return Err(InventoryError::InvalidResponse);
            }
            Ok(GeminiModelsInventory {
                models: decoded.models,
                next_page_token: decoded.next_page_token,
            }
            .into_canonical_inventory())
        }
        _ => Err(InventoryError::InvalidRequest),
    }
}

struct ExtendedInventoryExecutor {
    request: FrozenExtendedInventoryRequest,
    action: ActionId,
    clock: Arc<dyn ClockPort>,
    consumed: AtomicBool,
    stage: Stage,
    observation_port: Option<Arc<dyn InventoryObservationPort>>,
}

impl ExtendedInventoryExecutor {
    fn live(&self, intent: &ActionIntent, decision: &AuthorizationDecision) -> bool {
        let now = self.clock.now_ms();
        now < intent.action_deadline && decision.expiry.is_none_or(|expiry| now < expiry)
    }

    fn bound(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
    ) -> bool {
        if validate_inventory_sovereignty(
            self.request.placement,
            self.request.locality,
            self.request.model_policy,
        )
        .is_err()
        {
            return false;
        }
        let secret_ok = match self.request.auth.secret_ref() {
            Some(expected_ref) => {
                intent.secret_refs.as_slice() == std::slice::from_ref(expected_ref)
                    && secrets.len() == 1
            }
            None => intent.secret_refs.is_empty() && secrets.is_empty(),
        };
        intent.action_id == self.action
            && decision.action_id == self.action
            && intent.verb == INVENTORY_VERB
            && intent.effects_class == EffectsClass::NetworkEgress
            && intent.payload_digest == self.request.digest
            && decision.payload_digest == self.request.digest
            && intent.scope_revision == decision.scope_revision
            && intent.policy_revision == decision.policy_revision
            && decision.executor == ExecutorKind::Unleash
            && intent.resource_refs.as_slice() == [self.request.resource()]
            && secret_ok
            && self.live(intent, decision)
    }

    fn remaining(
        &self,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
    ) -> Result<u64, InventoryError> {
        decision
            .expiry
            .map_or(intent.action_deadline, |expiry| {
                expiry.min(intent.action_deadline)
            })
            .as_i64()
            .checked_sub(self.clock.now_ms().as_i64())
            .and_then(|remaining| u64::try_from(remaining).ok())
            .filter(|remaining| *remaining > 0)
            .map(|remaining| remaining.min(self.request.timeout_ms))
            .ok_or(InventoryError::DeadlineExpired)
    }

    fn certificate_validation(&self) -> CertificateValidation {
        if self.request.url.scheme() != "https" {
            CertificateValidation::NotTls
        } else if self
            .request
            .tls
            .as_ref()
            .and_then(|cfg| cfg.ca_cert_file.as_ref())
            .is_some()
        {
            CertificateValidation::PrivateCaPinned
        } else {
            CertificateValidation::OfflineSystemRoots
        }
    }

    fn build_client(&self, remaining_ms: u64) -> Result<reqwest::Client, InventoryAttemptError> {
        let request_timeout_ms = remaining_ms.min(self.request.timeout_ms).max(1);
        let connect_timeout_ms = self
            .request
            .connect_timeout_ms
            .min(request_timeout_ms)
            .max(1);
        let security = ProviderTransportSecurity {
            placement: self.request.placement,
            tls: self.request.tls.clone(),
            connect_timeout: Duration::from_millis(connect_timeout_ms),
            request_timeout: Duration::from_millis(request_timeout_ms),
            extra_headers: self.request.extra_headers.clone(),
            allow_loopback_for_tests: cfg!(test) || self.request.fixture_tls_roots.is_pinned(),
        };
        build_provider_http_client_with_fixture_roots(
            &security,
            self.request.fixture_tls_roots.pinned_certs(),
        )
        .map_err(|_| InventoryAttemptError {
            public: InventoryError::Unavailable,
            no_effect_reason: Some("inventory_tls_client_build_failed"),
        })
    }

    fn attach_auth_header(
        &self,
        req: reqwest::RequestBuilder,
        secrets: &[ResolvedSecret],
    ) -> Result<reqwest::RequestBuilder, InventoryAttemptError> {
        let invalid = || InventoryAttemptError {
            public: InventoryError::InvalidRequest,
            no_effect_reason: Some("inventory_auth_header_invalid"),
        };
        match &self.request.auth {
            ExtendedInventoryAuth::None => Ok(req),
            ExtendedInventoryAuth::Bearer { .. } => {
                let secret = secrets.first().ok_or_else(invalid)?;
                if secret.expose_for_transport().is_empty() {
                    return Err(invalid());
                }
                let bearer = Zeroizing::new(format!("Bearer {}", secret.expose_for_transport()));
                let mut hv = HeaderValue::from_str(bearer.as_str()).map_err(|_| invalid())?;
                hv.set_sensitive(true);
                Ok(req.header(AUTHORIZATION, hv))
            }
            ExtendedInventoryAuth::GoogleApiKey { .. } => {
                let secret = secrets.first().ok_or_else(invalid)?;
                if secret.expose_for_transport().is_empty() {
                    return Err(invalid());
                }
                let mut hv =
                    HeaderValue::from_str(secret.expose_for_transport()).map_err(|_| invalid())?;
                hv.set_sensitive(true);
                Ok(req.header("x-goog-api-key", hv))
            }
            ExtendedInventoryAuth::CustomHeader { header_name, .. } => {
                let secret = secrets.first().ok_or_else(invalid)?;
                if secret.expose_for_transport().is_empty() {
                    return Err(invalid());
                }
                let name =
                    HeaderName::from_bytes(header_name.trim().as_bytes()).map_err(|_| invalid())?;
                let mut hv =
                    HeaderValue::from_str(secret.expose_for_transport()).map_err(|_| invalid())?;
                hv.set_sensitive(true);
                Ok(req.header(name, hv))
            }
        }
    }

    fn validate_response_head(
        &self,
        resp: &reqwest::Response,
    ) -> Result<(u16, std::net::SocketAddr), InventoryAttemptError> {
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(InventoryAttemptError {
                public: InventoryError::RedirectRejected,
                no_effect_reason: Some("inventory_redirect_rejected"),
            });
        }
        if (400..600).contains(&status) {
            return Err(InventoryAttemptError {
                public: InventoryError::InvalidResponse,
                no_effect_reason: Some("inventory_http_rejected"),
            });
        }
        if status != 200 {
            return Err(InventoryAttemptError {
                public: InventoryError::InvalidResponse,
                no_effect_reason: Some("inventory_unexpected_status"),
            });
        }
        if let Some(encoding) = resp.headers().get(CONTENT_ENCODING)
            && !encoding
                .to_str()
                .is_ok_and(|val| val.trim().eq_ignore_ascii_case("identity"))
        {
            return Err(InventoryAttemptError {
                public: InventoryError::InvalidResponse,
                no_effect_reason: Some("inventory_encoded_body_rejected"),
            });
        }
        let peer = resp
            .remote_addr()
            .ok_or_else(|| InventoryAttemptError::from(InventoryError::InvalidResponse))?;
        if peer.port() != self.request.port
            || is_forbidden_remote_ip(peer.ip())
            || (self.request.placement != PlacementClass::LocalLoopback
                && !(cfg!(test) || self.request.fixture_tls_roots.is_pinned())
                && is_loopback_ip(peer.ip()))
        {
            return Err(InventoryAttemptError {
                public: InventoryError::InvalidRequest,
                no_effect_reason: Some("inventory_peer_rejected"),
            });
        }
        if (self.request.locality == DataLocality::LocalOnly
            || self.request.placement == PlacementClass::LocalLoopback)
            && !is_loopback_ip(peer.ip())
        {
            return Err(InventoryAttemptError {
                public: InventoryError::InvalidRequest,
                no_effect_reason: Some("inventory_non_loopback_peer_rejected"),
            });
        }
        Ok((status, peer))
    }

    async fn read_bounded_body(
        &self,
        mut resp: reqwest::Response,
    ) -> Result<Vec<u8>, InventoryAttemptError> {
        let max_bytes = self.request.max_response_bytes;
        if resp
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
        {
            return Err(InventoryAttemptError {
                public: InventoryError::ResponseTooLarge,
                no_effect_reason: Some("inventory_response_too_large"),
            });
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| InventoryAttemptError::from(InventoryError::InvalidResponse))?
        {
            if body.len().saturating_add(chunk.len()) > max_bytes {
                return Err(InventoryAttemptError::from(
                    InventoryError::ResponseTooLarge,
                ));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    async fn observe(
        &self,
        dispatch: DispatchId,
        intent: &ActionIntent,
        decision: &AuthorizationDecision,
        secrets: &[ResolvedSecret],
        remaining_ms: u64,
        deadline: Instant,
    ) -> Result<ObservedInventory, InventoryAttemptError> {
        let client = self.build_client(remaining_ms)?;
        if !self.live(intent, decision) || Instant::now() >= deadline {
            return Err(InventoryAttemptError::from(InventoryError::DeadlineExpired));
        }

        let req = client
            .get(self.request.url.clone())
            .header(ACCEPT, "application/json")
            .header(ACCEPT_ENCODING, "identity");
        let req = self.attach_auth_header(req, secrets)?;

        let resp = req.send().await.map_err(|err| {
            if err.is_timeout() {
                InventoryAttemptError::from(InventoryError::DeadlineExpired)
            } else if err.is_connect() || err.is_builder() {
                InventoryAttemptError {
                    public: InventoryError::Unavailable,
                    no_effect_reason: Some("inventory_connect_refused"),
                }
            } else {
                InventoryAttemptError::from(InventoryError::Unavailable)
            }
        })?;

        let (status, peer) = self.validate_response_head(&resp)?;
        let body = self.read_bounded_body(resp).await?;

        let inventory = parse_extended_response(self.request.dialect, &body).map_err(|public| {
            InventoryAttemptError {
                public,
                no_effect_reason: Some("inventory_payload_invalid"),
            }
        })?;
        let inventory_digest = self.observation_digest(&inventory, MAX_INVENTORY_LIST_BYTES)?;
        let observation = InventoryObservation {
            schema_version: 1,
            action_id: self.action,
            dispatch_id: dispatch,
            request_digest: self.request.digest,
            peer,
            certificate_validation: self.certificate_validation(),
            revocation_checked: false,
            status_code: status,
            response_digest: Sha256Digest::from_bytes(&body),
            response_body_bytes: body.len(),
            inventory_digest,
            observed_at_ms: self.clock.now_ms(),
        };
        let digest = self.observation_digest(&observation, MAX_INVENTORY_FACT_BYTES)?;
        Ok(ObservedInventory {
            inventory,
            observation,
            digest,
        })
    }

    fn observation_digest<T: serde::Serialize>(
        &self,
        value: &T,
        maximum: usize,
    ) -> Result<Sha256Digest, InventoryError> {
        let bytes = canonicalize_to_vec(value).map_err(|_| InventoryError::DigestUnavailable)?;
        if self.observation_port.is_some() && bytes.len() > maximum {
            return Err(InventoryError::ResponseTooLarge);
        }
        Ok(Sha256Digest::from_bytes(&bytes))
    }
}

impl ActionExecutorPort for ExtendedInventoryExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            if !self.bound(intent, decision, secrets) {
                return Err(ActionExecutionFailure::ConfirmedFailureNoEffect {
                    dispatch_id,
                    reason: "inventory_binding_rejected".to_owned(),
                });
            }
            let unknown = || ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: "inventory_transport_outcome_unknown".to_owned(),
            };
            if self.consumed.swap(true, Ordering::SeqCst) {
                return Err(unknown());
            }
            let remaining = self.remaining(intent, decision).map_err(|_| unknown())?;
            let deadline = Instant::now() + Duration::from_millis(remaining);
            let observed = tokio::time::timeout_at(deadline, async {
                let observed = self
                    .observe(dispatch_id, intent, decision, secrets, remaining, deadline)
                    .await?;
                if let Some(port) = &self.observation_port {
                    if !self.live(intent, decision) || Instant::now() >= deadline {
                        return Err(InventoryAttemptError::from(InventoryError::DeadlineExpired));
                    }
                    port.persist(&observed.observation, &observed.inventory)
                        .await
                        .map_err(|_| {
                            InventoryAttemptError::from(InventoryError::ObservationUnavailable)
                        })?;
                }
                Ok(observed)
            })
            .await
            .unwrap_or_else(|_| Err(InventoryAttemptError::from(InventoryError::DeadlineExpired)));
            let observed = if self.live(intent, decision) && Instant::now() < deadline {
                observed
            } else {
                Err(InventoryAttemptError::from(InventoryError::DeadlineExpired))
            };
            let mut stage = self.stage.lock().map_err(|_| unknown())?;
            match observed {
                Ok(observed) => {
                    let result = ActionExecutionResult {
                        dispatch_id,
                        provider_request_id: None,
                        output_digest: observed.digest,
                        observed_at_ms: observed.observation.observed_at_ms,
                    };
                    *stage = Some(Ok(observed));
                    Ok(result)
                }
                Err(attempt) => {
                    *stage = Some(Err(attempt.public));
                    if let Some(reason) = attempt.no_effect_reason {
                        Err(ActionExecutionFailure::ConfirmedFailureNoEffect {
                            dispatch_id,
                            reason: reason.to_owned(),
                        })
                    } else {
                        Err(unknown())
                    }
                }
            }
        })
    }
}

async fn execute_extended_inner(
    request: FrozenExtendedInventoryRequest,
    dispatch: BrokerDispatch<'_>,
    observation_port: Option<Arc<dyn InventoryObservationPort>>,
) -> Result<InventoryExecution, InventoryError> {
    let expects_secret = request.auth.secret_ref().is_some();
    if dispatch.broker.action_has_secret_refs(dispatch.action) != Some(expects_secret)
        || !dispatch
            .broker
            .action_audit(dispatch.action)
            .is_some_and(|audit| {
                audit.payload_digest == request.digest
                    && audit.decision_ref.as_ref() == Some(dispatch.decision)
            })
    {
        return Err(InventoryError::InvalidRequest);
    }
    let stage = Arc::new(Mutex::new(None));
    let executor = ExtendedInventoryExecutor {
        request,
        action: dispatch.action,
        clock: dispatch.clock,
        consumed: AtomicBool::new(false),
        stage: Arc::clone(&stage),
        observation_port,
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
    let broker_state = dispatch
        .broker
        .action_state(dispatch.action)
        .ok_or(InventoryError::Unavailable)?;
    let result = stage
        .lock()
        .map_err(|_| InventoryError::Unavailable)?
        .take();
    match result {
        Some(Ok(observed))
            if broker_state == ActionState::ObservedSuccess
                && receipt.as_ref().is_ok_and(|receipt| {
                    receipt.state == ActionState::ObservedSuccess
                        && receipt.action_id == observed.observation.action_id
                        && receipt.dispatch_id == observed.observation.dispatch_id
                        && receipt.output_digest == Some(observed.digest)
                }) =>
        {
            Ok(InventoryExecution {
                receipt,
                state: broker_state,
                outcome: InventoryOutcome::Listed(observed.inventory),
                observation: Some(observed.observation),
            })
        }
        other => {
            let error = match other {
                Some(Err(error)) => error,
                _ => InventoryError::Unavailable,
            };
            Ok(InventoryExecution {
                receipt,
                state: broker_state,
                outcome: InventoryOutcome::Failed(error),
                observation: None,
            })
        }
    }
}

/// Exécute une sonde d'inventaire passif étendu via le courtier d'actions autorisé (`F-FUNC-04a`).
///
/// # Errors
/// Refuse toute action divergente ou liaison de secret incohérente avant toute I/O réseau.
///
/// # Cancellation
/// Une annulation après dispatch engagé laisse l'issue à réconcilier par le propriétaire.
pub async fn execute_extended_inventory(
    request: FrozenExtendedInventoryRequest,
    dispatch: BrokerDispatch<'_>,
) -> Result<InventoryExecution, InventoryError> {
    execute_extended_inner(request, dispatch, None).await
}

/// Exécute une sonde d'inventaire passif étendu et attend l'adoption atomique des deux objets
/// natifs (`InventoryObservation` + `OllamaInventory`) avant de valider le reçu courtier.
///
/// # Errors
/// Refuse toute action divergente ou liaison de secret incohérente avant toute I/O réseau.
///
/// # Cancellation
/// Une annulation après dispatch engagé laisse l'issue à réconcilier par le propriétaire.
pub async fn execute_extended_inventory_with_observation(
    request: FrozenExtendedInventoryRequest,
    dispatch: BrokerDispatch<'_>,
    observation_port: Arc<dyn InventoryObservationPort>,
) -> Result<InventoryExecution, InventoryError> {
    execute_extended_inner(request, dispatch, Some(observation_port)).await
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines
)]
mod tests {
    use super::*;
    use crate::transport_tests::{BrokerFixture, TlsFixture};
    use secrecy::SecretString;
    use std::collections::BTreeSet;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use unleash_action_broker::{
        ActionProvenance, ActionSubject, AuthorityLayer, AuthorizationOutcome, IsolationMode,
        IsolationRequirements, ScopeKind, SecretStore, compute_effective_authority,
    };
    use unleash_domain::{ActorId, ReconcileStrategy, Revision, TimestampMs};

    fn sample_profile() -> ProfileRef {
        ProfileRef::new(
            "00000000-0000-0000-0000-00000000f04a",
            1,
            Sha256Digest::from_bytes(b"extended-inventory-profile"),
        )
        .unwrap()
    }

    async fn spawn_https_once(
        fixture: &TlsFixture,
        response: String,
    ) -> (
        u16,
        tokio::sync::oneshot::Receiver<String>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let acceptor = TlsAcceptor::from(Arc::clone(&fixture.server));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut tls) = acceptor.accept(tcp).await else {
                return;
            };
            let mut req_bytes = Vec::new();
            let mut buf = [0_u8; 4096];
            loop {
                match tls.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&buf[..n]);
                        if req_bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&req_bytes).into_owned());
            let _ = tls.write_all(response.as_bytes()).await;
            let _ = tls.shutdown().await;
        });
        (port, rx, handle)
    }

    async fn spawn_http_once(
        response: String,
    ) -> (
        SocketAddr,
        tokio::sync::oneshot::Receiver<String>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let Ok((mut tcp, _)) = listener.accept().await else {
                return;
            };
            let mut req_bytes = Vec::new();
            let mut buf = [0_u8; 4096];
            loop {
                match tcp.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&buf[..n]);
                        if req_bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&req_bytes).into_owned());
            let _ = tcp.write_all(response.as_bytes()).await;
            let _ = tcp.shutdown().await;
        });
        (addr, rx, handle)
    }

    async fn run_brokered(
        request: FrozenExtendedInventoryRequest,
        secret_value: Option<(&SecretRef, &str)>,
    ) -> InventoryExecution {
        let env = BrokerFixture::new().unwrap();
        if let Some((sref, val)) = secret_value {
            env.secrets
                .store(sref, SecretString::from(val.to_owned()))
                .unwrap();
        }
        let allowed_secrets: BTreeSet<String> = request
            .secret_ref()
            .into_iter()
            .map(|s| s.as_opaque_str().to_owned())
            .collect();
        let authority = compute_effective_authority(
            None,
            Revision::INITIAL,
            Revision::new(1),
            &[AuthorityLayer {
                layer_name: "f04a_test".into(),
                allowed_effects: Some(BTreeSet::from([EffectsClass::NetworkEgress])),
                denied_effects: BTreeSet::new(),
                allowed_verbs: Some(BTreeSet::from([INVENTORY_VERB.into()])),
                denied_verbs: BTreeSet::new(),
                allowed_roots: Some(vec![]),
                allowed_network_hosts: Some(BTreeSet::from([request.host.clone()])),
                allowed_secret_refs: Some(allowed_secrets),
                model_policy: request.model_policy,
                data_locality: request.locality,
                isolation_mode: IsolationMode::Standard,
                require_action_isolation: false,
                max_scope_kind: ScopeKind::Global,
                allow_delegation: false,
                allow_cross_repository: false,
            }],
        );
        let action_id = ActionId::from_u128(0x00f0_4aa1);
        let now_ms = env.clock.now_ms().as_i64();
        let intent = ActionIntent {
            action_id,
            subject: ActionSubject::new_control_plane(
                ActorId::new("user:f04a").unwrap(),
                "receipt:f04a".into(),
            )
            .unwrap(),
            project_id: None,
            verb: INVENTORY_VERB.into(),
            resource_refs: vec![request.resource()],
            payload_digest: request.payload_digest(),
            reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
            effects_class: EffectsClass::NetworkEgress,
            scope_revision: Revision::new(1),
            policy_revision: Revision::INITIAL,
            lineage_fence: env.fence,
            action_deadline: TimestampMs::new(now_ms + 30_000),
            isolation_requirements: IsolationRequirements::from_authority(&authority),
            secret_refs: request.secret_ref().cloned().into_iter().collect(),
            provenance: ActionProvenance::EngineInternal,
        };
        let AuthorizationOutcome::Authorized(decision) = env
            .broker
            .authorize_action(intent, &authority)
            .await
            .unwrap()
        else {
            panic!("authorization expected");
        };
        let dispatch = BrokerDispatch {
            broker: &env.broker,
            action: action_id,
            decision: &decision.decision_ref,
            fence: env.fence,
            authority: &authority,
            clock: env.clock,
            secrets: &env.secrets,
        };
        execute_extended_inventory(request, dispatch).await.unwrap()
    }

    #[test]
    fn t_f_func_04a_sovereignty_refuses_model_policy_forbidden_and_local_only_cloud() {
        for (placement, locality, dialect, endpoint, auth) in [
            (
                PlacementClass::LocalLoopback,
                DataLocality::LocalOnly,
                ExtendedInventoryDialect::OpenAiModels,
                "http://127.0.0.1:1234/v1/models",
                ExtendedInventoryAuth::None,
            ),
            (
                PlacementClass::SelfHostedPrivate,
                DataLocality::ApprovedRemote,
                ExtendedInventoryDialect::OpenAiModels,
                "https://llm.corp.internal/v1/models",
                ExtendedInventoryAuth::None,
            ),
            (
                PlacementClass::ExternalCloud,
                DataLocality::ApprovedRemote,
                ExtendedInventoryDialect::GoogleGeminiModels,
                "https://generativelanguage.googleapis.com/v1beta/models",
                ExtendedInventoryAuth::GoogleApiKey {
                    secret_ref: SecretRef::new("secret:gemini").unwrap(),
                },
            ),
        ] {
            assert_eq!(
                validate_inventory_sovereignty(placement, locality, ModelPolicy::Forbidden),
                Err(SovereigntyError::ModelPolicyForbidden)
            );
            assert!(matches!(
                FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
                    endpoint: endpoint.to_owned(),
                    dialect,
                    placement,
                    locality,
                    model_policy: ModelPolicy::Forbidden,
                    profile: sample_profile(),
                    auth,
                    tls: None,
                    extra_headers: BTreeMap::new(),
                    connect_timeout_ms: 500,
                    timeout_ms: 2000,
                    max_response_bytes: 65_536,
                }),
                Err(InventoryError::InvalidRequest)
            ));
        }

        assert!(matches!(
            validate_inventory_sovereignty(
                PlacementClass::ExternalCloud,
                DataLocality::LocalOnly,
                ModelPolicy::AllowedBounded,
            ),
            Err(SovereigntyError::ForbiddenPlacementFallback { .. })
        ));
        assert!(matches!(
            FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
                endpoint: "https://openrouter.ai/api/v1/models".to_owned(),
                dialect: ExtendedInventoryDialect::OpenAiModels,
                placement: PlacementClass::LocalLoopback,
                locality: DataLocality::LocalOnly,
                model_policy: ModelPolicy::AllowedBounded,
                profile: sample_profile(),
                auth: ExtendedInventoryAuth::None,
                tls: None,
                extra_headers: BTreeMap::new(),
                connect_timeout_ms: 500,
                timeout_ms: 2000,
                max_response_bytes: 65_536,
            }),
            Err(InventoryError::InvalidRequest)
        ));

        // ExternalCloud sans auth (None) -> fail-closed.
        assert!(matches!(
            FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
                endpoint: "https://openrouter.ai/api/v1/models".to_owned(),
                dialect: ExtendedInventoryDialect::OpenAiModels,
                placement: PlacementClass::ExternalCloud,
                locality: DataLocality::ApprovedRemote,
                model_policy: ModelPolicy::AllowedBounded,
                profile: sample_profile(),
                auth: ExtendedInventoryAuth::None,
                tls: None,
                extra_headers: BTreeMap::new(),
                connect_timeout_ms: 500,
                timeout_ms: 2000,
                max_response_bytes: 65_536,
            }),
            Err(InventoryError::InvalidRequest)
        ));

        // Gemini avec ?key= dans l'URL, HTTP clair ou IMDS -> fail-closed (`INV-052`).
        for bad_gemini in [
            "https://generativelanguage.googleapis.com/v1beta/models?key=AIzaFake",
            "http://127.0.0.1:8443/v1beta/models",
            "https://169.254.169.254/v1beta/models",
        ] {
            assert!(matches!(
                FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
                    endpoint: bad_gemini.to_owned(),
                    dialect: ExtendedInventoryDialect::GoogleGeminiModels,
                    placement: PlacementClass::ExternalCloud,
                    locality: DataLocality::ApprovedRemote,
                    model_policy: ModelPolicy::AllowedBounded,
                    profile: sample_profile(),
                    auth: ExtendedInventoryAuth::GoogleApiKey {
                        secret_ref: SecretRef::new("secret:gemini").unwrap(),
                    },
                    tls: None,
                    extra_headers: BTreeMap::new(),
                    connect_timeout_ms: 500,
                    timeout_ms: 2000,
                    max_response_bytes: 65_536,
                }),
                Err(InventoryError::InvalidRequest)
            ));
        }
    }

    #[tokio::test]
    async fn t_f_func_04a_local_openai_compat_inventory_lists_models() {
        let body = r#"{"object":"list","data":[{"id":"qwen2.5-coder-7b","owned_by":"lmstudio"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (addr, req_rx, server) = spawn_http_once(response).await;
        let request = FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
            endpoint: format!("http://{addr}/v1/models"),
            dialect: ExtendedInventoryDialect::OpenAiModels,
            placement: PlacementClass::LocalLoopback,
            locality: DataLocality::LocalOnly,
            model_policy: ModelPolicy::AllowedBounded,
            profile: sample_profile(),
            auth: ExtendedInventoryAuth::None,
            tls: None,
            extra_headers: BTreeMap::new(),
            connect_timeout_ms: 1000,
            timeout_ms: 3000,
            max_response_bytes: 65_536,
        })
        .unwrap();

        let exec = run_brokered(request, None).await;
        server.await.unwrap();
        let raw_req = req_rx.await.unwrap();
        assert!(raw_req.starts_with("GET /v1/models HTTP/1.1\r\n"));
        assert!(!raw_req.to_ascii_lowercase().contains("authorization:"));
        match exec.outcome {
            InventoryOutcome::Listed(inv) => {
                assert_eq!(inv.models.len(), 1);
                assert_eq!(inv.models[0].name, "qwen2.5-coder-7b");
                assert_eq!(
                    inv.models[0]
                        .details
                        .as_ref()
                        .and_then(|d| d.family.as_deref()),
                    Some("lmstudio")
                );
            }
            other @ InventoryOutcome::Failed(_) => panic!("expected Listed, got {other:?}"),
        }
        assert_eq!(exec.state, ActionState::ObservedSuccess);
    }

    #[tokio::test]
    async fn t_f_func_04a_openrouter_prefixed_route_bearer_and_extra_headers() {
        let fixture = TlsFixture::new().unwrap();
        let body = r#"{"data":[{"id":"anthropic/claude-sonnet-4","owned_by":"openrouter"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (port, req_rx, server) = spawn_https_once(&fixture, response).await;
        let sref = SecretRef::new("secret:openrouter-inv").unwrap();
        let mut extra = BTreeMap::new();
        extra.insert(
            "HTTP-Referer".to_owned(),
            "https://unleash.local".to_owned(),
        );
        extra.insert("X-Title".to_owned(), "OVPT Unleash".to_owned());

        let request = FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
            endpoint: format!("https://localhost:{port}/api/v1/models"),
            dialect: ExtendedInventoryDialect::OpenAiModels,
            placement: PlacementClass::ExternalCloud,
            locality: DataLocality::ApprovedRemote,
            model_policy: ModelPolicy::AllowedBounded,
            profile: sample_profile(),
            auth: ExtendedInventoryAuth::Bearer {
                secret_ref: sref.clone(),
            },
            tls: None,
            extra_headers: extra,
            connect_timeout_ms: 1000,
            timeout_ms: 3000,
            max_response_bytes: 65_536,
        })
        .unwrap()
        .with_fixture_tls_roots(
            ProbeTlsRoots::pinned(std::slice::from_ref(&fixture.ca_der)).unwrap(),
        );

        let exec = run_brokered(request, Some((&sref, "sk-or-fixture-token"))).await;
        server.await.unwrap();
        let raw_req = req_rx.await.unwrap();
        assert!(raw_req.starts_with("GET /api/v1/models HTTP/1.1\r\n"));
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-or-fixture-token")
        );
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("http-referer: https://unleash.local")
        );
        match exec.outcome {
            InventoryOutcome::Listed(inv) => {
                assert_eq!(inv.models.len(), 1);
                assert_eq!(inv.models[0].name, "anthropic/claude-sonnet-4");
            }
            other @ InventoryOutcome::Failed(_) => panic!("expected Listed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn t_f_func_04a_self_hosted_private_ca_pem_and_custom_header() {
        let fixture = TlsFixture::new().unwrap();
        let other_ca = TlsFixture::new().unwrap();

        let body = r#"{"data":[{"id":"mistral-small-24b","owned_by":"vllm-corp"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (port, req_rx, server) = spawn_https_once(&fixture, response.clone()).await;
        let sref = SecretRef::new("secret:vllm-custom").unwrap();
        let request = FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
            endpoint: format!("https://localhost:{port}/openai/v1/models"),
            dialect: ExtendedInventoryDialect::OpenAiModels,
            placement: PlacementClass::SelfHostedPrivate,
            locality: DataLocality::ApprovedRemote,
            model_policy: ModelPolicy::AllowedBounded,
            profile: sample_profile(),
            auth: ExtendedInventoryAuth::CustomHeader {
                header_name: "x-corp-api-key".to_owned(),
                secret_ref: sref.clone(),
            },
            tls: Some(ProviderTlsConfig {
                ca_cert_file: Some(fixture.ca_pem_path.display().to_string()),
                client_cert_file: None,
                client_key_file: None,
            }),
            extra_headers: BTreeMap::new(),
            connect_timeout_ms: 1000,
            timeout_ms: 3000,
            max_response_bytes: 65_536,
        })
        .unwrap();

        let exec = run_brokered(request, Some((&sref, "corp-key-xyz"))).await;
        server.await.unwrap();
        let raw_req = req_rx.await.unwrap();
        assert!(raw_req.starts_with("GET /openai/v1/models HTTP/1.1\r\n"));
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("x-corp-api-key: corp-key-xyz")
        );
        assert!(!raw_req.to_ascii_lowercase().contains("authorization:"));
        match exec.outcome {
            InventoryOutcome::Listed(inv) => {
                assert_eq!(inv.models.len(), 1);
                assert_eq!(inv.models[0].name, "mistral-small-24b");
            }
            other @ InventoryOutcome::Failed(_) => panic!("expected Listed, got {other:?}"),
        }
        assert_eq!(
            exec.observation.unwrap().certificate_validation,
            CertificateValidation::PrivateCaPinned
        );

        // Wrong CA PEM MUST fail TLS handshake fail-closed!
        let (port2, _rx2, server2) = spawn_https_once(&fixture, response).await;
        let bad_request = FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
            endpoint: format!("https://localhost:{port2}/openai/v1/models"),
            dialect: ExtendedInventoryDialect::OpenAiModels,
            placement: PlacementClass::SelfHostedPrivate,
            locality: DataLocality::ApprovedRemote,
            model_policy: ModelPolicy::AllowedBounded,
            profile: sample_profile(),
            auth: ExtendedInventoryAuth::None,
            tls: Some(ProviderTlsConfig {
                ca_cert_file: Some(other_ca.ca_pem_path.display().to_string()),
                client_cert_file: None,
                client_key_file: None,
            }),
            extra_headers: BTreeMap::new(),
            connect_timeout_ms: 1000,
            timeout_ms: 3000,
            max_response_bytes: 65_536,
        })
        .unwrap();
        let bad_exec = run_brokered(bad_request, None).await;
        server2.abort();
        assert!(matches!(bad_exec.outcome, InventoryOutcome::Failed(_)));
        assert_eq!(bad_exec.state, ActionState::ObservedFailure);
    }

    #[tokio::test]
    async fn t_f_func_04a_native_gemini_inventory_uses_x_goog_api_key_header_never_query() {
        let fixture = TlsFixture::new().unwrap();
        let body = r#"{"models":[{"name":"models/gemini-2.5-flash","displayName":"Gemini 2.5 Flash","version":"001","supportedGenerationMethods":["generateContent","streamGenerateContent"]}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (port, req_rx, server) = spawn_https_once(&fixture, response).await;
        let sref = SecretRef::new("secret:gemini-key").unwrap();
        let request = FrozenExtendedInventoryRequest::new(ExtendedInventorySpec {
            endpoint: format!("https://localhost:{port}/v1beta/models"),
            dialect: ExtendedInventoryDialect::GoogleGeminiModels,
            placement: PlacementClass::ExternalCloud,
            locality: DataLocality::ApprovedRemote,
            model_policy: ModelPolicy::AllowedBounded,
            profile: sample_profile(),
            auth: ExtendedInventoryAuth::GoogleApiKey {
                secret_ref: sref.clone(),
            },
            tls: None,
            extra_headers: BTreeMap::new(),
            connect_timeout_ms: 1000,
            timeout_ms: 3000,
            max_response_bytes: 65_536,
        })
        .unwrap()
        .with_fixture_tls_roots(
            ProbeTlsRoots::pinned(std::slice::from_ref(&fixture.ca_der)).unwrap(),
        );

        let exec = run_brokered(request, Some((&sref, "AIzaFixtureTestKey123"))).await;
        server.await.unwrap();
        let raw_req = req_rx.await.unwrap();
        assert!(
            raw_req.starts_with("GET /v1beta/models HTTP/1.1\r\n"),
            "Gemini doit interroger /v1beta/models sans ?key= : {raw_req}"
        );
        assert!(
            !raw_req.contains("?key=") && !raw_req.contains("?api_key="),
            "aucun secret dans l'URL Gemini : {raw_req}"
        );
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("x-goog-api-key: aizafixturetestkey123"),
            "en-tête x-goog-api-key requis : {raw_req}"
        );
        match exec.outcome {
            InventoryOutcome::Listed(inv) => {
                assert_eq!(inv.models.len(), 1);
                assert_eq!(inv.models[0].name, "gemini-2.5-flash");
                assert_eq!(
                    inv.models[0].model.as_deref(),
                    Some("models/gemini-2.5-flash")
                );
            }
            other @ InventoryOutcome::Failed(_) => panic!("expected Listed, got {other:?}"),
        }
        assert_eq!(exec.state, ActionState::ObservedSuccess);
    }
}

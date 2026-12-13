// SPDX-License-Identifier: Apache-2.0
//! Implémentation HTTP/HTTPS strictement fail-closed du port [`GuardPort`] (`F017`, `ADR-10`).

use core::fmt;
use std::collections::{BTreeSet, VecDeque};
use std::str::FromStr as _;
use std::sync::{Arc, Mutex, PoisonError};

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use secrecy::ExposeSecret as _;
use sha2::{Digest, Sha256};
use unleash_action_broker::{
    BoxFuture, ExecutorKind, GUARD_PORT_PROTOCOL_VERSION, GuardApprovalCorrelation,
    GuardAuditReference, GuardCapabilities, GuardConstraint, GuardDecisionRef,
    GuardEvaluateRequest as BrokerGuardEvaluateRequest, GuardEvaluationResponse, GuardHealthReport,
    GuardHealthStatus, GuardMappingProfile, GuardPort, GuardPortError, GuardRemotePolicySummary,
    GuardRevocationReceipt, GuardSubjectActionRequest, NONE_ACCEPTED_PROFILE_ID,
    NegotiateCapabilitiesRequest, SystemClockAndTimer,
};
use unleash_domain::{
    ActionId, ApprovalScopeId, ClockPort, IdGeneratorPort, ProjectId, Revision, Sha256Digest,
    TimestampMs,
};
use unleash_platform::logging;
use url::Url;
use zeroize::Zeroizing;

use crate::config::{
    APPROVAL_V1_PROFILE_ID, CONTRACT_VERSION_V1_1, DEFAULT_CONTRACT_VERSION, GuardAdapterConfig,
};
use crate::error::GuardAdapterError;
use crate::wire::{
    GuardEvaluateRequest as WireEvaluateRequest, GuardEvaluateRequestV1_1, GuardEvaluateResponse,
    GuardEvaluateResponseV1_1, GuardHealthResponse, GuardHealthResponseV1_1, MAX_SAFE_JSON_INTEGER,
    MAX_WIRE_CONSTRAINTS, MAX_WIRE_STR_LEN, WireAuditReferenceResponse, WireCapabilitiesResponse,
    WireGuardDecision, WireGuardErrorResponse, WireHealthStatus, WirePolicySummaryResponse,
    WireRevocationRequest, WireRevocationResponse, check_no_sensitive_text, sanitize_attributes,
};

const HEADER_CONTRACT_VERSION: &str = "x-unleash-guard-contract";
const HEADER_MAPPING_PROFILE: &str = "x-unleash-guard-mapping-profile";
const HEADER_REQUEST_ID: &str = "x-unleash-request-id";
const HEADER_TIMEOUT_MS: &str = "x-unleash-timeout-ms";
const HEADER_GUARD_KEY_ID: &str = "x-unleash-guard-key-id";
const APPROVAL_V1_CONSTRAINT_KIND: &str = "unleash.approval_v1.request";
const MAX_OBSERVED_LEN: usize = 128;
const MAX_AUDIT_REF_LEN: usize = 517;
const MAX_CACHED_AUDIT_REFS: usize = 256;
const DEFAULT_REVOCATION_ACTOR_ID: &str = "unleash-action-broker";

/// Adaptateur HTTP/HTTPS versionné et strictement fail-closed implémentant [`GuardPort`].
///
/// - Ne suit aucune redirection (`Redirect::none()`), n'utilise aucun proxy (`.no_proxy()`),
///   n'effectue aucun retry automatique (`.retry(never())`).
/// - Valide avant tout envoi réseau l'endpoint, le schéma, l'absence de secrets ou marqueurs
///   sensibles, et vérifie au retour le statut HTTP exact (`200`), `Content-Type` JSON obligatoire,
///   la taille bornée en streaming, la syntaxe JSON sans clés dupliquées ni champs inconnus,
///   la signature HMAC-SHA256 canonique RFC 8785 (avant interprétation des champs lorsque la clé
///   est configurée), `schema_version`, `request_id`, bornes textuelles et `expires_at_ms`.
pub struct HttpGuardAdapter {
    config: GuardAdapterConfig,
    client: reqwest::Client,
    clock: Arc<dyn ClockPort>,
    id_generator: Option<Arc<dyn IdGeneratorPort>>,
    cached_capabilities: Mutex<Option<GuardCapabilities>>,
    active_eval_contract: Mutex<String>,
    latest_eval_audit_refs: Mutex<VecDeque<(String, String)>>,
    latest_approval_correlations: Mutex<VecDeque<(String, GuardApprovalCorrelation)>>,
    latest_approval_expiries: Mutex<VecDeque<(String, TimestampMs)>>,
}

impl fmt::Debug for HttpGuardAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpGuardAdapter")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl HttpGuardAdapter {
    /// Construit l'adaptateur après validation stricte de `config` et du client TLS `rustls`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si la configuration ou la construction HTTP/TLS échoue.
    pub fn new(config: GuardAdapterConfig) -> Result<Self, GuardAdapterError> {
        let client = config.build_http_client()?;
        let initial_contract = config.contract_version().to_owned();
        Ok(Self {
            config,
            client,
            clock: Arc::new(SystemClockAndTimer::new()),
            id_generator: None,
            cached_capabilities: Mutex::new(None),
            active_eval_contract: Mutex::new(initial_contract),
            latest_eval_audit_refs: Mutex::new(VecDeque::new()),
            latest_approval_correlations: Mutex::new(VecDeque::new()),
            latest_approval_expiries: Mutex::new(VecDeque::new()),
        })
    }

    /// Retourne la version de contrat wire effectivement active pour `POST /v1/evaluate`.
    #[must_use]
    pub fn active_eval_contract_version(&self) -> String {
        self.active_eval_contract
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_active_eval_contract(&self, contract: &str) {
        let mut guard = self
            .active_eval_contract
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        contract.clone_into(&mut guard);
    }

    /// Retourne le dernier `audit_ref` observé en `v1.1` pour `evaluation_id`, si présent en cache borné.
    #[must_use]
    pub fn latest_audit_ref_for_evaluation(&self, evaluation_id: &str) -> Option<String> {
        self.latest_eval_audit_refs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(id, _)| id == evaluation_id)
            .map(|(_, audit_ref)| audit_ref.clone())
    }

    fn record_eval_audit_ref(&self, evaluation_id: String, audit_ref: String) {
        let mut guard = self
            .latest_eval_audit_refs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.retain(|(id, _)| id != &evaluation_id);
        if guard.len() >= MAX_CACHED_AUDIT_REFS {
            guard.pop_front();
        }
        guard.push_back((evaluation_id, audit_ref));
    }

    /// Retourne la corrélation `approval_v1` (`unleash.approval_v1.request`) observée en Phase 1
    /// pour `evaluation_id`, si présente dans le cache borné.
    #[must_use]
    pub fn lookup_approval_correlation(
        &self,
        evaluation_id: &str,
    ) -> Option<GuardApprovalCorrelation> {
        self.latest_approval_correlations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(id, _)| id == evaluation_id)
            .map(|(_, corr)| corr.clone())
    }

    fn record_approval_correlation(
        &self,
        evaluation_id: String,
        correlation: GuardApprovalCorrelation,
    ) {
        let mut guard = self
            .latest_approval_correlations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.retain(|(id, _)| id != &evaluation_id);
        if guard.len() >= MAX_CACHED_AUDIT_REFS {
            guard.pop_front();
        }
        guard.push_back((evaluation_id, correlation));
    }

    /// Retourne l'échéance `expires_at_ms` observée en Phase 1 pour `evaluation_id`, si présente.
    #[must_use]
    pub fn lookup_approval_expiry(&self, evaluation_id: &str) -> Option<TimestampMs> {
        self.latest_approval_expiries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(id, _)| id == evaluation_id)
            .map(|(_, exp)| *exp)
    }

    fn record_approval_expiry(&self, evaluation_id: String, expires_at_ms: TimestampMs) {
        let mut guard = self
            .latest_approval_expiries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.retain(|(id, _)| id != &evaluation_id);
        if guard.len() >= MAX_CACHED_AUDIT_REFS {
            guard.pop_front();
        }
        guard.push_back((evaluation_id, expires_at_ms));
    }

    fn apply_mapping_profile_header(
        &self,
        req_builder: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        let profile_id = self.config.mapping_profile().profile_id();
        if matches!(
            profile_id,
            NONE_ACCEPTED_PROFILE_ID | APPROVAL_V1_PROFILE_ID
        ) {
            req_builder.header(HEADER_MAPPING_PROFILE, profile_id)
        } else {
            req_builder
        }
    }

    /// Retourne les dernières capacités négociées et mises en cache par [`GuardPort::negotiate_capabilities`].
    #[must_use]
    pub fn cached_capabilities(&self) -> Option<GuardCapabilities> {
        self.cached_capabilities
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn store_cached_capabilities(&self, caps: GuardCapabilities) {
        *self
            .cached_capabilities
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(caps);
    }

    fn ensure_cached_capability(
        &self,
        capability: &str,
        predicate: impl FnOnce(&GuardCapabilities) -> bool,
    ) -> Result<(), GuardPortError> {
        if let Some(caps) = self.cached_capabilities()
            && !predicate(&caps)
        {
            return Err(GuardPortError::UnsupportedCapability {
                capability: capability.to_owned(),
                protocol_version: Some(caps.protocol_version),
            });
        }
        Ok(())
    }

    /// Injecte une horloge personnalisée (tests déterministes).
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn ClockPort>) -> Self {
        self.clock = clock;
        self
    }

    /// Injecte un générateur d'identifiants personnalisé (tests déterministes).
    #[must_use]
    pub fn with_id_generator(mut self, ids: Arc<dyn IdGeneratorPort>) -> Self {
        self.id_generator = Some(ids);
        self
    }

    /// Accès lecture à la configuration validée.
    #[must_use]
    pub const fn config(&self) -> &GuardAdapterConfig {
        &self.config
    }

    /// Évalue une requête wire canonique auprès de `POST /v1/evaluate` sans retry silencieux.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si la requête contient un secret, si l'appel échoue/expire,
    /// si le statut HTTP diffère de `200`, si le corps dépasse `max_response_bytes`, si la
    /// signature HMAC échoue, si le JSON/version/`request_id` est invalide ou si l'`Allow` est expiré.
    ///
    /// # Sûreté à l'annulation
    /// L'annulation abandonne la requête HTTP en cours sans déclencher de retry.
    pub async fn evaluate_wire(
        &self,
        request: &WireEvaluateRequest,
    ) -> Result<GuardEvaluateResponse, GuardAdapterError> {
        if request.schema_version != self.config.contract_version() {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("schema_version de requête différent du contrat configuré"),
            });
        }
        request.validate()?;
        self.ensure_request_contains_no_adapter_secret(request)?;

        let body_json = serde_json::to_string(request).map_err(|e| {
            GuardAdapterError::CanonicalizationFailed {
                detail: e.to_string(),
            }
        })?;
        self.ensure_no_adapter_secret(&body_json)?;

        let url = self.endpoint_url("evaluate")?;
        let req_builder = self.apply_mapping_profile_header(
            self.client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .body(body_json),
        );

        tracing::debug!(
            action_id = %request.action_id,
            request_id = %request.request_id,
            schema_version = %request.schema_version,
            "évaluation AI-Guard HTTP sortante"
        );

        let (text, hmac_key_id) = self
            .send_and_read_bounded(req_builder, &request.request_id)
            .await?;

        let parsed = GuardEvaluateResponse::parse_strict(&text)?;

        // E4 : authentifier la réponse par HMAC avant d'interpréter schema_version, request_id ou sémantique.
        self.verify_response_hmac(hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))?;

        if parsed.schema_version != self.config.contract_version() {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: self.config.contract_version().to_owned(),
                observed: sanitize_observed_version(&parsed.schema_version),
            });
        }
        if parsed.request_id != request.request_id {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("request_id de réponse discordant"),
            });
        }
        if let Some(correlation) =
            validate_evaluate_response_semantics(&parsed, self.clock.now_ms(), &self.config)?
        {
            let expires_at = parsed
                .expires_at_ms
                .map_or(correlation.expires_at_ms, TimestampMs::new);
            self.record_approval_correlation(parsed.evaluation_id.clone(), correlation);
            if parsed.decision == WireGuardDecision::RequireApproval {
                self.record_approval_expiry(parsed.evaluation_id.clone(), expires_at);
            }
        } else if parsed.decision == WireGuardDecision::RequireApproval
            && let Some(exp) = parsed.expires_at_ms
        {
            self.record_approval_expiry(parsed.evaluation_id.clone(), TimestampMs::new(exp));
        }

        Ok(parsed)
    }

    /// Évalue une requête wire canonique `unleash.guard.v1.1` auprès de `POST /v1/evaluate`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si la requête contient un secret, si l'appel échoue/expire,
    /// si le statut HTTP diffère de `200`, si la signature HMAC v1.1 échoue, si le `schema_version`
    /// diffère de `unleash.guard.v1.1`, ou si les bornes/`expires_at_ms` sont invalides.
    pub async fn evaluate_v1_1_wire(
        &self,
        request: &GuardEvaluateRequestV1_1,
    ) -> Result<GuardEvaluateResponseV1_1, GuardAdapterError> {
        if request.schema_version != CONTRACT_VERSION_V1_1 {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("schema_version de requête différent de unleash.guard.v1.1"),
            });
        }
        request.validate()?;
        self.ensure_request_v1_1_contains_no_adapter_secret(request)?;

        let body_json = serde_json::to_string(request).map_err(|e| {
            GuardAdapterError::CanonicalizationFailed {
                detail: e.to_string(),
            }
        })?;
        self.ensure_no_adapter_secret(&body_json)?;

        let url = self.endpoint_url("evaluate")?;
        let req_builder = self.apply_mapping_profile_header(
            self.client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .body(body_json),
        );

        tracing::debug!(
            action_id = %request.action_id,
            request_id = %request.request_id,
            schema_version = %request.schema_version,
            "évaluation AI-Guard HTTP v1.1 sortante"
        );

        let (text, hmac_key_id) = self
            .send_and_read_bounded_with_contract(
                req_builder,
                &request.request_id,
                CONTRACT_VERSION_V1_1,
            )
            .await?;

        let parsed = GuardEvaluateResponseV1_1::parse_strict(&text)?;

        // E4 : authentifier la réponse v1.1 par HMAC avant d'interpréter schema_version ou champs.
        self.verify_response_hmac(hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))?;

        if parsed.schema_version != CONTRACT_VERSION_V1_1 {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: String::from(CONTRACT_VERSION_V1_1),
                observed: sanitize_observed_version(&parsed.schema_version),
            });
        }
        if parsed.request_id != request.request_id {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("request_id de réponse v1.1 discordant"),
            });
        }
        if parsed.authorization_evaluation_id != request.authorization_evaluation_id {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("authorization_evaluation_id de réponse v1.1 discordant"),
            });
        }
        if let Some(correlation) =
            validate_evaluate_v1_1_response_semantics(&parsed, self.clock.now_ms(), &self.config)?
        {
            let expires_at = parsed
                .expires_at_ms
                .map_or(correlation.expires_at_ms, TimestampMs::new);
            self.record_approval_correlation(parsed.evaluation_id.clone(), correlation);
            if parsed.decision == WireGuardDecision::RequireApproval {
                self.record_approval_expiry(parsed.evaluation_id.clone(), expires_at);
            }
        } else if parsed.decision == WireGuardDecision::RequireApproval
            && let Some(exp) = parsed.expires_at_ms
        {
            self.record_approval_expiry(parsed.evaluation_id.clone(), TimestampMs::new(exp));
        }
        self.record_eval_audit_ref(parsed.evaluation_id.clone(), parsed.audit_ref.clone());

        Ok(parsed)
    }

    /// Sonde l'endpoint `GET /v1/health` selon le protocole fermé borné en temps et en octets.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] sur toute panne réseau, timeout, statut != `200`,
    /// dépassement de taille, signature HMAC invalide, JSON invalide ou version incompatible.
    ///
    /// # Sûreté à l'annulation
    /// Sonde idempotente en lecture seule ; l'annulation interrompt proprement la requête HTTP.
    pub async fn probe_health_wire(&self) -> Result<GuardHealthResponse, GuardAdapterError> {
        let request_id = self.next_request_id()?;
        let url = self.endpoint_url("health")?;
        let req_builder = self.client.get(url);

        tracing::debug!(
            request_id = %request_id,
            contract_version = %self.config.contract_version(),
            "sonde santé AI-Guard HTTP"
        );

        let (text, hmac_key_id) = self.send_and_read_bounded(req_builder, &request_id).await?;
        if self.config.contract_version() == CONTRACT_VERSION_V1_1 {
            let parsed = GuardHealthResponseV1_1::parse_strict(&text)?;
            self.verify_response_hmac(hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))?;
            if parsed.schema_version != CONTRACT_VERSION_V1_1 {
                return Err(GuardAdapterError::IncompatibleProtocol {
                    expected: String::from(CONTRACT_VERSION_V1_1),
                    observed: sanitize_observed_version(&parsed.schema_version),
                });
            }
            if parsed.contract_version != CONTRACT_VERSION_V1_1 {
                return Err(GuardAdapterError::IncompatibleProtocol {
                    expected: String::from(CONTRACT_VERSION_V1_1),
                    observed: sanitize_observed_version(&parsed.contract_version),
                });
            }
            validate_response_text("policy_version", &parsed.policy_version, MAX_WIRE_STR_LEN)?;
            validate_response_text("policy_digest", &parsed.policy_digest, MAX_WIRE_STR_LEN)?;
            if parsed.policy_revision < 1
                || parsed.policy_revision > MAX_SAFE_JSON_INTEGER
                || parsed.checked_at_ms <= 0
            {
                return Err(GuardAdapterError::MalformedResponse {
                    detail: String::from("révision ou horodatage de santé v1.1 invalide"),
                });
            }
            return Ok(GuardHealthResponse {
                schema_version: parsed.schema_version,
                status: parsed.status,
                contract_version: parsed.contract_version,
                policy_version: parsed.policy_version,
                checked_at_ms: parsed.checked_at_ms,
                signature_sha256: parsed.signature_sha256,
            });
        }

        let parsed = GuardHealthResponse::parse_strict(&text)?;

        self.verify_response_hmac(hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))?;

        if parsed.schema_version != self.config.contract_version() {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: self.config.contract_version().to_owned(),
                observed: sanitize_observed_version(&parsed.schema_version),
            });
        }
        if parsed.contract_version != self.config.contract_version() {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: self.config.contract_version().to_owned(),
                observed: sanitize_observed_version(&parsed.contract_version),
            });
        }
        validate_response_text("policy_version", &parsed.policy_version, MAX_WIRE_STR_LEN)?;
        if parsed.checked_at_ms <= 0 {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("champ checked_at_ms invalide"),
            });
        }

        Ok(parsed)
    }

    fn next_request_id(&self) -> Result<String, GuardAdapterError> {
        if let Some(ids) = &self.id_generator {
            return Ok(ids.new_uuid().to_string());
        }
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| GuardAdapterError::CanonicalizationFailed {
            detail: String::from("source aléatoire système indisponible pour request_id"),
        })?;
        Ok(uuid::Builder::from_random_bytes(bytes)
            .into_uuid()
            .to_string())
    }

    fn endpoint_segments(&self, tail: &[&str]) -> Result<Url, GuardAdapterError> {
        let mut url = self.config.endpoint().clone();
        {
            let mut segments =
                url.path_segments_mut()
                    .map_err(|()| GuardAdapterError::InvalidEndpoint {
                        reason: String::from("URL d'endpoint dépourvue de segments de chemin"),
                    })?;
            segments.pop_if_empty();
            segments.push("v1");
            for seg in tail {
                segments.push(seg);
            }
        }
        Ok(url)
    }

    fn endpoint_url(&self, leaf: &str) -> Result<Url, GuardAdapterError> {
        self.endpoint_segments(&[leaf])
    }

    fn ensure_no_adapter_secret(&self, payload: &str) -> Result<(), GuardAdapterError> {
        if self.config.contains_secret_material(payload) {
            return Err(GuardAdapterError::SensitiveAttributeRejected {
                field: String::from("outbound_payload"),
                reason: String::from("secret d'authentification détecté dans la requête sortante"),
            });
        }
        Ok(())
    }

    fn ensure_request_contains_no_adapter_secret(
        &self,
        request: &WireEvaluateRequest,
    ) -> Result<(), GuardAdapterError> {
        for (field, raw) in [
            ("schema_version", request.schema_version.as_str()),
            ("request_id", request.request_id.as_str()),
            ("action_kind", request.action_kind.as_str()),
            ("target_scope", request.target_scope.as_str()),
            ("policy_digest", request.policy_digest.as_str()),
            ("intent_digest", request.intent_digest.as_str()),
        ] {
            if self.config.contains_secret_material(raw) {
                return Err(GuardAdapterError::SensitiveAttributeRejected {
                    field: String::from(field),
                    reason: String::from("secret d'authentification détecté avant sérialisation"),
                });
            }
        }
        for (k, v) in &request.attributes {
            if self.config.contains_secret_material(k) {
                return Err(GuardAdapterError::SensitiveAttributeRejected {
                    field: String::from("attribute_key"),
                    reason: String::from("secret d'authentification détecté dans une clé"),
                });
            }
            if self.config.contains_secret_material(v) {
                return Err(GuardAdapterError::SensitiveAttributeRejected {
                    field: String::from("attribute_value"),
                    reason: String::from("secret d'authentification détecté dans une valeur"),
                });
            }
        }
        Ok(())
    }

    fn ensure_request_v1_1_contains_no_adapter_secret(
        &self,
        request: &GuardEvaluateRequestV1_1,
    ) -> Result<(), GuardAdapterError> {
        for (field, raw) in [
            ("schema_version", request.schema_version.as_str()),
            ("request_id", request.request_id.as_str()),
            (
                "authorization_evaluation_id",
                request.authorization_evaluation_id.as_str(),
            ),
            ("action_kind", request.action_kind.as_str()),
            ("verb", request.verb.as_str()),
            (
                "subject.canonical_key",
                request.subject.canonical_key.as_str(),
            ),
            (
                "subject.principal_id",
                request.subject.principal_id.as_str(),
            ),
            ("subject.cause_ref", request.subject.cause_ref.as_str()),
            ("target_scope", request.target_scope.as_str()),
            ("policy_digest", request.policy_digest.as_str()),
            ("intent_digest", request.intent_digest.as_str()),
        ] {
            if self.config.contains_secret_material(raw) {
                return Err(GuardAdapterError::SensitiveAttributeRejected {
                    field: String::from(field),
                    reason: String::from(
                        "secret d'authentification détecté avant sérialisation v1.1",
                    ),
                });
            }
        }
        for resource in &request.resources {
            if self.config.contains_secret_material(resource) {
                return Err(GuardAdapterError::SensitiveAttributeRejected {
                    field: String::from("resources"),
                    reason: String::from("secret d'authentification détecté dans resources v1.1"),
                });
            }
        }
        for (k, v) in &request.attributes {
            if self.config.contains_secret_material(k) || self.config.contains_secret_material(v) {
                return Err(GuardAdapterError::SensitiveAttributeRejected {
                    field: String::from("attributes"),
                    reason: String::from("secret d'authentification détecté dans attributes v1.1"),
                });
            }
        }
        Ok(())
    }

    async fn send_and_read_bounded_reply(
        &self,
        req_builder: reqwest::RequestBuilder,
        request_id: &str,
    ) -> Result<BoundedHttpReply, GuardAdapterError> {
        self.send_and_read_bounded_reply_with_contract(
            req_builder,
            request_id,
            self.config.contract_version(),
        )
        .await
    }

    async fn send_and_read_bounded_reply_with_contract(
        &self,
        mut req_builder: reqwest::RequestBuilder,
        request_id: &str,
        contract_version: &str,
    ) -> Result<BoundedHttpReply, GuardAdapterError> {
        req_builder = with_request_ids(req_builder, request_id)
            .header(ACCEPT, "application/json")
            .header(HEADER_CONTRACT_VERSION, contract_version);

        if let Some(token) = self.config.bearer_token() {
            let value = Zeroizing::new(format!("Bearer {}", token.expose_secret()));
            let mut header = HeaderValue::from_str(value.as_str()).map_err(|_| {
                GuardAdapterError::InvalidConfig {
                    reason: String::from("jeton Bearer invalide pour l'en-tête HTTP"),
                }
            })?;
            header.set_sensitive(true);
            req_builder = req_builder.header(AUTHORIZATION, header);
        }

        let timeout = self.config.timeout();
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        if (100..=60_000).contains(&timeout_ms) {
            req_builder = req_builder.header(HEADER_TIMEOUT_MS, timeout_ms.to_string());
        }
        let max_bytes = self.config.max_response_bytes();

        let fut = async {
            let mut response = req_builder.send().await.map_err(|err| {
                if err.is_timeout() {
                    GuardAdapterError::Timeout { timeout_ms }
                } else if err.is_connect() {
                    GuardAdapterError::Transport {
                        detail: String::from("endpoint AI-Guard injoignable ou connexion refusée"),
                    }
                } else {
                    GuardAdapterError::Transport {
                        detail: String::from("erreur transport HTTP/TLS AI-Guard"),
                    }
                }
            })?;

            let status = response.status();
            if status.is_redirection() {
                return Err(GuardAdapterError::Transport {
                    detail: format!("redirection HTTP {} refusée (fail-closed)", status.as_u16()),
                });
            }

            if status == StatusCode::OK {
                validate_response_content_type(&response)?;
                let hmac_key_id = response
                    .headers()
                    .get(HEADER_GUARD_KEY_ID)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let text =
                    read_bounded_utf8_body(&mut response, max_bytes, timeout_ms, true).await?;
                return Ok(BoundedHttpReply {
                    status,
                    body: text,
                    hmac_key_id,
                    parsed_error: None,
                });
            }

            // Sur réponse d'erreur non-200 (ex. 400/401/403/404/409/429/500), lire le corps de
            // manière bornée sans exiger de Content-Type JSON afin d'interpréter les codes fermés.
            let text = read_bounded_utf8_body(&mut response, max_bytes, timeout_ms, false)
                .await
                .unwrap_or_default();
            let parsed_error = (!text.is_empty())
                .then(|| WireGuardErrorResponse::parse_strict(&text).ok())
                .flatten();
            Ok(BoundedHttpReply {
                status,
                body: text,
                hmac_key_id: None,
                parsed_error,
            })
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| GuardAdapterError::Timeout { timeout_ms })?
    }

    async fn send_and_read_bounded(
        &self,
        req_builder: reqwest::RequestBuilder,
        request_id: &str,
    ) -> Result<(String, Option<String>), GuardAdapterError> {
        self.send_and_read_bounded_with_contract(
            req_builder,
            request_id,
            self.config.contract_version(),
        )
        .await
    }

    async fn send_and_read_bounded_with_contract(
        &self,
        req_builder: reqwest::RequestBuilder,
        request_id: &str,
        contract_version: &str,
    ) -> Result<(String, Option<String>), GuardAdapterError> {
        let reply = self
            .send_and_read_bounded_reply_with_contract(req_builder, request_id, contract_version)
            .await?;
        if reply.status == StatusCode::OK {
            Ok((reply.body, reply.hmac_key_id))
        } else {
            Err(map_http_error_status(&reply, contract_version))
        }
    }

    fn verify_response_hmac<F>(
        &self,
        kid: Option<&str>,
        verify_fn: F,
    ) -> Result<(), GuardAdapterError>
    where
        F: Fn(&[u8]) -> Result<(), GuardAdapterError>,
    {
        let candidates = self.config.resolve_hmac_candidates(kid)?;
        if candidates.is_empty() {
            return Ok(());
        }
        let mut last_err = None;
        for key in candidates {
            match verify_fn(key) {
                Ok(()) => return Ok(()),
                Err(err) => last_err = Some(err),
            }
        }
        Err(last_err.unwrap_or_else(|| GuardAdapterError::Unauthorized {
            reason: String::from("signature HMAC invalide pour l'ensemble des clés autorisées"),
        }))
    }

    /// Relit l'état durable d'une révocation auprès de `GET /v1/revocations/{revocation_id}`.
    ///
    /// Utile pour réconcilier une perte de réponse après `POST /v1/revocations` sans retry aveugle.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si l'identifiant contient un secret, si le serveur répond
    /// hors `200`, si la signature HMAC échoue ou si la réponse ne correspond pas au `revocation_id`.
    pub async fn read_revocation(
        &self,
        revocation_id: &str,
    ) -> Result<GuardRevocationReceipt, GuardAdapterError> {
        let trimmed = revocation_id.trim();
        if trimmed.is_empty()
            || revocation_id.len() > MAX_WIRE_STR_LEN
            || revocation_id.chars().any(char::is_control)
        {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("revocation_id invalide"),
            });
        }
        check_no_sensitive_text("revocation_id", revocation_id)?;
        self.ensure_no_adapter_secret(revocation_id)?;

        let request_id = self.next_request_id()?;
        let url = self.endpoint_segments(&["revocations", revocation_id])?;
        let (text, hmac_key_id) = self
            .send_and_read_bounded(self.client.get(url), &request_id)
            .await?;
        let parsed = WireRevocationResponse::parse_strict(&text)?;

        self.verify_response_hmac(hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))?;
        validate_revocation_response(
            &parsed,
            self.config.contract_version(),
            None,
            revocation_id,
            &self.config,
        )?;
        let audit_deferred = parsed.is_audit_deferred();
        Ok(GuardRevocationReceipt {
            remote_ref: parsed.remote_ref,
            revoked_at_ms: TimestampMs::new(parsed.revoked_at_ms),
            audit_deferred,
        })
    }

    async fn revoke_subject_wire(
        &self,
        request: &GuardSubjectActionRequest,
    ) -> Result<GuardRevocationReceipt, GuardAdapterError> {
        check_no_sensitive_text("subject_key", &request.subject_key)?;
        check_no_sensitive_text("reason", &request.reason)?;
        if self.config.contains_secret_material(&request.subject_key)
            || self.config.contains_secret_material(&request.reason)
            || request
                .actor_id
                .as_deref()
                .is_some_and(|a| self.config.contains_secret_material(a))
            || request
                .revocation_id
                .as_deref()
                .is_some_and(|id| self.config.contains_secret_material(id))
        {
            return Err(GuardAdapterError::SensitiveAttributeRejected {
                field: String::from("revocation_request"),
                reason: String::from(
                    "secret d'authentification détecté dans la requête de révocation",
                ),
            });
        }

        let revocation_id = match &request.revocation_id {
            Some(id) => id.clone(),
            None => deterministic_revocation_id(request),
        };
        let request_id = self.next_request_id()?;
        let wire_req = WireRevocationRequest::from_broker_request(
            request,
            self.config.contract_version(),
            request_id.clone(),
            revocation_id.clone(),
            DEFAULT_REVOCATION_ACTOR_ID,
        )?;
        let body_json = serde_json::to_string(&wire_req).map_err(|e| {
            GuardAdapterError::CanonicalizationFailed {
                detail: e.to_string(),
            }
        })?;
        self.ensure_no_adapter_secret(&body_json)?;

        let url = self.endpoint_segments(&["revocations"])?;
        let req_builder = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body_json);
        let (text, hmac_key_id) = self.send_and_read_bounded(req_builder, &request_id).await?;
        let parsed = WireRevocationResponse::parse_strict(&text)?;

        self.verify_response_hmac(hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))?;
        validate_revocation_response(
            &parsed,
            self.config.contract_version(),
            Some(&wire_req),
            &revocation_id,
            &self.config,
        )?;
        let audit_deferred = parsed.is_audit_deferred();
        Ok(GuardRevocationReceipt {
            remote_ref: parsed.remote_ref,
            revoked_at_ms: TimestampMs::new(parsed.revoked_at_ms),
            audit_deferred,
        })
    }

    async fn read_policy_summary_wire(
        &self,
    ) -> Result<GuardRemotePolicySummary, GuardAdapterError> {
        let request_id = self.next_request_id()?;
        let url = self.endpoint_segments(&["policy", "summary"])?;
        let (text, hmac_key_id) = self
            .send_and_read_bounded(self.client.get(url), &request_id)
            .await?;
        let parsed = WirePolicySummaryResponse::parse_strict(&text)?;

        self.verify_response_hmac(hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))?;
        if parsed.schema_version != self.config.contract_version() {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: self.config.contract_version().to_owned(),
                observed: sanitize_observed_version(&parsed.schema_version),
            });
        }
        validate_policy_summary_response(&parsed, &self.config)?;
        Ok(GuardRemotePolicySummary {
            policy_revision: Revision::new(parsed.policy_revision),
            remote_write_supported: parsed.remote_write_supported,
            external_admin_url: parsed.external_admin_url,
            summary: parsed.summary,
        })
    }

    async fn read_audit_reference_wire(
        &self,
        decision_ref: &GuardDecisionRef,
    ) -> Result<GuardAuditReference, GuardAdapterError> {
        let raw = decision_ref.as_str();
        check_no_sensitive_text("decision_ref", raw)?;
        self.ensure_no_adapter_secret(raw)?;
        validate_response_text("decision_ref", raw, MAX_AUDIT_REF_LEN)?;

        let audit_ref = normalize_audit_lookup_ref(raw)?;
        let request_id = self.next_request_id()?;
        let url = self.endpoint_segments(&["audit", &audit_ref])?;
        let (text, hmac_key_id) = self
            .send_and_read_bounded(self.client.get(url), &request_id)
            .await?;
        let parsed = WireAuditReferenceResponse::parse_strict(&text)?;

        self.verify_response_hmac(hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))?;
        if parsed.schema_version != self.config.contract_version() {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: self.config.contract_version().to_owned(),
                observed: sanitize_observed_version(&parsed.schema_version),
            });
        }
        validate_audit_response(&parsed, &self.config)?;
        Ok(GuardAuditReference {
            audit_id: parsed.audit_id,
            status: parsed.status,
            observed_at_ms: TimestampMs::new(parsed.observed_at_ms),
        })
    }

    async fn negotiate_capabilities_inner(
        &self,
        request: NegotiateCapabilitiesRequest,
    ) -> Result<GuardCapabilities, GuardPortError> {
        if !request
            .supported_protocol_versions
            .iter()
            .any(|v| v == GUARD_PORT_PROTOCOL_VERSION)
        {
            return Err(GuardPortError::IncompatibleProtocol {
                expected: String::from(GUARD_PORT_PROTOCOL_VERSION),
                observed: sanitize_observed_version(&request.supported_protocol_versions.join(",")),
            });
        }

        let configured_profile = self.config.mapping_profile();
        if &request.requested_mapping_profile != configured_profile {
            return Err(GuardPortError::UnsupportedCapability {
                capability: format!(
                    "mapping_profile:{}",
                    request.requested_mapping_profile.profile_id()
                ),
                protocol_version: Some(String::from(GUARD_PORT_PROTOCOL_VERSION)),
            });
        }

        let request_id = self
            .next_request_id()
            .map_err(GuardAdapterError::into_guard_port_error)?;
        let url = self
            .endpoint_segments(&["capabilities"])
            .map_err(GuardAdapterError::into_guard_port_error)?;
        let reply = self
            .send_and_read_bounded_reply(self.client.get(url), &request_id)
            .await
            .map_err(GuardAdapterError::into_guard_port_error)?;

        if reply.status == StatusCode::NOT_FOUND {
            if matches!(
                request.requested_mapping_profile,
                GuardMappingProfile::NoneAccepted
            ) && request.requested_executor == ExecutorKind::Unleash
            {
                let fallback = GuardCapabilities {
                    protocol_version: String::from(GUARD_PORT_PROTOCOL_VERSION),
                    mapping_profile: GuardMappingProfile::NoneAccepted,
                    supports_revocation: false,
                    supports_suspend_resume: false,
                    supports_execute_authorized_action: false,
                    supports_remote_approval: false,
                    supports_remote_policy_write: false,
                    supports_policy_summary: false,
                    supports_audit_reference: false,
                    supported_obligations: BTreeSet::new(),
                };
                self.set_active_eval_contract(DEFAULT_CONTRACT_VERSION);
                self.store_cached_capabilities(fallback.clone());
                return Ok(fallback);
            }
            return Err(GuardPortError::UnsupportedCapability {
                capability: String::from("capabilities"),
                protocol_version: Some(String::from(GUARD_PORT_PROTOCOL_VERSION)),
            });
        }

        if reply.status != StatusCode::OK {
            return Err(
                map_http_error_status(&reply, self.config.contract_version())
                    .into_guard_port_error(),
            );
        }

        let parsed = WireCapabilitiesResponse::parse_strict(&reply.body)
            .map_err(GuardAdapterError::into_guard_port_error)?;
        self.verify_response_hmac(reply.hmac_key_id.as_deref(), |key| parsed.verify_hmac(key))
            .map_err(GuardAdapterError::into_guard_port_error)?;
        let caps = validate_capabilities_response(
            &parsed,
            self.config.contract_version(),
            &request.requested_mapping_profile,
            request.requested_executor,
            &self.config,
        )?;
        let v1_1_opted_in = self.config.allow_approval_v1()
            || self.config.preferred_contract_version() == Some(CONTRACT_VERSION_V1_1)
            || self.config.contract_version() == CONTRACT_VERSION_V1_1;
        let server_supports_v1_1_approval = parsed
            .contract_versions
            .iter()
            .any(|v| v == CONTRACT_VERSION_V1_1)
            && parsed
                .mapping_profiles
                .iter()
                .any(|p| p == APPROVAL_V1_PROFILE_ID)
            && parsed.supports_remote_approval;
        let next_contract = if v1_1_opted_in && server_supports_v1_1_approval {
            CONTRACT_VERSION_V1_1
        } else {
            self.config.contract_version()
        };
        self.set_active_eval_contract(next_contract);
        self.store_cached_capabilities(caps.clone());
        Ok(caps)
    }
}

fn with_request_ids(builder: reqwest::RequestBuilder, request_id: &str) -> reqwest::RequestBuilder {
    let builder = builder.header(HEADER_REQUEST_ID, request_id);
    if let Some(ctx) = logging::current_trace_context() {
        builder
            .header(logging::HEADER_REQUEST_ID, ctx.request_id.as_str())
            .header(logging::HEADER_TRACEPARENT, ctx.traceparent())
    } else {
        builder
    }
}

struct BoundedHttpReply {
    status: StatusCode,
    body: String,
    hmac_key_id: Option<String>,
    parsed_error: Option<WireGuardErrorResponse>,
}

async fn read_bounded_utf8_body(
    response: &mut reqwest::Response,
    max_bytes: usize,
    timeout_ms: u64,
    require_non_empty: bool,
) -> Result<String, GuardAdapterError> {
    if response
        .content_length()
        .is_some_and(|declared| declared > u64::try_from(max_bytes).unwrap_or(u64::MAX))
    {
        return Err(GuardAdapterError::ResponseTooLarge {
            limit_bytes: max_bytes,
        });
    }

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|err| {
        if err.is_timeout() {
            GuardAdapterError::Timeout { timeout_ms }
        } else {
            GuardAdapterError::Transport {
                detail: String::from("lecture du flux de réponse HTTP interrompue"),
            }
        }
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(GuardAdapterError::ResponseTooLarge {
                limit_bytes: max_bytes,
            });
        }
        body.extend_from_slice(&chunk);
    }

    if body.is_empty() {
        return if require_non_empty {
            Err(GuardAdapterError::MalformedResponse {
                detail: String::from("corps de réponse HTTP vide"),
            })
        } else {
            Ok(String::new())
        };
    }

    let text = String::from_utf8(body).map_err(|_| GuardAdapterError::MalformedResponse {
        detail: String::from("corps de réponse HTTP non UTF-8"),
    })?;
    if require_non_empty && text.trim().is_empty() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("corps de réponse HTTP blanc"),
        });
    }
    Ok(text)
}

fn closed_error_code(err: Option<&WireGuardErrorResponse>) -> Option<&str> {
    err.map(|e| e.error.code.as_str()).filter(|code| {
        !code.is_empty()
            && code.len() <= 64
            && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn map_http_error_status(reply: &BoundedHttpReply, expected_contract: &str) -> GuardAdapterError {
    let code = closed_error_code(reply.parsed_error.as_ref());
    if code == Some("UNSUPPORTED_CONTRACT_VERSION") {
        return GuardAdapterError::IncompatibleProtocol {
            expected: expected_contract.to_owned(),
            observed: String::from("unsupported_contract_version"),
        };
    }
    if reply.status == StatusCode::CONFLICT
        || matches!(
            code,
            Some(
                "IDEMPOTENCY_CONFLICT"
                    | "REVISION_CONFLICT"
                    | "APPROVAL_STATE_CONFLICT"
                    | "SUBJECT_REVOKED"
            )
        )
    {
        return GuardAdapterError::Conflict {
            code: code.unwrap_or("CONFLICT").to_owned(),
            reason: format!("statut HTTP {}", reply.status.as_u16()),
        };
    }
    if reply.status == StatusCode::UNAUTHORIZED || reply.status == StatusCode::FORBIDDEN {
        let reason = match code {
            Some(c) => format!("statut HTTP {} ({c})", reply.status.as_u16()),
            None => format!("statut HTTP {}", reply.status.as_u16()),
        };
        return GuardAdapterError::Unauthorized { reason };
    }
    let reason = match code {
        Some(c) => format!("statut HTTP inattendu {} ({c})", reply.status.as_u16()),
        None => format!("statut HTTP inattendu {}", reply.status.as_u16()),
    };
    GuardAdapterError::Unavailable { reason }
}

fn deterministic_revocation_id(request: &GuardSubjectActionRequest) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"unleash.guard.revocation_id.v1\0");
    hasher.update(request.subject_key.as_bytes());
    hasher.update(b"\0");
    if let Some(pid) = request.project_id {
        hasher.update(pid.to_string().as_bytes());
    } else {
        hasher.update(b"global");
    }
    hasher.update(b"\0");
    hasher.update(request.revision.as_u64().to_be_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    if let Some(src) = digest.get(..16) {
        bytes.copy_from_slice(src);
    }
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

fn normalize_audit_lookup_ref(raw: &str) -> Result<String, GuardAdapterError> {
    let prefixed = if raw.starts_with("audit:")
        || raw.starts_with("eval:")
        || raw.starts_with("req:")
        || raw.starts_with("rev:")
    {
        raw.to_owned()
    } else {
        format!("eval:{raw}")
    };
    if prefixed.len() > MAX_AUDIT_REF_LEN || prefixed.chars().any(char::is_control) {
        return Err(GuardAdapterError::InvalidRequest {
            reason: format!("référence d'audit dépasse {MAX_AUDIT_REF_LEN} octets ou invalide"),
        });
    }
    Ok(prefixed)
}

fn ensure_no_response_secret(
    field: &str,
    value: &str,
    config: &GuardAdapterConfig,
) -> Result<(), GuardAdapterError> {
    if config.contains_secret_material(value) {
        return Err(GuardAdapterError::MalformedResponse {
            detail: format!("secret d'authentification inattendu dans '{field}'"),
        });
    }
    Ok(())
}

fn validate_capabilities_metadata(
    parsed: &WireCapabilitiesResponse,
    expected_contract: &str,
    config: &GuardAdapterConfig,
) -> Result<(), GuardPortError> {
    let schema_ok = parsed.schema_version == expected_contract
        || (expected_contract == CONTRACT_VERSION_V1_1
            && parsed.schema_version == DEFAULT_CONTRACT_VERSION);
    if !schema_ok {
        return Err(GuardPortError::IncompatibleProtocol {
            expected: expected_contract.to_owned(),
            observed: sanitize_observed_version(&parsed.schema_version),
        });
    }
    if parsed.protocol_version != GUARD_PORT_PROTOCOL_VERSION {
        return Err(GuardPortError::IncompatibleProtocol {
            expected: String::from(GUARD_PORT_PROTOCOL_VERSION),
            observed: sanitize_observed_version(&parsed.protocol_version),
        });
    }
    if !parsed
        .contract_versions
        .iter()
        .any(|v| v == expected_contract)
    {
        return Err(GuardPortError::IncompatibleProtocol {
            expected: expected_contract.to_owned(),
            observed: sanitize_observed_version(&parsed.contract_versions.join(",")),
        });
    }
    validate_response_text(
        "default_mapping_profile",
        &parsed.default_mapping_profile,
        MAX_WIRE_STR_LEN,
    )
    .map_err(GuardAdapterError::into_guard_port_error)?;
    ensure_no_response_secret(
        "default_mapping_profile",
        &parsed.default_mapping_profile,
        config,
    )
    .map_err(GuardAdapterError::into_guard_port_error)?;
    if parsed.mapping_profiles.is_empty()
        || parsed.checked_at_ms <= 0
        || !(100..=60_000).contains(&parsed.max_timeout_ms)
        || parsed.recommended_timeout_ms < 100
        || parsed.recommended_timeout_ms > parsed.max_timeout_ms
    {
        return Err(GuardPortError::MalformedResponse {
            detail: String::from(
                "métadonnées ou bornes de timeout invalides dans /v1/capabilities",
            ),
        });
    }
    for (label, list) in [
        ("contract_versions", &parsed.contract_versions),
        ("mapping_profiles", &parsed.mapping_profiles),
        ("supported_obligations", &parsed.supported_obligations),
        ("supported_effect_classes", &parsed.supported_effect_classes),
    ] {
        for item in list {
            validate_response_text(label, item, MAX_WIRE_STR_LEN)
                .map_err(GuardAdapterError::into_guard_port_error)?;
            ensure_no_response_secret(label, item, config)
                .map_err(GuardAdapterError::into_guard_port_error)?;
        }
    }
    Ok(())
}

fn validate_capabilities_response(
    parsed: &WireCapabilitiesResponse,
    expected_contract: &str,
    requested_profile: &GuardMappingProfile,
    requested_executor: ExecutorKind,
    config: &GuardAdapterConfig,
) -> Result<GuardCapabilities, GuardPortError> {
    validate_capabilities_metadata(parsed, expected_contract, config)?;

    if !parsed
        .mapping_profiles
        .iter()
        .any(|p| p == requested_profile.profile_id())
    {
        return Err(GuardPortError::UnsupportedCapability {
            capability: format!("mapping_profile:{}", requested_profile.profile_id()),
            protocol_version: Some(parsed.protocol_version.clone()),
        });
    }
    if let GuardMappingProfile::Qualified {
        supported_obligations,
        supports_remote_approval,
        ..
    } = requested_profile
    {
        for obligation in supported_obligations {
            if !parsed.supported_obligations.contains(obligation) {
                return Err(GuardPortError::UnsupportedCapability {
                    capability: format!("obligation:{obligation}"),
                    protocol_version: Some(parsed.protocol_version.clone()),
                });
            }
        }
        if *supports_remote_approval && !parsed.supports_remote_approval {
            return Err(GuardPortError::UnsupportedCapability {
                capability: String::from("remote_approval"),
                protocol_version: Some(parsed.protocol_version.clone()),
            });
        }
    }
    if requested_executor == ExecutorKind::Guard && !parsed.supports_execute_authorized_action {
        return Err(GuardPortError::UnsupportedCapability {
            capability: String::from("ExecuteAuthorizedAction"),
            protocol_version: Some(parsed.protocol_version.clone()),
        });
    }

    Ok(GuardCapabilities {
        protocol_version: parsed.protocol_version.clone(),
        mapping_profile: requested_profile.clone(),
        supports_revocation: parsed.supports_revocation,
        supports_suspend_resume: parsed.supports_suspend_resume,
        supports_execute_authorized_action: parsed.supports_execute_authorized_action,
        supports_remote_approval: parsed.supports_remote_approval,
        supports_remote_policy_write: parsed.supports_remote_policy_write,
        supports_policy_summary: parsed.supports_policy_summary,
        supports_audit_reference: parsed.supports_audit_reference,
        supported_obligations: parsed.supported_obligations.iter().cloned().collect(),
    })
}

fn validate_revocation_response(
    parsed: &WireRevocationResponse,
    expected_contract: &str,
    expected_req: Option<&WireRevocationRequest>,
    expected_revocation_id: &str,
    config: &GuardAdapterConfig,
) -> Result<(), GuardAdapterError> {
    if parsed.schema_version != expected_contract {
        return Err(GuardAdapterError::IncompatibleProtocol {
            expected: expected_contract.to_owned(),
            observed: sanitize_observed_version(&parsed.schema_version),
        });
    }
    validate_response_text("request_id", &parsed.request_id, MAX_WIRE_STR_LEN)?;
    validate_response_text("revocation_id", &parsed.revocation_id, MAX_WIRE_STR_LEN)?;
    validate_response_text("remote_ref", &parsed.remote_ref, MAX_WIRE_STR_LEN)?;
    validate_response_text("subject_kind", &parsed.subject_kind, MAX_WIRE_STR_LEN)?;
    validate_response_text("subject_key", &parsed.subject_key, MAX_WIRE_STR_LEN)?;
    validate_response_text("scope", &parsed.scope, MAX_WIRE_STR_LEN)?;
    validate_response_text("reason", &parsed.reason, MAX_WIRE_STR_LEN)?;
    validate_response_text("audit_ref", &parsed.audit_ref, MAX_WIRE_STR_LEN)?;
    if let Some(pid) = &parsed.project_id {
        validate_response_text("project_id", pid, MAX_WIRE_STR_LEN)?;
        ensure_no_response_secret("project_id", pid, config)?;
    }
    for (label, val) in [
        ("remote_ref", parsed.remote_ref.as_str()),
        ("reason", parsed.reason.as_str()),
        ("audit_ref", parsed.audit_ref.as_str()),
        ("subject_key", parsed.subject_key.as_str()),
    ] {
        ensure_no_response_secret(label, val, config)?;
    }

    if parsed.status != "revoked"
        || parsed.revoked_at_ms <= 0
        || parsed.revision < 1
        || parsed.revision > MAX_SAFE_JSON_INTEGER
        || parsed.revocation_id != expected_revocation_id
    {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("réponse de révocation incohérente ou horodatage invalide"),
        });
    }
    if let Some(req) = expected_req
        && (parsed.request_id != req.request_id
            || parsed.subject_kind != req.subject_kind
            || parsed.subject_key != req.subject_key
            || parsed.scope != req.scope
            || parsed.project_id != req.project_id
            || parsed.revision != req.revision)
    {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("réponse de révocation discordante avec la requête"),
        });
    }
    Ok(())
}

fn validate_policy_summary_response(
    parsed: &WirePolicySummaryResponse,
    config: &GuardAdapterConfig,
) -> Result<(), GuardAdapterError> {
    validate_response_text("policy_version", &parsed.policy_version, MAX_WIRE_STR_LEN)?;
    validate_response_text("policy_digest", &parsed.policy_digest, MAX_WIRE_STR_LEN)?;
    validate_response_text("profile", &parsed.profile, MAX_WIRE_STR_LEN)?;
    validate_response_text("summary", &parsed.summary, MAX_WIRE_STR_LEN)?;
    if let Some(url) = &parsed.external_admin_url {
        validate_response_text("external_admin_url", url, MAX_WIRE_STR_LEN)?;
        ensure_no_response_secret("external_admin_url", url, config)?;
    }
    ensure_no_response_secret("summary", &parsed.summary, config)?;
    ensure_no_response_secret("policy_digest", &parsed.policy_digest, config)?;
    if parsed.policy_revision < 1
        || parsed.policy_revision > MAX_SAFE_JSON_INTEGER
        || parsed.checked_at_ms <= 0
    {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("révision ou horodatage de politique invalide"),
        });
    }
    Ok(())
}

fn validate_audit_response(
    parsed: &WireAuditReferenceResponse,
    config: &GuardAdapterConfig,
) -> Result<(), GuardAdapterError> {
    validate_response_text("audit_id", &parsed.audit_id, MAX_WIRE_STR_LEN)?;
    validate_response_text("kind", &parsed.kind, MAX_WIRE_STR_LEN)?;
    validate_response_text("status", &parsed.status, MAX_WIRE_STR_LEN)?;
    validate_response_text("audit_hash", &parsed.audit_hash, MAX_WIRE_STR_LEN)?;
    validate_response_text("request_id", &parsed.request_id, MAX_WIRE_STR_LEN)?;
    validate_response_text("request_hash", &parsed.request_hash, MAX_WIRE_STR_LEN)?;
    if !matches!(parsed.kind.as_str(), "evaluate" | "revocation")
        || !matches!(
            parsed.status.as_str(),
            "committed" | "expired" | "superseded"
        )
        || parsed.observed_at_ms <= 0
        || parsed.audit_seq < 1
    {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("statut, type ou séquence d'audit invalide"),
        });
    }
    for (label, opt) in [
        ("evaluation_id", &parsed.evaluation_id),
        ("revocation_id", &parsed.revocation_id),
        ("reason_code", &parsed.reason_code),
        ("policy_version", &parsed.policy_version),
    ] {
        if let Some(val) = opt {
            validate_optional_response_text(label, val, MAX_WIRE_STR_LEN)?;
            ensure_no_response_secret(label, val, config)?;
        }
    }
    ensure_no_response_secret("audit_id", &parsed.audit_id, config)?;
    if parsed.expires_at_ms.is_some_and(|exp| exp <= 0) {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("expires_at_ms invalide dans la réponse d'audit"),
        });
    }
    Ok(())
}

fn validate_response_content_type(response: &reqwest::Response) -> Result<(), GuardAdapterError> {
    let Some(raw) = response.headers().get(CONTENT_TYPE) else {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("en-tête Content-Type manquant"),
        });
    };
    let Ok(ct) = raw.to_str() else {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("en-tête Content-Type non ASCII"),
        });
    };
    let media = ct.split(';').next().unwrap_or("").trim();
    if media.eq_ignore_ascii_case("application/json")
        || media.to_ascii_lowercase().ends_with("+json")
    {
        Ok(())
    } else {
        Err(GuardAdapterError::MalformedResponse {
            detail: String::from("Content-Type non JSON refusé"),
        })
    }
}

fn sanitize_observed_version(raw: &str) -> String {
    raw.chars()
        .take(MAX_OBSERVED_LEN)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn sanitize_diagnostic_detail(raw: &str, config: &GuardAdapterConfig) -> String {
    if config.contains_secret_material(raw) {
        return String::from("détail diagnostic expurgé");
    }
    let mut cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if cleaned.len() > MAX_WIRE_STR_LEN {
        let mut cut = MAX_WIRE_STR_LEN;
        while cut > 0 && !cleaned.is_char_boundary(cut) {
            cut -= 1;
        }
        cleaned.truncate(cut);
    }
    cleaned
}

fn validate_response_text(
    field: &str,
    value: &str,
    max_len: usize,
) -> Result<(), GuardAdapterError> {
    if value.trim().is_empty() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: format!("champ '{field}' vide"),
        });
    }
    validate_optional_response_text(field, value, max_len)
}

fn validate_optional_response_text(
    field: &str,
    value: &str,
    max_len: usize,
) -> Result<(), GuardAdapterError> {
    if value.len() > max_len {
        return Err(GuardAdapterError::MalformedResponse {
            detail: format!("champ '{field}' dépasse {max_len} octets"),
        });
    }
    if value.chars().any(char::is_control) {
        return Err(GuardAdapterError::MalformedResponse {
            detail: format!("caractère de contrôle interdit dans '{field}'"),
        });
    }
    Ok(())
}

fn validate_wire_constraints(constraints: &[GuardConstraint]) -> Result<(), GuardAdapterError> {
    if constraints.len() > MAX_WIRE_CONSTRAINTS {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("nombre excessif de contraintes dans la réponse AI-Guard"),
        });
    }
    for constraint in constraints {
        validate_response_text("constraint_id", &constraint.constraint_id, MAX_WIRE_STR_LEN)?;
        validate_response_text("constraint.kind", &constraint.kind, MAX_WIRE_STR_LEN)?;
        if let Some(group) = &constraint.contradiction_group {
            validate_response_text("contradiction_group", group, MAX_WIRE_STR_LEN)?;
        }
        sanitize_attributes(&constraint.parameters).map_err(|_| {
            GuardAdapterError::MalformedResponse {
                detail: String::from("paramètres de contrainte invalides ou sensibles"),
            }
        })?;
        for (k, v) in &constraint.parameters {
            validate_response_text("constraint.param_key", k, MAX_WIRE_STR_LEN)?;
            validate_optional_response_text("constraint.param_value", v, MAX_WIRE_STR_LEN)?;
        }
    }
    Ok(())
}

fn validate_evaluate_response_semantics(
    resp: &GuardEvaluateResponse,
    now_utc: TimestampMs,
    config: &GuardAdapterConfig,
) -> Result<Option<GuardApprovalCorrelation>, GuardAdapterError> {
    validate_response_text("evaluation_id", &resp.evaluation_id, MAX_WIRE_STR_LEN)?;
    if GuardDecisionRef::new(resp.evaluation_id.clone()).is_err() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("evaluation_id invalide"),
        });
    }
    validate_response_text("policy_version", &resp.policy_version, MAX_WIRE_STR_LEN)?;
    validate_optional_response_text("reason_code", &resp.reason_code, MAX_WIRE_STR_LEN)?;
    validate_optional_response_text("reason_message", &resp.reason_message, MAX_WIRE_STR_LEN)?;

    if matches!(resp.decision, WireGuardDecision::Deny) && resp.reason_code.trim().is_empty() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("reason_code obligatoire pour une décision Deny"),
        });
    }
    validate_wire_constraints(&resp.constraints)?;
    let approval_correlation = validate_decision_constraints(
        resp.decision,
        &resp.constraints,
        &resp.evaluation_id,
        None,
        config,
    )?;

    if let Some(ts) = resp.expires_at_ms {
        if ts <= 0 {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("expires_at_ms invalide (doit être > 0)"),
            });
        }
        if matches!(resp.decision, WireGuardDecision::Allow) && ts <= now_utc.as_i64() {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("décision Allow déjà expirée à réception"),
            });
        }
    }
    Ok(approval_correlation)
}

fn validate_evaluate_v1_1_response_semantics(
    resp: &GuardEvaluateResponseV1_1,
    now_utc: TimestampMs,
    config: &GuardAdapterConfig,
) -> Result<Option<GuardApprovalCorrelation>, GuardAdapterError> {
    validate_response_text("evaluation_id", &resp.evaluation_id, MAX_WIRE_STR_LEN)?;
    if GuardDecisionRef::new(resp.evaluation_id.clone()).is_err() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("evaluation_id invalide en v1.1"),
        });
    }
    validate_response_text("policy_version", &resp.policy_version, MAX_WIRE_STR_LEN)?;
    if resp.policy_revision < 1 || resp.policy_revision > MAX_SAFE_JSON_INTEGER {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("policy_revision invalide en v1.1"),
        });
    }
    validate_optional_response_text("reason_code", &resp.reason_code, MAX_WIRE_STR_LEN)?;
    validate_optional_response_text("reason_message", &resp.reason_message, MAX_WIRE_STR_LEN)?;
    ensure_no_response_secret("reason_code", &resp.reason_code, config)?;
    ensure_no_response_secret("reason_message", &resp.reason_message, config)?;

    validate_response_text("audit_ref", &resp.audit_ref, MAX_AUDIT_REF_LEN)?;
    validate_response_text("request_hash", &resp.request_hash, MAX_WIRE_STR_LEN)?;
    ensure_no_response_secret("audit_ref", &resp.audit_ref, config)?;
    ensure_no_response_secret("request_hash", &resp.request_hash, config)?;

    if resp.reasons.len() > MAX_WIRE_CONSTRAINTS {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("nombre excessif d'entrées reasons en v1.1"),
        });
    }
    for entry in &resp.reasons {
        validate_response_text("reasons[].code", &entry.code, MAX_WIRE_STR_LEN)?;
        validate_optional_response_text("reasons[].message", &entry.message, MAX_WIRE_STR_LEN)?;
        validate_response_text("reasons[].source", &entry.source, MAX_WIRE_STR_LEN)?;
        ensure_no_response_secret("reasons[].code", &entry.code, config)?;
        ensure_no_response_secret("reasons[].message", &entry.message, config)?;
        ensure_no_response_secret("reasons[].source", &entry.source, config)?;
    }

    if matches!(resp.decision, WireGuardDecision::Deny) && resp.reason_code.trim().is_empty() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("reason_code obligatoire pour une décision Deny v1.1"),
        });
    }
    validate_wire_constraints(&resp.constraints)?;
    let approval_correlation = validate_decision_constraints(
        resp.decision,
        &resp.constraints,
        &resp.evaluation_id,
        Some(&resp.authorization_evaluation_id),
        config,
    )?;

    if let Some(ts) = resp.expires_at_ms {
        if ts <= 0 {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("expires_at_ms invalide en v1.1 (doit être > 0)"),
            });
        }
        if matches!(resp.decision, WireGuardDecision::Allow) && ts <= now_utc.as_i64() {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("décision Allow v1.1 déjà expirée à réception"),
            });
        }
    }
    Ok(approval_correlation)
}

fn validate_decision_constraints(
    decision: WireGuardDecision,
    constraints: &[GuardConstraint],
    resp_evaluation_id: &str,
    auth_evaluation_id: Option<&str>,
    config: &GuardAdapterConfig,
) -> Result<Option<GuardApprovalCorrelation>, GuardAdapterError> {
    match decision {
        WireGuardDecision::Allow => Ok(None),
        WireGuardDecision::Deny => {
            if !constraints.is_empty() {
                return Err(GuardAdapterError::MalformedResponse {
                    detail: String::from("constraints interdit sur décision Deny"),
                });
            }
            Ok(None)
        }
        WireGuardDecision::RequireApproval => {
            if constraints.is_empty() {
                return Ok(None);
            }
            if config.mapping_profile().profile_id() != APPROVAL_V1_PROFILE_ID {
                return Err(GuardAdapterError::MalformedResponse {
                    detail: String::from(
                        "constraints sur RequireApproval interdit hors profil approval_v1",
                    ),
                });
            }
            let [constraint] = constraints else {
                return Err(GuardAdapterError::MalformedResponse {
                    detail: String::from(
                        "une seule contrainte unleash.approval_v1.request attendue sur RequireApproval",
                    ),
                });
            };
            parse_approval_v1_correlation_constraint(
                constraint,
                resp_evaluation_id,
                auth_evaluation_id,
                config,
            )
            .map(Some)
        }
    }
}

fn parse_approval_v1_correlation_constraint(
    constraint: &GuardConstraint,
    resp_evaluation_id: &str,
    auth_evaluation_id: Option<&str>,
    config: &GuardAdapterConfig,
) -> Result<GuardApprovalCorrelation, GuardAdapterError> {
    if constraint.kind != APPROVAL_V1_CONSTRAINT_KIND
        || constraint.continuous
        || constraint.contradiction_group.is_some()
    {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from(
                "contrainte RequireApproval non autorisée (attendu unleash.approval_v1.request)",
            ),
        });
    }
    for (k, v) in &constraint.parameters {
        if !matches!(
            k.as_str(),
            "profile"
                | "approval_request_id"
                | "approval_digest"
                | "evaluation_id"
                | "tenant_id"
                | "subject_key"
                | "expires_at_ms"
                | "mission_id"
        ) {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("paramètre inconnu dans unleash.approval_v1.request"),
            });
        }
        ensure_no_response_secret("approval_v1.parameters", v, config)?;
    }
    if constraint.parameters.get("profile").map(String::as_str) != Some(APPROVAL_V1_PROFILE_ID) {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("profile invalide dans unleash.approval_v1.request"),
        });
    }
    let approval_request_id = constraint
        .parameters
        .get("approval_request_id")
        .filter(|id| !id.trim().is_empty() && id.as_str() == constraint.constraint_id.as_str())
        .ok_or_else(|| GuardAdapterError::MalformedResponse {
            detail: String::from(
                "approval_request_id absent ou discordant avec constraint_id dans unleash.approval_v1.request",
            ),
        })?
        .clone();
    let raw_digest = constraint
        .parameters
        .get("approval_digest")
        .filter(|d| d.starts_with("sha256:"))
        .ok_or_else(|| GuardAdapterError::MalformedResponse {
            detail: String::from(
                "approval_digest sha256:... absent dans unleash.approval_v1.request",
            ),
        })?;
    let approval_digest =
        Sha256Digest::from_str(raw_digest).map_err(|_| GuardAdapterError::MalformedResponse {
            detail: String::from("approval_digest malformé dans unleash.approval_v1.request"),
        })?;
    let corr_eval_id = constraint
        .parameters
        .get("evaluation_id")
        .map(String::as_str)
        .ok_or_else(|| GuardAdapterError::MalformedResponse {
            detail: String::from("evaluation_id absent dans unleash.approval_v1.request"),
        })?;
    if corr_eval_id != resp_evaluation_id && auth_evaluation_id != Some(corr_eval_id) {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("evaluation_id discordant dans unleash.approval_v1.request"),
        });
    }
    for req_key in ["tenant_id", "subject_key"] {
        if constraint
            .parameters
            .get(req_key)
            .is_none_or(|v| v.trim().is_empty())
        {
            return Err(GuardAdapterError::MalformedResponse {
                detail: format!("{req_key} absent dans unleash.approval_v1.request"),
            });
        }
    }
    let expires_at_ms = constraint
        .parameters
        .get("expires_at_ms")
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|&ts| ts > 0)
        .ok_or_else(|| GuardAdapterError::MalformedResponse {
            detail: String::from("expires_at_ms invalide dans unleash.approval_v1.request"),
        })?;
    Ok(GuardApprovalCorrelation {
        approval_request_id,
        approval_digest,
        expires_at_ms: TimestampMs::new(expires_at_ms),
    })
}

fn map_wire_decision_to_broker(
    decision: WireGuardDecision,
    evaluation_id: &str,
    request_id: &str,
    reason_code: String,
    reason_message: String,
    constraints: Vec<GuardConstraint>,
    expires_at_ms: Option<i64>,
) -> Result<GuardEvaluationResponse, GuardPortError> {
    let decision_ref =
        GuardDecisionRef::new(evaluation_id).map_err(|e| GuardPortError::MalformedResponse {
            detail: e.to_string(),
        })?;
    match decision {
        WireGuardDecision::Allow => Ok(GuardEvaluationResponse::Allow {
            decision_ref,
            constraints,
            expiry: expires_at_ms.map(TimestampMs::new),
        }),
        WireGuardDecision::Deny => Ok(GuardEvaluationResponse::Deny {
            reason_code,
            reason_detail: reason_message,
            decision_ref,
        }),
        WireGuardDecision::RequireApproval => {
            let approval_scope = derive_approval_scope_id(evaluation_id, request_id);
            Ok(GuardEvaluationResponse::RequireApproval {
                approval_scope,
                decision_ref,
                reason: reason_message,
            })
        }
    }
}

fn derive_approval_scope_id(evaluation_id: &str, request_id: &str) -> ApprovalScopeId {
    if let Ok(parsed) = ApprovalScopeId::from_str(evaluation_id) {
        return parsed;
    }
    let digest = Sha256::new()
        .chain_update(b"unleash.guard.approval_scope.v1:")
        .chain_update(evaluation_id.as_bytes())
        .chain_update(b":")
        .chain_update(request_id.as_bytes())
        .finalize();
    let mut bytes = [0_u8; 16];
    if let Some(src) = digest.get(..16) {
        bytes.copy_from_slice(src);
    }
    ApprovalScopeId::from_uuid(uuid::Builder::from_random_bytes(bytes).into_uuid())
}

fn precheck_broker_request(
    request: &BrokerGuardEvaluateRequest,
    config: &GuardAdapterConfig,
) -> Result<(), GuardAdapterError> {
    check_no_sensitive_text("verb", &request.verb)?;
    check_no_sensitive_text("principal_id", request.subject.principal_id.as_str())?;
    check_no_sensitive_text("cause_ref", &request.subject.cause_ref)?;
    if let Some(role) = &request.subject.role_version {
        check_no_sensitive_text("role_id", &role.role_id)?;
        if config.contains_secret_material(&role.role_id) {
            return Err(GuardAdapterError::SensitiveAttributeRejected {
                field: String::from("role_id"),
                reason: String::from("secret d'authentification détecté dans role_id"),
            });
        }
    }
    if let Some(skill) = &request.subject.skill_version {
        check_no_sensitive_text("skill_id", &skill.skill_id)?;
        if config.contains_secret_material(&skill.skill_id) {
            return Err(GuardAdapterError::SensitiveAttributeRejected {
                field: String::from("skill_id"),
                reason: String::from("secret d'authentification détecté dans skill_id"),
            });
        }
    }
    if config.contains_secret_material(&request.verb)
        || config.contains_secret_material(request.subject.principal_id.as_str())
        || config.contains_secret_material(&request.subject.cause_ref)
    {
        return Err(GuardAdapterError::SensitiveAttributeRejected {
            field: String::from("subject_or_verb"),
            reason: String::from("secret d'authentification détecté avant émission"),
        });
    }
    for (idx, resource) in request.resource_refs.iter().enumerate() {
        let field = format!("resource_ref_{idx}");
        check_no_sensitive_text(&field, resource)?;
        if config.contains_secret_material(resource) {
            return Err(GuardAdapterError::SensitiveAttributeRejected {
                field,
                reason: String::from("secret d'authentification détecté dans resource_refs"),
            });
        }
    }
    if let Some(prev_eval) = &request.previous_evaluation_id {
        check_no_sensitive_text("previous_evaluation_id", prev_eval)?;
        if config.contains_secret_material(prev_eval) {
            return Err(GuardAdapterError::SensitiveAttributeRejected {
                field: String::from("previous_evaluation_id"),
                reason: String::from(
                    "secret d'authentification détecté dans previous_evaluation_id",
                ),
            });
        }
    }
    if let Some(approval) = &request.approval_resolution {
        for (field, raw) in [
            (
                "previous_evaluation_id",
                approval.previous_evaluation_id.as_str(),
            ),
            ("approval_id", approval.approval_id.as_str()),
            ("approval_actor_id", approval.actor_id.as_str()),
        ] {
            check_no_sensitive_text(field, raw)?;
            if config.contains_secret_material(raw) {
                return Err(GuardAdapterError::SensitiveAttributeRejected {
                    field: String::from(field),
                    reason: String::from(
                        "secret d'authentification détecté dans approval_resolution",
                    ),
                });
            }
        }
        if let Some(note) = &approval.note {
            check_no_sensitive_text("approval_note", note)?;
            if config.contains_secret_material(note) {
                return Err(GuardAdapterError::SensitiveAttributeRejected {
                    field: String::from("approval_note"),
                    reason: String::from("secret d'authentification détecté dans approval_note"),
                });
            }
        }
    }
    Ok(())
}

fn sensitive_deny_response(
    action_id: ActionId,
    field: &str,
    reason: &str,
) -> Result<GuardEvaluationResponse, GuardPortError> {
    let decision_ref =
        GuardDecisionRef::new(format!("local-sensitive-deny:{action_id}")).map_err(|e| {
            GuardPortError::MalformedResponse {
                detail: e.to_string(),
            }
        })?;
    Ok(GuardEvaluationResponse::Deny {
        reason_code: String::from("SENSITIVE_GUARD_REQUEST"),
        reason_detail: format!("attribut sensible refusé avant émission ({field}) : {reason}"),
        decision_ref,
    })
}

impl GuardPort for HttpGuardAdapter {
    fn protocol_version(&self) -> &'static str {
        GUARD_PORT_PROTOCOL_VERSION
    }

    fn negotiate_capabilities(
        &self,
        request: NegotiateCapabilitiesRequest,
    ) -> BoxFuture<'_, Result<GuardCapabilities, GuardPortError>> {
        Box::pin(async move { self.negotiate_capabilities_inner(request).await })
    }

    fn check_health(&self) -> BoxFuture<'_, Result<GuardHealthReport, GuardPortError>> {
        Box::pin(async move {
            match self.probe_health_wire().await {
                Ok(resp) => {
                    let status = match resp.status {
                        WireHealthStatus::Healthy => GuardHealthStatus::Healthy,
                        WireHealthStatus::Degraded => GuardHealthStatus::Degraded,
                        WireHealthStatus::Unavailable => GuardHealthStatus::Unavailable,
                    };
                    let policy_revision =
                        resp.policy_version.parse::<u64>().ok().map(Revision::new);
                    let detail = sanitize_diagnostic_detail(
                        &format!(
                            "contract={} policy_version={}",
                            self.config.contract_version(),
                            resp.policy_version
                        ),
                        &self.config,
                    );
                    Ok(GuardHealthReport {
                        status,
                        protocol_version: resp.contract_version,
                        policy_revision,
                        checked_at_ms: TimestampMs::new(resp.checked_at_ms),
                        detail: Some(detail),
                    })
                }
                Err(err) => {
                    tracing::warn!(error = %err, "sonde santé AI-Guard en échec (fail-closed Unavailable)");
                    let detail = sanitize_diagnostic_detail(&err.to_string(), &self.config);
                    Ok(GuardHealthReport {
                        status: GuardHealthStatus::Unavailable,
                        protocol_version: self.config.contract_version().to_owned(),
                        policy_revision: None,
                        checked_at_ms: self.clock.now_ms(),
                        detail: Some(detail),
                    })
                }
            }
        })
    }

    fn evaluate_action<'a>(
        &'a self,
        request: &'a BrokerGuardEvaluateRequest,
    ) -> BoxFuture<'a, Result<GuardEvaluationResponse, GuardPortError>> {
        Box::pin(async move {
            if let Err(err) = precheck_broker_request(request, &self.config) {
                return match err {
                    GuardAdapterError::SensitiveAttributeRejected { field, reason } => {
                        sensitive_deny_response(request.action_id, &field, &reason)
                    }
                    other => Err(other.into_guard_port_error()),
                };
            }

            let request_id = self
                .next_request_id()
                .map_err(GuardAdapterError::into_guard_port_error)?;

            if self.active_eval_contract_version() == CONTRACT_VERSION_V1_1 {
                let wire_req = match GuardEvaluateRequestV1_1::from_broker_request(
                    request,
                    CONTRACT_VERSION_V1_1,
                    request_id,
                    self.config.mapping_profile().profile_id(),
                ) {
                    Ok(req) => req,
                    Err(GuardAdapterError::SensitiveAttributeRejected { field, reason }) => {
                        return sensitive_deny_response(request.action_id, &field, &reason);
                    }
                    Err(other) => return Err(other.into_guard_port_error()),
                };

                let wire_resp = match self.evaluate_v1_1_wire(&wire_req).await {
                    Ok(resp) => resp,
                    Err(GuardAdapterError::SensitiveAttributeRejected { field, reason }) => {
                        return sensitive_deny_response(request.action_id, &field, &reason);
                    }
                    Err(other) => return Err(other.into_guard_port_error()),
                };

                return map_wire_decision_to_broker(
                    wire_resp.decision,
                    &wire_resp.evaluation_id,
                    &wire_resp.request_id,
                    wire_resp.reason_code,
                    wire_resp.reason_message,
                    wire_resp.constraints,
                    wire_resp.expires_at_ms,
                );
            }

            let wire_req = match WireEvaluateRequest::from_broker_request(
                request,
                self.config.contract_version(),
                request_id,
                self.config.mapping_profile().profile_id(),
            ) {
                Ok(req) => req,
                Err(GuardAdapterError::SensitiveAttributeRejected { field, reason }) => {
                    return sensitive_deny_response(request.action_id, &field, &reason);
                }
                Err(other) => return Err(other.into_guard_port_error()),
            };

            let wire_resp = match self.evaluate_wire(&wire_req).await {
                Ok(resp) => resp,
                Err(GuardAdapterError::SensitiveAttributeRejected { field, reason }) => {
                    return sensitive_deny_response(request.action_id, &field, &reason);
                }
                Err(other) => return Err(other.into_guard_port_error()),
            };

            map_wire_decision_to_broker(
                wire_resp.decision,
                &wire_resp.evaluation_id,
                &wire_resp.request_id,
                wire_resp.reason_code,
                wire_resp.reason_message,
                wire_resp.constraints,
                wire_resp.expires_at_ms,
            )
        })
    }

    fn revoke_subject<'a>(
        &'a self,
        request: &'a GuardSubjectActionRequest,
    ) -> BoxFuture<'a, Result<GuardRevocationReceipt, GuardPortError>> {
        Box::pin(async move {
            self.ensure_cached_capability("RevokeSubject", |c| c.supports_revocation)?;
            self.revoke_subject_wire(request)
                .await
                .map_err(GuardAdapterError::into_guard_port_error)
        })
    }

    fn read_policy_summary(
        &self,
        _project_id: Option<ProjectId>,
    ) -> BoxFuture<'_, Result<GuardRemotePolicySummary, GuardPortError>> {
        Box::pin(async move {
            self.ensure_cached_capability("ReadPolicySummary", |c| c.supports_policy_summary)?;
            self.read_policy_summary_wire()
                .await
                .map_err(GuardAdapterError::into_guard_port_error)
        })
    }

    fn read_audit_reference<'a>(
        &'a self,
        _action_id: ActionId,
        decision_ref: Option<&'a GuardDecisionRef>,
    ) -> BoxFuture<'a, Result<GuardAuditReference, GuardPortError>> {
        Box::pin(async move {
            self.ensure_cached_capability("ReadAuditReference", |c| c.supports_audit_reference)?;
            let Some(dref) = decision_ref else {
                return Err(GuardPortError::Unavailable {
                    reason: String::from(
                        "référence de décision absente pour consulter l'audit AI-Guard",
                    ),
                });
            };
            self.read_audit_reference_wire(dref)
                .await
                .map_err(GuardAdapterError::into_guard_port_error)
        })
    }

    fn lookup_approval_correlation(
        &self,
        decision_ref: &GuardDecisionRef,
    ) -> Option<GuardApprovalCorrelation> {
        Self::lookup_approval_correlation(self, decision_ref.as_str())
    }

    fn lookup_approval_expires_at_ms(
        &self,
        decision_ref: &GuardDecisionRef,
    ) -> Option<TimestampMs> {
        Self::lookup_approval_expiry(self, decision_ref.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn guard_keeps_both_request_ids() -> Result<(), reqwest::Error> {
        use unleash_platform::logging::{TraceContext, scope_trace_context};

        let ctx = TraceContext::from_incoming(Some("req-ovpt-123"), None, None);
        let parent = ctx.traceparent();
        let client = reqwest::Client::builder().no_proxy().build()?;
        let request = scope_trace_context(ctx, async {
            with_request_ids(client.get("https://guard.invalid/v1/health"), "guard-123").build()
        })
        .await?;
        let header = |name: &str| request.headers().get(name).and_then(|v| v.to_str().ok());
        assert_eq!(header(HEADER_REQUEST_ID), Some("guard-123"));
        assert_eq!(header("traceparent"), Some(parent.as_str()));
        assert_eq!(header("x-request-id"), Some("req-ovpt-123"));
        Ok(())
    }

    #[test]
    fn endpoint_url_joins_cleanly_with_or_without_trailing_slash() {
        let cfg1 = GuardAdapterConfig::new("https://guard.internal:8443");
        let cfg2 = GuardAdapterConfig::new("https://guard.internal:8443/prefix/");
        assert!(cfg1.is_ok());
        assert!(cfg2.is_ok());
        if let (Ok(c1), Ok(c2)) = (cfg1, cfg2)
            && let (Ok(a1), Ok(a2)) = (HttpGuardAdapter::new(c1), HttpGuardAdapter::new(c2))
        {
            assert_eq!(
                a1.endpoint_url("evaluate").map(|u| u.to_string()),
                Ok(String::from("https://guard.internal:8443/v1/evaluate"))
            );
            assert_eq!(
                a2.endpoint_url("health").map(|u| u.to_string()),
                Ok(String::from("https://guard.internal:8443/prefix/v1/health"))
            );
            assert_eq!(
                a1.endpoint_segments(&["policy", "summary"])
                    .map(|u| u.to_string()),
                Ok(String::from(
                    "https://guard.internal:8443/v1/policy/summary"
                ))
            );
            assert_eq!(
                a1.endpoint_segments(&["audit", "audit:café/crème"])
                    .map(|u| u.to_string()),
                Ok(String::from(
                    "https://guard.internal:8443/v1/audit/audit:caf%C3%A9%2Fcr%C3%A8me"
                ))
            );
        }
    }
}

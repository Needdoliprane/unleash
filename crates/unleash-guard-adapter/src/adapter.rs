// SPDX-License-Identifier: Apache-2.0
//! Implémentation HTTP/HTTPS strictement fail-closed du port [`GuardPort`] (`F017`, `ADR-10`).

use core::fmt;
use std::collections::BTreeSet;
use std::str::FromStr as _;
use std::sync::Arc;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use secrecy::ExposeSecret as _;
use sha2::{Digest, Sha256};
use unleash_action_broker::{
    BoxFuture, GUARD_PORT_PROTOCOL_VERSION, GuardAuditReference, GuardCapabilities,
    GuardConstraint, GuardDecisionRef, GuardEvaluateRequest as BrokerGuardEvaluateRequest,
    GuardEvaluationResponse, GuardHealthReport, GuardHealthStatus, GuardMappingProfile, GuardPort,
    GuardPortError, GuardRemotePolicySummary, GuardRevocationReceipt, GuardSubjectActionRequest,
    NegotiateCapabilitiesRequest, SystemClockAndTimer,
};
use unleash_domain::{
    ActionId, ApprovalScopeId, ClockPort, IdGeneratorPort, ProjectId, Revision, TimestampMs,
};
use url::Url;
use zeroize::Zeroizing;

use crate::config::GuardAdapterConfig;
use crate::error::GuardAdapterError;
use crate::wire::{
    GuardEvaluateRequest as WireEvaluateRequest, GuardEvaluateResponse, GuardHealthResponse,
    MAX_WIRE_CONSTRAINTS, MAX_WIRE_STR_LEN, WireGuardDecision, WireHealthStatus,
    check_no_sensitive_text, sanitize_attributes,
};

const HEADER_CONTRACT_VERSION: &str = "x-unleash-guard-contract";
const HEADER_REQUEST_ID: &str = "x-unleash-request-id";
const MAX_OBSERVED_LEN: usize = 128;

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
        Ok(Self {
            config,
            client,
            clock: Arc::new(SystemClockAndTimer::new()),
            id_generator: None,
        })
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
        let req_builder = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body_json);

        tracing::debug!(
            action_id = %request.action_id,
            request_id = %request.request_id,
            schema_version = %request.schema_version,
            "évaluation AI-Guard HTTP sortante"
        );

        let text = self
            .send_and_read_bounded(req_builder, &request.request_id)
            .await?;

        let parsed = GuardEvaluateResponse::parse_strict(&text)?;

        // E4 : authentifier la réponse par HMAC avant d'interpréter schema_version, request_id ou sémantique.
        if let Some(key) = self.config.hmac_key_bytes() {
            parsed.verify_hmac(key)?;
        }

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
        validate_evaluate_response_semantics(&parsed, self.clock.now_ms())?;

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

        let text = self.send_and_read_bounded(req_builder, &request_id).await?;
        let parsed = GuardHealthResponse::parse_strict(&text)?;

        if let Some(key) = self.config.hmac_key_bytes() {
            parsed.verify_hmac(key)?;
        }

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

    fn endpoint_url(&self, leaf: &str) -> Result<Url, GuardAdapterError> {
        let mut url = self.config.endpoint().clone();
        {
            let mut segments =
                url.path_segments_mut()
                    .map_err(|()| GuardAdapterError::InvalidEndpoint {
                        reason: String::from("URL d'endpoint dépourvue de segments de chemin"),
                    })?;
            segments.pop_if_empty();
            segments.push("v1");
            segments.push(leaf);
        }
        Ok(url)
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

    async fn send_and_read_bounded(
        &self,
        mut req_builder: reqwest::RequestBuilder,
        request_id: &str,
    ) -> Result<String, GuardAdapterError> {
        req_builder = req_builder
            .header(ACCEPT, "application/json")
            .header(HEADER_CONTRACT_VERSION, self.config.contract_version())
            .header(HEADER_REQUEST_ID, request_id);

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
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                return Err(GuardAdapterError::Unauthorized {
                    reason: format!("statut HTTP {}", status.as_u16()),
                });
            }
            if status != StatusCode::OK {
                return Err(GuardAdapterError::Unavailable {
                    reason: format!("statut HTTP inattendu {}", status.as_u16()),
                });
            }

            validate_response_content_type(&response)?;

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
                return Err(GuardAdapterError::MalformedResponse {
                    detail: String::from("corps de réponse HTTP vide"),
                });
            }

            let text =
                String::from_utf8(body).map_err(|_| GuardAdapterError::MalformedResponse {
                    detail: String::from("corps de réponse HTTP non UTF-8"),
                })?;
            if text.trim().is_empty() {
                return Err(GuardAdapterError::MalformedResponse {
                    detail: String::from("corps de réponse HTTP blanc"),
                });
            }
            Ok(text)
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| GuardAdapterError::Timeout { timeout_ms })?
    }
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
) -> Result<(), GuardAdapterError> {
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
    if !matches!(resp.decision, WireGuardDecision::Allow) && !resp.constraints.is_empty() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("constraints interdit hors décision Allow"),
        });
    }
    validate_wire_constraints(&resp.constraints)?;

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
    Ok(())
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
        let profile = self.config.mapping_profile().clone();
        Box::pin(async move {
            if !request
                .supported_protocol_versions
                .iter()
                .any(|v| v == GUARD_PORT_PROTOCOL_VERSION)
            {
                return Err(GuardPortError::IncompatibleProtocol {
                    expected: String::from(GUARD_PORT_PROTOCOL_VERSION),
                    observed: sanitize_observed_version(
                        &request.supported_protocol_versions.join(","),
                    ),
                });
            }

            if request.requested_mapping_profile != profile {
                return Err(GuardPortError::UnsupportedCapability {
                    capability: format!(
                        "mapping_profile:{}",
                        request.requested_mapping_profile.profile_id()
                    ),
                    protocol_version: Some(String::from(GUARD_PORT_PROTOCOL_VERSION)),
                });
            }

            let supported_obligations = match &profile {
                GuardMappingProfile::NoneAccepted => BTreeSet::new(),
                GuardMappingProfile::Qualified {
                    supported_obligations,
                    ..
                } => supported_obligations.clone(),
            };

            Ok(GuardCapabilities {
                protocol_version: String::from(GUARD_PORT_PROTOCOL_VERSION),
                supports_remote_approval: profile.supports_remote_approval(),
                mapping_profile: profile,
                supports_suspend_resume: false,
                supports_execute_authorized_action: false,
                supports_remote_policy_write: false,
                supported_obligations,
            })
        })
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

            let decision_ref =
                GuardDecisionRef::new(wire_resp.evaluation_id.clone()).map_err(|e| {
                    GuardPortError::MalformedResponse {
                        detail: e.to_string(),
                    }
                })?;

            match wire_resp.decision {
                WireGuardDecision::Allow => Ok(GuardEvaluationResponse::Allow {
                    decision_ref,
                    constraints: wire_resp.constraints,
                    expiry: wire_resp.expires_at_ms.map(TimestampMs::new),
                }),
                WireGuardDecision::Deny => Ok(GuardEvaluationResponse::Deny {
                    reason_code: wire_resp.reason_code,
                    reason_detail: wire_resp.reason_message,
                    decision_ref,
                }),
                WireGuardDecision::RequireApproval => {
                    let approval_scope =
                        derive_approval_scope_id(&wire_resp.evaluation_id, &wire_resp.request_id);
                    Ok(GuardEvaluationResponse::RequireApproval {
                        approval_scope,
                        decision_ref,
                        reason: wire_resp.reason_message,
                    })
                }
            }
        })
    }

    fn revoke_subject<'a>(
        &'a self,
        _request: &'a GuardSubjectActionRequest,
    ) -> BoxFuture<'a, Result<GuardRevocationReceipt, GuardPortError>> {
        Box::pin(async {
            Err(GuardPortError::UnsupportedCapability {
                capability: String::from("RevokeSubject"),
                protocol_version: Some(String::from(GUARD_PORT_PROTOCOL_VERSION)),
            })
        })
    }

    fn read_policy_summary(
        &self,
        _project_id: Option<ProjectId>,
    ) -> BoxFuture<'_, Result<GuardRemotePolicySummary, GuardPortError>> {
        Box::pin(async {
            Err(GuardPortError::UnsupportedCapability {
                capability: String::from("ReadPolicySummary"),
                protocol_version: Some(String::from(GUARD_PORT_PROTOCOL_VERSION)),
            })
        })
    }

    fn read_audit_reference<'a>(
        &'a self,
        _action_id: ActionId,
        _decision_ref: Option<&'a GuardDecisionRef>,
    ) -> BoxFuture<'a, Result<GuardAuditReference, GuardPortError>> {
        Box::pin(async {
            Err(GuardPortError::UnsupportedCapability {
                capability: String::from("ReadAuditReference"),
                protocol_version: Some(String::from(GUARD_PORT_PROTOCOL_VERSION)),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        }
    }
}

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
    GuardDecisionRef, GuardEvaluateRequest as BrokerGuardEvaluateRequest, GuardEvaluationResponse,
    GuardHealthReport, GuardHealthStatus, GuardMappingProfile, GuardPort, GuardPortError,
    GuardRemotePolicySummary, GuardRevocationReceipt, GuardSubjectActionRequest,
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
    WireGuardDecision, WireHealthStatus, check_no_sensitive_text,
};

const HEADER_CONTRACT_VERSION: &str = "x-unleash-guard-contract";
const HEADER_REQUEST_ID: &str = "x-unleash-request-id";

/// Adaptateur HTTP/HTTPS versionné et strictement fail-closed implémentant [`GuardPort`].
///
/// - Ne suit aucune redirection (`Redirect::none()`), n'utilise aucun proxy (`.no_proxy()`),
///   n'effectue aucun retry automatique (`.retry(never())`).
/// - Valide avant tout envoi réseau l'endpoint, le schéma, l'absence de secrets ou marqueurs
///   sensibles, et vérifie au retour le statut HTTP exact (`200`), la taille bornée en streaming,
///   la syntaxe JSON sans clés dupliquées ni champs inconnus, `schema_version`, `request_id`
///   et la signature HMAC-SHA256 canonique RFC 8785 lorsqu'une clé est configurée.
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
    /// si le statut HTTP diffère de `200`, si le corps dépasse `max_response_bytes`, si le JSON
    /// ou le `request_id`/`schema_version` est invalide, ou si la signature HMAC échoue.
    ///
    /// # Cancellation safety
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
        if parsed.schema_version != self.config.contract_version() {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: self.config.contract_version().to_owned(),
                observed: parsed.schema_version,
            });
        }
        if parsed.request_id != request.request_id {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("request_id de réponse discordant"),
            });
        }
        validate_evaluate_response_semantics(&parsed)?;

        if let Some(key) = self.config.hmac_key_bytes() {
            parsed.verify_hmac(key)?;
        }

        Ok(parsed)
    }

    /// Sonde l'endpoint `GET /v1/health` selon le protocole fermé borné en temps et en octets.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] sur toute panne réseau, timeout, statut != `200`,
    /// dépassement de taille, JSON invalide ou version de contrat incompatible.
    ///
    /// # Cancellation safety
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

        if parsed.schema_version != self.config.contract_version() {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: self.config.contract_version().to_owned(),
                observed: parsed.schema_version,
            });
        }
        if parsed.contract_version != self.config.contract_version() {
            return Err(GuardAdapterError::IncompatibleProtocol {
                expected: self.config.contract_version().to_owned(),
                observed: parsed.contract_version,
            });
        }
        if parsed.policy_version.trim().is_empty() || parsed.checked_at_ms <= 0 {
            return Err(GuardAdapterError::MalformedResponse {
                detail: String::from("champs policy_version ou checked_at_ms invalides"),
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
        return Ok(());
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

fn validate_evaluate_response_semantics(
    resp: &GuardEvaluateResponse,
) -> Result<(), GuardAdapterError> {
    if resp.evaluation_id.trim().is_empty()
        || GuardDecisionRef::new(resp.evaluation_id.clone()).is_err()
    {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("evaluation_id vide ou invalide"),
        });
    }
    if resp.policy_version.trim().is_empty() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("policy_version vide"),
        });
    }
    if matches!(resp.decision, WireGuardDecision::Deny) && resp.reason_code.trim().is_empty() {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("reason_code obligatoire pour une décision Deny"),
        });
    }
    if resp.expires_at_ms.is_some_and(|ts| ts <= 0) {
        return Err(GuardAdapterError::MalformedResponse {
            detail: String::from("expires_at_ms invalide (doit être > 0)"),
        });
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
                    observed: request.supported_protocol_versions.join(","),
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
                    Ok(GuardHealthReport {
                        status,
                        protocol_version: resp.contract_version,
                        policy_revision,
                        checked_at_ms: TimestampMs::new(resp.checked_at_ms),
                        detail: Some(format!(
                            "contract={} policy_version={}",
                            self.config.contract_version(),
                            resp.policy_version
                        )),
                    })
                }
                Err(err) => {
                    tracing::warn!(error = %err, "sonde santé AI-Guard en échec (fail-closed Unavailable)");
                    Ok(GuardHealthReport {
                        status: GuardHealthStatus::Unavailable,
                        protocol_version: self.config.contract_version().to_owned(),
                        policy_revision: None,
                        checked_at_ms: self.clock.now_ms(),
                        detail: Some(err.to_string()),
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
            precheck_broker_request(request, &self.config)
                .map_err(GuardAdapterError::into_guard_port_error)?;

            let request_id = self
                .next_request_id()
                .map_err(GuardAdapterError::into_guard_port_error)?;
            let wire_req = WireEvaluateRequest::from_broker_request(
                request,
                self.config.contract_version(),
                request_id,
                self.config.mapping_profile().profile_id(),
            )
            .map_err(GuardAdapterError::into_guard_port_error)?;

            let wire_resp = self
                .evaluate_wire(&wire_req)
                .await
                .map_err(GuardAdapterError::into_guard_port_error)?;

            let decision_ref =
                GuardDecisionRef::new(wire_resp.evaluation_id.clone()).map_err(|e| {
                    GuardPortError::MalformedResponse {
                        detail: e.to_string(),
                    }
                })?;

            match wire_resp.decision {
                WireGuardDecision::Allow => Ok(GuardEvaluationResponse::Allow {
                    decision_ref,
                    constraints: Vec::new(),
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

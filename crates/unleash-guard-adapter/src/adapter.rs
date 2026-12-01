// SPDX-License-Identifier: Apache-2.0
//! Implémentation HTTP/HTTPS fail-closed de [`GuardPort`] (TDD red stub).

use core::fmt;
use std::sync::Arc;

use unleash_action_broker::{
    BoxFuture, GUARD_PORT_PROTOCOL_VERSION, GuardAuditReference, GuardCapabilities,
    GuardDecisionRef, GuardEvaluateRequest as BrokerGuardEvaluateRequest, GuardEvaluationResponse,
    GuardHealthReport, GuardHealthStatus, GuardPort, GuardPortError, GuardRemotePolicySummary,
    GuardRevocationReceipt, GuardSubjectActionRequest, NegotiateCapabilitiesRequest,
    SystemClockAndTimer,
};
use unleash_domain::{ActionId, ClockPort, IdGeneratorPort, ProjectId};

use crate::config::GuardAdapterConfig;
use crate::error::GuardAdapterError;
use crate::wire::{GuardEvaluateRequest as WireEvaluateRequest, GuardEvaluateResponse, GuardHealthResponse};

/// Adaptateur HTTP/HTTPS versionné et strictement fail-closed pour [`GuardPort`].
pub struct HttpGuardAdapter {
    config: GuardAdapterConfig,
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
    /// Construit l'adaptateur après validation stricte de `config`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si la configuration ou la construction TLS échoue.
    pub fn new(config: GuardAdapterConfig) -> Result<Self, GuardAdapterError> {
        config.validate()?;
        Ok(Self {
            config,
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

    /// Évalue une requête wire canonique auprès de `POST /v1/evaluate`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] en cas d'erreur de validation, réseau, timeout,
    /// statut non 200, taille dépassée, JSON invalide ou signature HMAC invalide.
    ///
    /// # Cancellation safety
    /// L'annulation abandonne la requête HTTP en cours sans déclencher de retry.
    pub async fn evaluate_wire(
        &self,
        _request: &WireEvaluateRequest,
    ) -> Result<GuardEvaluateResponse, GuardAdapterError> {
        Err(GuardAdapterError::Unavailable {
            reason: String::from("TDD red stub"),
        })
    }

    /// Sonde l'endpoint `GET /v1/health` selon le protocole strict fermé.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] sur toute anomalie réseau, protocole ou format.
    ///
    /// # Cancellation safety
    /// Sonde idempotente en lecture seule ; l'annulation interrompt simplement la requête.
    pub async fn probe_health_wire(&self) -> Result<GuardHealthResponse, GuardAdapterError> {
        Err(GuardAdapterError::Unavailable {
            reason: String::from("TDD red stub"),
        })
    }
}

impl GuardPort for HttpGuardAdapter {
    fn protocol_version(&self) -> &'static str {
        GUARD_PORT_PROTOCOL_VERSION
    }

    fn negotiate_capabilities(
        &self,
        _request: NegotiateCapabilitiesRequest,
    ) -> BoxFuture<'_, Result<GuardCapabilities, GuardPortError>> {
        Box::pin(async {
            Err(GuardPortError::Unavailable {
                reason: String::from("TDD red stub"),
            })
        })
    }

    fn check_health(&self) -> BoxFuture<'_, Result<GuardHealthReport, GuardPortError>> {
        let now = self.clock.now_ms();
        let version = self.config.contract_version().to_owned();
        Box::pin(async move {
            Ok(GuardHealthReport {
                status: GuardHealthStatus::Unavailable,
                protocol_version: version,
                policy_revision: None,
                checked_at_ms: now,
                detail: Some(String::from("TDD red stub")),
            })
        })
    }

    fn evaluate_action<'a>(
        &'a self,
        _request: &'a BrokerGuardEvaluateRequest,
    ) -> BoxFuture<'a, Result<GuardEvaluationResponse, GuardPortError>> {
        let _ = &self.id_generator;
        Box::pin(async {
            Err(GuardPortError::Unavailable {
                reason: String::from("TDD red stub"),
            })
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

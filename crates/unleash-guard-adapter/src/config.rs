// SPDX-License-Identifier: Apache-2.0
//! Configuration validée de l'adaptateur HTTP AI-Guard (TDD red stub).

use core::fmt;
use std::time::Duration;

use secrecy::SecretString;
use unleash_action_broker::{DEFAULT_EVALUATE_TIMEOUT_MS, GuardMappingProfile};
use url::Url;
use zeroize::Zeroizing;

use crate::error::GuardAdapterError;

/// Version par défaut du contrat wire AI-Guard.
pub const DEFAULT_CONTRACT_VERSION: &str = "unleash.guard.v1";

/// Taille maximale par défaut d'une réponse HTTP AI-Guard (64 Kio).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// Plafond maximal autorisé pour `max_response_bytes` (1 Mio).
pub const MAX_ALLOWED_RESPONSE_BYTES: usize = 1024 * 1024;

/// Configuration validée de [`crate::HttpGuardAdapter`].
#[derive(Clone)]
pub struct GuardAdapterConfig {
    endpoint: Url,
    allow_loopback_http: bool,
    contract_version: String,
    mapping_profile: GuardMappingProfile,
    timeout: Duration,
    connect_timeout: Duration,
    max_response_bytes: usize,
    bearer_token: Option<SecretString>,
    hmac_key: Option<Zeroizing<Vec<u8>>>,
}

impl fmt::Debug for GuardAdapterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuardAdapterConfig")
            .field("endpoint", &self.endpoint.as_str())
            .finish_non_exhaustive()
    }
}

impl fmt::Display for GuardAdapterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GuardAdapterConfig(endpoint={})", self.endpoint)
    }
}

/// Constructeur progressif de [`GuardAdapterConfig`].
#[derive(Clone)]
pub struct GuardAdapterConfigBuilder {
    endpoint: String,
    allow_loopback_http: bool,
    contract_version: String,
    mapping_profile: GuardMappingProfile,
    timeout: Duration,
    connect_timeout: Option<Duration>,
    max_response_bytes: usize,
    bearer_token: Option<SecretString>,
    hmac_key: Option<Zeroizing<Vec<u8>>>,
}

impl fmt::Debug for GuardAdapterConfigBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuardAdapterConfigBuilder")
            .finish_non_exhaustive()
    }
}

impl GuardAdapterConfigBuilder {
    /// Initialise un builder à partir de l'URL brute d'endpoint.
    #[must_use]
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            allow_loopback_http: false,
            contract_version: String::from(DEFAULT_CONTRACT_VERSION),
            mapping_profile: GuardMappingProfile::NoneAccepted,
            timeout: Duration::from_millis(DEFAULT_EVALUATE_TIMEOUT_MS),
            connect_timeout: None,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            bearer_token: None,
            hmac_key: None,
        }
    }

    /// Autorise `http://` uniquement sur loopback explicite pour les tests.
    #[must_use]
    pub const fn allow_loopback_http(mut self, allow: bool) -> Self {
        self.allow_loopback_http = allow;
        self
    }

    /// Épingle la version de contrat wire attendue.
    #[must_use]
    pub fn contract_version(mut self, version: impl Into<String>) -> Self {
        self.contract_version = version.into();
        self
    }

    /// Configure le profil de mapping des obligations.
    #[must_use]
    pub fn mapping_profile(mut self, profile: GuardMappingProfile) -> Self {
        self.mapping_profile = profile;
        self
    }

    /// Fixe le délai global d'évaluation et de sonde.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Fixe le délai de connexion TCP/TLS.
    #[must_use]
    pub const fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    /// Fixe le plafond en octets des réponses HTTP.
    #[must_use]
    pub const fn max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_bytes = max_bytes;
        self
    }

    /// Fixe le jeton Bearer protégé.
    #[must_use]
    pub fn bearer_token(mut self, token: SecretString) -> Self {
        self.bearer_token = Some(token);
        self
    }

    /// Fixe la clé HMAC-SHA256 à partir d'un [`SecretString`].
    #[must_use]
    pub fn hmac_key(mut self, key: SecretString) -> Self {
        use secrecy::ExposeSecret as _;
        self.hmac_key = Some(Zeroizing::new(key.expose_secret().as_bytes().to_vec()));
        self
    }

    /// Fixe la clé HMAC-SHA256 à partir d'octets bruts protégés.
    #[must_use]
    pub fn hmac_key_bytes(mut self, key: Vec<u8>) -> Self {
        self.hmac_key = Some(Zeroizing::new(key));
        self
    }

    /// Valide la configuration.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si la configuration ou l'endpoint est invalide.
    pub fn build(self) -> Result<GuardAdapterConfig, GuardAdapterError> {
        let _ = (
            &self.endpoint,
            self.allow_loopback_http,
            &self.contract_version,
            &self.mapping_profile,
            self.timeout,
            self.connect_timeout,
            self.max_response_bytes,
            &self.bearer_token,
            &self.hmac_key,
        );
        Err(GuardAdapterError::InvalidConfig {
            reason: String::from("TDD red stub"),
        })
    }
}

impl GuardAdapterConfig {
    /// Construit une configuration HTTPS stricte.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si l'endpoint n'est pas valide.
    pub fn new(endpoint: &str) -> Result<Self, GuardAdapterError> {
        Self::builder(endpoint).build()
    }

    /// Construit une configuration autorisant `http://` sur loopback explicite pour les tests.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si l'endpoint n'est pas valide ou n'est pas loopback.
    pub fn new_loopback_for_test(endpoint: &str) -> Result<Self, GuardAdapterError> {
        Self::builder(endpoint).allow_loopback_http(true).build()
    }

    /// Retourne un builder pour configurer l'adaptateur.
    #[must_use]
    pub fn builder(endpoint: impl Into<String>) -> GuardAdapterConfigBuilder {
        GuardAdapterConfigBuilder::new(endpoint)
    }

    /// Revalide la configuration courante.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] en cas d'anomalie.
    pub fn validate(&self) -> Result<(), GuardAdapterError> {
        let _ = (
            self.allow_loopback_http,
            &self.contract_version,
            &self.mapping_profile,
            self.timeout,
            self.connect_timeout,
            self.max_response_bytes,
            &self.bearer_token,
            &self.hmac_key,
        );
        Err(GuardAdapterError::InvalidConfig {
            reason: String::from("TDD red stub"),
        })
    }

    /// URL de base validée.
    #[must_use]
    pub const fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    /// Indique si `http://` loopback explicite de test est autorisé.
    #[must_use]
    pub const fn allow_loopback_http(&self) -> bool {
        self.allow_loopback_http
    }

    /// Version de contrat épinglée.
    #[must_use]
    pub fn contract_version(&self) -> &str {
        &self.contract_version
    }

    /// Profil de mapping des obligations configuré.
    #[must_use]
    pub const fn mapping_profile(&self) -> &GuardMappingProfile {
        &self.mapping_profile
    }

    /// Délai global configuré.
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Délai de connexion configuré.
    #[must_use]
    pub const fn connect_timeout(&self) -> Duration {
        self.connect_timeout
    }

    /// Plafond de lecture réponse en octets.
    #[must_use]
    pub const fn max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }

    /// Indique si un jeton Bearer est configuré.
    #[must_use]
    pub const fn has_bearer_token(&self) -> bool {
        self.bearer_token.is_some()
    }

    /// Indique si une clé HMAC est configurée.
    #[must_use]
    pub const fn has_hmac_key(&self) -> bool {
        self.hmac_key.is_some()
    }

    /// Vérifie si une chaîne contient un secret configuré dans cet adaptateur.
    #[must_use]
    pub fn contains_secret_material(&self, _text: &str) -> bool {
        false
    }
}

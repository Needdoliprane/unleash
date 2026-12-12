// SPDX-License-Identifier: Apache-2.0
//! Configuration validée et client HTTP durci de l'adaptateur AI-Guard (`REQ-SEC-003`, `REQ-SEC-008`).

use core::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use unleash_action_broker::{DEFAULT_EVALUATE_TIMEOUT_MS, GuardMappingProfile};
use unleash_protocol::is_forbidden_remote_ip;
use url::Url;
use zeroize::Zeroizing;

use crate::error::GuardAdapterError;

/// Version par défaut du contrat wire AI-Guard (`unleash.guard.v1`).
pub const DEFAULT_CONTRACT_VERSION: &str = "unleash.guard.v1";

/// Version étendue négociée du contrat wire AI-Guard (`unleash.guard.v1.1`, `ADR-25`).
pub const CONTRACT_VERSION_V1_1: &str = "unleash.guard.v1.1";

/// Identifiant du profil de mapping qualifiant `RequireApproval` (`unleash.guard_mapping.approval_v1`, `ADR-25`).
pub const APPROVAL_V1_PROFILE_ID: &str = "unleash.guard_mapping.approval_v1";

/// Délai par défaut d'évaluation et de sonde AI-Guard (2 000 ms).
pub const DEFAULT_TIMEOUT_MS: u64 = DEFAULT_EVALUATE_TIMEOUT_MS;

/// Taille maximale par défaut d'une réponse HTTP AI-Guard (64 Kio).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// Plafond maximal autorisé pour `max_response_bytes` (1 Mio).
pub const MAX_ALLOWED_RESPONSE_BYTES: usize = 1024 * 1024;

/// Plafond maximal autorisé pour le délai d'appel HTTP AI-Guard (60 s).
pub const MAX_ALLOWED_TIMEOUT_MS: u64 = 60_000;

/// Longueur minimale exigée pour une clé HMAC-SHA256 (16 octets / 128 bits).
pub const MIN_HMAC_KEY_BYTES: usize = 16;

/// Configuration validée et immuable de [`crate::HttpGuardAdapter`].
///
/// Les secrets (`bearer_token`, `hmac_key` et `client_identity_pem`) sont encapsulés avec
/// zéroïsation automatique à la libération et strictement masqués dans `Debug` et `Display`.
#[derive(Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Indicateurs indépendants de politique transport et contrat GuardPort"
)]
pub struct GuardAdapterConfig {
    endpoint: Url,
    allow_loopback_http: bool,
    require_mtls: bool,
    require_hmac_off_loopback: bool,
    contract_version: String,
    preferred_contract_version: Option<String>,
    allow_approval_v1: bool,
    mapping_profile: GuardMappingProfile,
    timeout: Duration,
    connect_timeout: Duration,
    max_response_bytes: usize,
    bearer_token: Option<SecretString>,
    hmac_key: Option<Zeroizing<Vec<u8>>>,
    hmac_key_id: Option<String>,
    previous_hmac_keys: Vec<(String, Zeroizing<Vec<u8>>)>,
    client_identity_pem: Option<Zeroizing<Vec<u8>>>,
    tls_root_certs_pem: Option<Vec<u8>>,
}

impl fmt::Debug for GuardAdapterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuardAdapterConfig")
            .field("endpoint", &self.endpoint.as_str())
            .field("allow_loopback_http", &self.allow_loopback_http)
            .field("require_mtls", &self.require_mtls)
            .field("require_hmac_off_loopback", &self.require_hmac_off_loopback)
            .field("contract_version", &self.contract_version)
            .field(
                "preferred_contract_version",
                &self.preferred_contract_version,
            )
            .field("allow_approval_v1", &self.allow_approval_v1)
            .field("mapping_profile", &self.mapping_profile)
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .field(
                "bearer_token",
                if self.bearer_token.is_some() {
                    &"[REDACTED]"
                } else {
                    &"<none>"
                },
            )
            .field(
                "hmac_key",
                if self.hmac_key.is_some() {
                    &"[REDACTED]"
                } else {
                    &"<none>"
                },
            )
            .field("hmac_key_id", &self.hmac_key_id)
            .field("previous_hmac_keys_count", &self.previous_hmac_keys.len())
            .field(
                "client_identity_pem",
                if self.client_identity_pem.is_some() {
                    &"[REDACTED]"
                } else {
                    &"<none>"
                },
            )
            .field("has_tls_root_certs", &self.tls_root_certs_pem.is_some())
            .finish()
    }
}

impl fmt::Display for GuardAdapterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "GuardAdapterConfig(endpoint={}, mtls={}, contract_version={}, timeout_ms={}, max_response_bytes={}, auth={}, hmac={}, client_id={})",
            self.endpoint,
            self.require_mtls,
            self.contract_version,
            self.timeout.as_millis(),
            self.max_response_bytes,
            if self.bearer_token.is_some() {
                "[REDACTED]"
            } else {
                "none"
            },
            if self.hmac_key.is_some() {
                "[REDACTED]"
            } else {
                "none"
            },
            if self.client_identity_pem.is_some() {
                "[REDACTED]"
            } else {
                "none"
            },
        )
    }
}

/// Constructeur progressif de [`GuardAdapterConfig`].
#[derive(Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Indicateurs indépendants de politique transport et contrat GuardPort"
)]
pub struct GuardAdapterConfigBuilder {
    endpoint: String,
    allow_loopback_http: bool,
    require_mtls: bool,
    require_hmac_off_loopback: bool,
    contract_version: String,
    preferred_contract_version: Option<String>,
    allow_approval_v1: bool,
    mapping_profile: GuardMappingProfile,
    timeout: Duration,
    connect_timeout: Option<Duration>,
    max_response_bytes: usize,
    bearer_token: Option<SecretString>,
    hmac_key: Option<Zeroizing<Vec<u8>>>,
    hmac_key_id: Option<String>,
    previous_hmac_keys: Vec<(String, Zeroizing<Vec<u8>>)>,
    client_identity_pem: Option<Zeroizing<Vec<u8>>>,
    tls_root_certs_pem: Option<Vec<u8>>,
}

impl fmt::Debug for GuardAdapterConfigBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuardAdapterConfigBuilder")
            .field("allow_loopback_http", &self.allow_loopback_http)
            .field("require_mtls", &self.require_mtls)
            .field("require_hmac_off_loopback", &self.require_hmac_off_loopback)
            .field("contract_version", &self.contract_version)
            .field(
                "preferred_contract_version",
                &self.preferred_contract_version,
            )
            .field("allow_approval_v1", &self.allow_approval_v1)
            .field("has_bearer_token", &self.bearer_token.is_some())
            .field("has_hmac_key", &self.hmac_key.is_some())
            .field("has_client_identity", &self.client_identity_pem.is_some())
            .field("has_tls_root_certs", &self.tls_root_certs_pem.is_some())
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
            require_mtls: false,
            require_hmac_off_loopback: false,
            contract_version: String::from(DEFAULT_CONTRACT_VERSION),
            preferred_contract_version: None,
            allow_approval_v1: false,
            mapping_profile: GuardMappingProfile::NoneAccepted,
            timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
            connect_timeout: None,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            bearer_token: None,
            hmac_key: None,
            hmac_key_id: None,
            previous_hmac_keys: Vec::new(),
            client_identity_pem: None,
            tls_root_certs_pem: None,
        }
    }

    /// Autorise `http://` uniquement sur loopback explicite pour les tests locaux.
    #[must_use]
    pub const fn allow_loopback_http(mut self, allow: bool) -> Self {
        self.allow_loopback_http = allow;
        self
    }

    /// Exige strictement mTLS (HTTPS + identité cliente PEM valide ; zéro repli TLS simple).
    #[must_use]
    pub const fn require_mtls(mut self, require: bool) -> Self {
        self.require_mtls = require;
        self
    }

    /// Exige strictement une clé HMAC lorsque l'endpoint AI-Guard est hors loopback (`AUD-X-011`).
    #[must_use]
    pub const fn require_hmac_off_loopback(mut self, require: bool) -> Self {
        self.require_hmac_off_loopback = require;
        self
    }

    /// Épingle la version de contrat wire attendue.
    #[must_use]
    pub fn contract_version(mut self, version: impl Into<String>) -> Self {
        self.contract_version = version.into();
        self
    }

    /// Définit la version de contrat préférée à négocier via `/v1/capabilities` (`unleash.guard.v1.1`).
    #[must_use]
    pub fn preferred_contract_version(mut self, version: impl Into<String>) -> Self {
        self.preferred_contract_version = Some(version.into());
        self
    }

    /// Active l'opt-in explicite au profil `unleash.guard_mapping.approval_v1` (`GuardPort v1.1`).
    #[must_use]
    pub const fn allow_approval_v1(mut self, allow: bool) -> Self {
        self.allow_approval_v1 = allow;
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
    #[expect(
        clippy::needless_pass_by_value,
        reason = "Prend possession du SecretString par cohérence avec bearer_token et limite sa durée de vie"
    )]
    pub fn hmac_key(mut self, key: SecretString) -> Self {
        self.hmac_key = Some(Zeroizing::new(key.expose_secret().as_bytes().to_vec()));
        self
    }

    /// Fixe la clé HMAC-SHA256 à partir d'octets bruts protégés.
    #[must_use]
    pub fn hmac_key_bytes(mut self, key: Vec<u8>) -> Self {
        self.hmac_key = Some(Zeroizing::new(key));
        self
    }

    /// Fixe la clé HMAC-SHA256 active avec son identifiant `kid` (`x-unleash-guard-key-id`, `PNC-G11`).
    #[must_use]
    pub fn hmac_key_with_id(mut self, key_id: impl Into<String>, key: impl Into<Vec<u8>>) -> Self {
        self.hmac_key_id = Some(key_id.into());
        self.hmac_key = Some(Zeroizing::new(key.into()));
        self
    }

    /// Ajoute une clé HMAC-SHA256 précédente associée à son `kid` pour la rotation sans coupure (`PNC-G11`).
    #[must_use]
    pub fn add_previous_hmac_key(
        mut self,
        key_id: impl Into<String>,
        key: impl Into<Vec<u8>>,
    ) -> Self {
        self.previous_hmac_keys
            .push((key_id.into(), Zeroizing::new(key.into())));
        self
    }

    /// Fixe l'identité cliente PEM (chaîne cert + clé privée) pour mTLS.
    #[must_use]
    pub fn client_identity_pem(mut self, pem: Vec<u8>) -> Self {
        self.client_identity_pem = Some(Zeroizing::new(pem));
        self
    }

    /// Ajoute un bundle de certificats CA PEM pour la vérification du pair AI-Guard.
    #[must_use]
    pub fn tls_root_certs_pem(mut self, pem: Vec<u8>) -> Self {
        self.tls_root_certs_pem = Some(pem);
        self
    }

    /// Valide tous les paramètres et construit la configuration.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::InvalidEndpoint`] ou [`GuardAdapterError::InvalidConfig`]
    /// si l'endpoint ou un paramètre viole les invariants de sécurité.
    pub fn build(self) -> Result<GuardAdapterConfig, GuardAdapterError> {
        let endpoint = validate_raw_endpoint(&self.endpoint, self.allow_loopback_http)?;
        let connect_timeout = self
            .connect_timeout
            .unwrap_or_else(|| self.timeout.min(Duration::from_secs(2)));
        let cfg = GuardAdapterConfig {
            endpoint,
            allow_loopback_http: self.allow_loopback_http,
            require_mtls: self.require_mtls,
            require_hmac_off_loopback: self.require_hmac_off_loopback,
            contract_version: self.contract_version.trim().to_owned(),
            preferred_contract_version: self
                .preferred_contract_version
                .map(|v| v.trim().to_owned()),
            allow_approval_v1: self.allow_approval_v1,
            mapping_profile: self.mapping_profile,
            timeout: self.timeout,
            connect_timeout,
            max_response_bytes: self.max_response_bytes,
            bearer_token: self.bearer_token,
            hmac_key: self.hmac_key,
            hmac_key_id: self.hmac_key_id.map(|k| k.trim().to_owned()),
            previous_hmac_keys: self
                .previous_hmac_keys
                .into_iter()
                .map(|(kid, key)| (kid.trim().to_owned(), key))
                .collect(),
            client_identity_pem: self.client_identity_pem,
            tls_root_certs_pem: self.tls_root_certs_pem,
        };
        cfg.validate()?;
        Ok(cfg)
    }
}

impl GuardAdapterConfig {
    /// Construit une configuration HTTPS stricte avec les bornes par défaut.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si l'endpoint n'est pas un endpoint HTTPS valide.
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

    /// Revalide la configuration courante (endpoint, délais, bornes et secrets).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::InvalidEndpoint`] ou [`GuardAdapterError::InvalidConfig`]
    /// si un invariant est violé.
    pub fn validate(&self) -> Result<(), GuardAdapterError> {
        validate_parsed_url(&self.endpoint, self.allow_loopback_http)?;

        if self.contract_version.is_empty()
            || self.contract_version.len() > 128
            || self.contract_version.bytes().any(|b| !b.is_ascii_graphic())
        {
            return Err(GuardAdapterError::InvalidConfig {
                reason: String::from("contract_version invalide ou vide"),
            });
        }

        if let Some(pref) = &self.preferred_contract_version
            && !matches!(
                pref.as_str(),
                DEFAULT_CONTRACT_VERSION | CONTRACT_VERSION_V1_1
            )
        {
            return Err(GuardAdapterError::InvalidConfig {
                reason: String::from(
                    "preferred_contract_version non supportée (attendu unleash.guard.v1 ou unleash.guard.v1.1)",
                ),
            });
        }

        if self.timeout.is_zero() || self.timeout > Duration::from_millis(MAX_ALLOWED_TIMEOUT_MS) {
            return Err(GuardAdapterError::InvalidConfig {
                reason: String::from("timeout hors bornes autorisées (1 ms ..= 60 000 ms)"),
            });
        }

        if self.connect_timeout.is_zero() || self.connect_timeout > self.timeout {
            return Err(GuardAdapterError::InvalidConfig {
                reason: String::from("connect_timeout doit être non nul et <= timeout"),
            });
        }

        if self.max_response_bytes == 0 || self.max_response_bytes > MAX_ALLOWED_RESPONSE_BYTES {
            return Err(GuardAdapterError::InvalidConfig {
                reason: String::from("max_response_bytes hors bornes autorisées (1 ..= 1 Mio)"),
            });
        }

        self.validate_auth_and_tls()
    }

    fn validate_auth_and_tls(&self) -> Result<(), GuardAdapterError> {
        if let Some(token) = &self.bearer_token {
            let raw = token.expose_secret();
            if raw.trim().is_empty() || raw.bytes().any(|b| b.is_ascii_control()) {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from("bearer_token vide ou porteur de caractères de contrôle"),
                });
            }
            let auth_header = Zeroizing::new(format!("Bearer {raw}"));
            if reqwest::header::HeaderValue::from_str(auth_header.as_str()).is_err() {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from("bearer_token incompatible avec l'en-tête Authorization"),
                });
            }
        }

        if let Some(key) = &self.hmac_key
            && key.len() < MIN_HMAC_KEY_BYTES
        {
            return Err(GuardAdapterError::InvalidConfig {
                reason: format!(
                    "hmac_key trop courte (minimum {MIN_HMAC_KEY_BYTES} octets requis)"
                ),
            });
        }
        self.validate_hmac_key_ring()?;

        if self.require_hmac_off_loopback
            && self.hmac_key.is_none()
            && self
                .endpoint
                .host_str()
                .is_none_or(|host| !is_strict_loopback_host(host))
        {
            return Err(GuardAdapterError::InvalidConfig {
                reason: String::from(
                    "hmac_key obligatoire pour tout endpoint AI-Guard hors loopback (AUD-X-011)",
                ),
            });
        }

        if self.require_mtls {
            if self.endpoint.scheme() != "https" {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from("mTLS exige strictement un endpoint HTTPS"),
                });
            }
            if self
                .client_identity_pem
                .as_ref()
                .is_none_or(|p| p.is_empty())
            {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from(
                        "mTLS activé mais aucune identité cliente PEM fournie (fail-closed)",
                    ),
                });
            }
        }

        if let Some(pem) = &self.client_identity_pem
            && (pem.is_empty() || reqwest::Identity::from_pem(pem.as_slice()).is_err())
        {
            return Err(GuardAdapterError::InvalidConfig {
                reason: String::from("identité cliente mTLS PEM invalide ou incomplète"),
            });
        }

        if let Some(ca_pem) = &self.tls_root_certs_pem {
            let certs = reqwest::Certificate::from_pem_bundle(ca_pem.as_slice()).map_err(|_| {
                GuardAdapterError::InvalidConfig {
                    reason: String::from("bundle CA TLS PEM invalide"),
                }
            })?;
            if certs.is_empty() {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from("bundle CA TLS PEM vide"),
                });
            }
        }

        Ok(())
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

    /// Version de contrat préférée lors de la négociation `/v1/capabilities`, si configurée.
    #[must_use]
    pub fn preferred_contract_version(&self) -> Option<&str> {
        self.preferred_contract_version.as_deref()
    }

    /// Indique si le basculement opt-in vers `GuardPort v1.1` (`approval_v1`) est activé.
    #[must_use]
    pub const fn allow_approval_v1(&self) -> bool {
        self.allow_approval_v1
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

    /// Délai de connexion TCP/TLS configuré.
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

    /// Indique si mTLS strict est exigé par cette configuration.
    #[must_use]
    pub const fn require_mtls(&self) -> bool {
        self.require_mtls
    }

    /// Indique si une identité cliente PEM est configurée.
    #[must_use]
    pub const fn has_client_identity(&self) -> bool {
        self.client_identity_pem.is_some()
    }

    /// Vérifie si `text` contient l'un des secrets configurés dans cet adaptateur.
    #[must_use]
    pub fn contains_secret_material(&self, text: &str) -> bool {
        if let Some(token) = &self.bearer_token {
            let s = token.expose_secret();
            if !s.is_empty() && text.contains(s) {
                return true;
            }
        }
        if let Some(key) = &self.hmac_key
            && key_material_in_text(key.as_slice(), text)
        {
            return true;
        }
        for (_, prev_key) in &self.previous_hmac_keys {
            if key_material_in_text(prev_key.as_slice(), text) {
                return true;
            }
        }
        if let Some(pem) = &self.client_identity_pem
            && let Ok(pem_str) = std::str::from_utf8(pem.as_slice())
            && let Some(priv_start) = pem_str.find("PRIVATE KEY-----")
            && let Some(priv_section) = pem_str.get(priv_start..)
            && let Some(first_body) = priv_section.lines().nth(1)
        {
            let trimmed = first_body.trim();
            if trimmed.len() >= 16 && text.contains(trimmed) {
                return true;
            }
        }
        false
    }

    pub(crate) const fn bearer_token(&self) -> Option<&SecretString> {
        self.bearer_token.as_ref()
    }

    pub(crate) fn hmac_key_bytes(&self) -> Option<&[u8]> {
        self.hmac_key.as_deref().map(Vec::as_slice)
    }

    /// Résout la ou les clés HMAC autorisées pour un identifiant `kid` (`x-unleash-guard-key-id`).
    ///
    /// - Si aucune clé HMAC n'est configurée : retourne un vecteur vide.
    /// - Si `kid` est fourni et que l'adaptateur connaît des identifiants `kid` (`hmac_key_id` ou
    ///   `previous_hmac_keys`), seule la clé correspondante est retournée ; tout `kid` inconnu
    ///   échoue en mode fail-closed (`InvalidSignature`, zéro repli).
    /// - Si `kid` est absent, la clé active puis les clés précédentes sont candidates.
    pub(crate) fn resolve_hmac_candidates<'a>(
        &'a self,
        kid: Option<&str>,
    ) -> Result<Vec<&'a [u8]>, GuardAdapterError> {
        let Some(active) = self.hmac_key_bytes() else {
            return Ok(Vec::new());
        };
        if let Some(raw_kid) = kid {
            let trimmed = raw_kid.trim();
            if !is_valid_hmac_key_id(trimmed) {
                return Err(GuardAdapterError::Unauthorized {
                    reason: String::from("en-tête x-unleash-guard-key-id (kid) invalide"),
                });
            }
            if self.hmac_key_id.as_deref() == Some(trimmed) {
                return Ok(vec![active]);
            }
            if let Some((_, prev)) = self.previous_hmac_keys.iter().find(|(id, _)| id == trimmed) {
                return Ok(vec![prev.as_slice()]);
            }
            if self.hmac_key_id.is_none() && self.previous_hmac_keys.is_empty() {
                return Ok(vec![active]);
            }
            return Err(GuardAdapterError::Unauthorized {
                reason: String::from(
                    "identifiant de clé HMAC (kid) inconnu ou non autorisé (fail-closed)",
                ),
            });
        }

        let mut candidates = Vec::with_capacity(1 + self.previous_hmac_keys.len());
        candidates.push(active);
        for (_, prev) in &self.previous_hmac_keys {
            candidates.push(prev.as_slice());
        }
        Ok(candidates)
    }

    fn validate_hmac_key_ring(&self) -> Result<(), GuardAdapterError> {
        let mut seen_kids = std::collections::BTreeSet::new();
        if let Some(kid) = &self.hmac_key_id {
            if self.hmac_key.is_none() {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from("hmac_key_id exige une hmac_key active"),
                });
            }
            if !is_valid_hmac_key_id(kid) {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from("hmac_key_id invalide (1..=64 ASCII [A-Za-z0-9._:-])"),
                });
            }
            seen_kids.insert(kid.as_str());
        }
        if !self.previous_hmac_keys.is_empty() && self.hmac_key.is_none() {
            return Err(GuardAdapterError::InvalidConfig {
                reason: String::from("previous_hmac_keys exige une hmac_key active"),
            });
        }
        for (kid, key) in &self.previous_hmac_keys {
            if !is_valid_hmac_key_id(kid) {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from("previous_hmac_keys contient un kid invalide"),
                });
            }
            if key.len() < MIN_HMAC_KEY_BYTES {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: format!(
                        "clé HMAC précédente trop courte (minimum {MIN_HMAC_KEY_BYTES} octets requis)"
                    ),
                });
            }
            if !seen_kids.insert(kid.as_str()) {
                return Err(GuardAdapterError::InvalidConfig {
                    reason: String::from("identifiant de clé HMAC (kid) dupliqué"),
                });
            }
        }
        Ok(())
    }

    pub(crate) fn build_http_client(&self) -> Result<reqwest::Client, GuardAdapterError> {
        self.validate()?;
        let is_https = self.endpoint.scheme() == "https";
        let mut builder = reqwest::Client::builder()
            .tls_backend_rustls()
            .https_only(is_https)
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .dns_resolver(Arc::new(GuardDnsResolver {
                require_loopback: !is_https,
            }))
            .connect_timeout(self.connect_timeout)
            .read_timeout(self.timeout)
            .timeout(self.timeout);

        if let Some(pem) = &self.client_identity_pem {
            let identity = reqwest::Identity::from_pem(pem.as_slice()).map_err(|_| {
                GuardAdapterError::InvalidConfig {
                    reason: String::from("échec de chargement de l'identité cliente mTLS PEM"),
                }
            })?;
            builder = builder.identity(identity);
        }

        if let Some(ca_pem) = &self.tls_root_certs_pem {
            let certs = reqwest::Certificate::from_pem_bundle(ca_pem.as_slice()).map_err(|_| {
                GuardAdapterError::InvalidConfig {
                    reason: String::from("échec de chargement du bundle CA PEM AI-Guard"),
                }
            })?;
            builder = builder.tls_certs_only(certs);
        }

        builder
            .build()
            .map_err(|_| GuardAdapterError::InvalidConfig {
                reason: String::from("échec de construction du client HTTP TLS rustls"),
            })
    }
}

#[derive(Debug, Clone, Copy)]
struct GuardDnsResolver {
    require_loopback: bool,
}

impl reqwest::dns::Resolve for GuardDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let require_loopback = self.require_loopback;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let trimmed = host.trim_start_matches('[').trim_end_matches(']');
            let candidates: Vec<SocketAddr> = if let Ok(ip) = trimmed.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else {
                tokio::net::lookup_host((trimmed, 0)).await?.collect()
            };
            if candidates.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    "AI-Guard endpoint DNS resolution returned no addresses",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            if require_loopback
                && candidates
                    .iter()
                    .any(|addr| !addr.ip().to_canonical().is_loopback())
            {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "HTTP loopback AI-Guard endpoint resolved to a non-loopback address",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let allowed: Vec<SocketAddr> = candidates
                .into_iter()
                .filter(|addr| !is_forbidden_remote_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "AI-Guard endpoint resolved to a forbidden IMDS/link-local/unspecified IP",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: reqwest::dns::Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

fn is_strict_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.eq_ignore_ascii_case("localhost")
        || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn validate_raw_endpoint(raw: &str, allow_loopback_http: bool) -> Result<Url, GuardAdapterError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("endpoint AI-Guard vide"),
        });
    }
    if trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("caractères de contrôle interdits dans l'endpoint"),
        });
    }
    if trimmed.contains('#') {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("fragment '#' interdit dans l'endpoint AI-Guard"),
        });
    }
    if trimmed.contains('?') {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("chaîne de requête '?' interdite dans l'endpoint AI-Guard"),
        });
    }
    let Some((_, after_scheme)) = trimmed.split_once("://") else {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("schéma d'endpoint absent ou invalide"),
        });
    };
    let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
    if authority.contains('@') {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("userinfo ('@') interdit dans l'endpoint AI-Guard"),
        });
    }

    let url = Url::parse(trimmed).map_err(|_| GuardAdapterError::InvalidEndpoint {
        reason: String::from("URL d'endpoint AI-Guard syntaxiquement invalide"),
    })?;
    validate_parsed_url(&url, allow_loopback_http)?;
    Ok(url)
}

fn validate_parsed_url(url: &Url, allow_loopback_http: bool) -> Result<(), GuardAdapterError> {
    if url.cannot_be_a_base() {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("URL AI-Guard hiérarchique requise"),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("userinfo interdit dans l'endpoint AI-Guard"),
        });
    }
    if url.fragment().is_some() || url.query().is_some() {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("fragment ou query interdit dans l'endpoint AI-Guard"),
        });
    }
    let Some(host) = url.host_str() else {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("hôte absent de l'endpoint AI-Guard"),
        });
    };
    if host.is_empty() {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("hôte vide dans l'endpoint AI-Guard"),
        });
    }
    if url.port() == Some(0) || url.port_or_known_default().is_none_or(|p| p == 0) {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("port TCP 0 interdit dans l'endpoint AI-Guard"),
        });
    }
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare_host.parse::<IpAddr>()
        && is_forbidden_remote_ip(ip)
    {
        return Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from(
                "adresse IP link-local/IMDS, non spécifiée ou multicast interdite dans l'endpoint AI-Guard",
            ),
        });
    }

    match url.scheme() {
        "https" => Ok(()),
        "http" if allow_loopback_http && is_strict_loopback_host(host) => Ok(()),
        "http" if allow_loopback_http => Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("HTTP interdit hors hôte loopback explicite"),
        }),
        "http" => Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("HTTPS obligatoire (flag loopback non activé)"),
        }),
        _ => Err(GuardAdapterError::InvalidEndpoint {
            reason: String::from("schéma d'endpoint non supporté (HTTPS requis)"),
        }),
    }
}

fn is_valid_hmac_key_id(kid: &str) -> bool {
    !kid.is_empty()
        && kid.len() <= 64
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

fn key_material_in_text(key: &[u8], text: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    if let Ok(key_str) = std::str::from_utf8(key)
        && !key_str.is_empty()
        && text.contains(key_str)
    {
        return true;
    }
    let hex_key = Zeroizing::new(hex::encode(key));
    text.contains(hex_key.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_validation_rejects_insecure_and_malformed_urls() {
        assert!(GuardAdapterConfig::new("https://guard.internal:8443").is_ok());
        assert!(GuardAdapterConfig::new("http://127.0.0.1:8080").is_err());
        assert!(GuardAdapterConfig::new_loopback_for_test("http://127.0.0.1:8080").is_ok());
        assert!(GuardAdapterConfig::new_loopback_for_test("http://[::1]:8080").is_ok());
        assert!(GuardAdapterConfig::new_loopback_for_test("http://localhost:8080").is_ok());
        assert!(GuardAdapterConfig::new_loopback_for_test("http://0.0.0.0:8080").is_err());
        assert!(GuardAdapterConfig::new_loopback_for_test("http://example.com:8080").is_err());
        assert!(GuardAdapterConfig::new("https://@guard.internal").is_err());
        assert!(GuardAdapterConfig::new("https://u:p@guard.internal").is_err());
        assert!(GuardAdapterConfig::new("https://guard.internal/#").is_err());
        assert!(GuardAdapterConfig::new("https://guard.internal?a=1").is_err());
        assert!(GuardAdapterConfig::new("https://guard.internal:0").is_err());
        assert!(GuardAdapterConfig::new("unix:///tmp/guard.sock").is_err());
        // SSRF / IMDS / link-local / unspecified / multicast literal IPs MUST be rejected fail-closed.
        assert!(GuardAdapterConfig::new("https://169.254.169.254:443").is_err());
        assert!(GuardAdapterConfig::new("https://[fe80::1]:443").is_err());
        assert!(GuardAdapterConfig::new("https://[::ffff:169.254.169.254]:443").is_err());
        assert!(GuardAdapterConfig::new("https://0.0.0.0:443").is_err());
        assert!(GuardAdapterConfig::new("https://[::]:443").is_err());
        assert!(GuardAdapterConfig::new("https://224.0.0.1:443").is_err());
    }

    #[test]
    fn config_rejects_short_hmac_keys_and_redacts_debug() {
        let empty_tok = GuardAdapterConfig::builder("https://guard.internal")
            .bearer_token(SecretString::from("   ".to_owned()))
            .build();
        assert!(empty_tok.is_err());

        let newline_tok = GuardAdapterConfig::builder("https://guard.internal")
            .bearer_token(SecretString::from("abc\r\nX-Inject: 1".to_owned()))
            .build();
        assert!(newline_tok.is_err());

        for short in [vec![], vec![0x42], vec![0x42; 15]] {
            let res = GuardAdapterConfig::builder("https://guard.internal")
                .hmac_key_bytes(short)
                .build();
            assert!(
                matches!(res, Err(GuardAdapterError::InvalidConfig { .. })),
                "clé HMAC < 16 octets doit être refusée"
            );
        }

        let cfg = GuardAdapterConfig::builder("https://guard.internal")
            .bearer_token(SecretString::from("unit-secret-bearer".to_owned()))
            .hmac_key(SecretString::from("unit-secret-hmac".to_owned()))
            .build();
        assert!(cfg.is_ok());
        if let Ok(c) = cfg {
            let dbg = format!("{c:?}");
            let disp = format!("{c}");
            assert!(!dbg.contains("unit-secret-bearer"));
            assert!(!dbg.contains("unit-secret-hmac"));
            assert!(!disp.contains("unit-secret-bearer"));
            assert!(!disp.contains("unit-secret-hmac"));
            assert!(c.contains_secret_material("header: unit-secret-bearer"));
            assert!(c.contains_secret_material("key=unit-secret-hmac"));
        }
    }

    #[test]
    fn mtls_config_rejects_missing_or_invalid_identity_and_non_https() {
        let missing_id = GuardAdapterConfig::builder("https://guard.internal:8443")
            .require_mtls(true)
            .build();
        assert!(matches!(
            missing_id,
            Err(GuardAdapterError::InvalidConfig { .. })
        ));

        let http_mtls = GuardAdapterConfig::builder("http://127.0.0.1:8443")
            .allow_loopback_http(true)
            .require_mtls(true)
            .client_identity_pem(b"not-valid-pem".to_vec())
            .build();
        assert!(matches!(
            http_mtls,
            Err(GuardAdapterError::InvalidConfig { .. })
        ));

        let bad_pem = GuardAdapterConfig::builder("https://guard.internal:8443")
            .require_mtls(true)
            .client_identity_pem(b"not-valid-pem".to_vec())
            .build();
        assert!(matches!(
            bad_pem,
            Err(GuardAdapterError::InvalidConfig { .. })
        ));

        let bad_ca = GuardAdapterConfig::builder("https://guard.internal:8443")
            .tls_root_certs_pem(b"not-a-cert".to_vec())
            .build();
        assert!(matches!(
            bad_ca,
            Err(GuardAdapterError::InvalidConfig { .. })
        ));
    }
}

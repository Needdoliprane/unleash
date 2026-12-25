// SPDX-License-Identifier: Apache-2.0
//! Client optionnel, opt-in et fail-closed pour `OpenBao` Transit KMS (`<env>-unleash-kek`,
//! rôles `transit-unleash-cloud` / `transit-unleash-airgap`).
//!
//! Fonctionnalités et garanties de sécurité :
//! - Activation strictement opt-in via `OPENBAO_TRANSIT_ADDR` : [`OpenBaoTransitConfig::from_env`]
//!   et [`OpenBaoTransitConfig::from_lookup`] retournent `Ok(None)` lorsque la variable est absente
//!   ou vide.
//! - Transport `HTTPS` strict uniquement (`TLS >= 1.2`, `rustls`, CA dédiée via `tls_certs_only`,
//!   `no_proxy`, `redirect::Policy::none()`, `retry::never()`, politique anti-SSRF partagée avec
//!   [`OvptDamEndpointPolicy`]).
//! - Validation stricte du nom de clé `^[a-z0-9][a-z0-9-]{0,63}$` et du préfixe `vault:v` sur tout
//!   ciphertext émis ou reçu.
//! - Authentification `Kubernetes` (`POST /v1/auth/kubernetes/login`) avec rechargement à chaud du
//!   `JWT` de compte de service depuis `sa_token_path`, jeton client encapsulé dans [`Zeroizing`],
//!   et ré-authentification automatique unique sur expiration/révocation `401`/`403`.
//! - Rédaction intégrale (`[REDACTED]`) dans `Debug`, `Display` et tous les messages
//!   [`ConnectorError`].

use core::fmt;
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::header::CONTENT_TYPE;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use url::Url;
use zeroize::{Zeroize, Zeroizing};

use crate::policy::HttpTimeouts;
use crate::providers::ovpt_dam::{DamDnsResolver, OvptDamEndpointPolicy};
use crate::types::ConnectorError;

/// Chemin standard du jeton `ServiceAccount` projeté dans un pod `Kubernetes`.
pub const DEFAULT_K8S_SA_TOKEN_PATH: &str = "/var/run/secrets/kubernetes.io/serviceaccount/token";

/// Préfixe obligatoire des ciphertexts `OpenBao` / `Vault` Transit (`vault:v<version>:...`).
pub const OPENBAO_TRANSIT_CIPHERTEXT_PREFIX: &str = "vault:v";

/// Plafond maximal de taille d'un plaintext soumis à `OpenBao` Transit (1 Mio).
pub const OPENBAO_TRANSIT_MAX_PLAINTEXT_BYTES: usize = 1024 * 1024;

/// Plafond maximal de taille d'une réponse HTTP `OpenBao` Transit (4 Mio).
pub const OPENBAO_TRANSIT_MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

const MAX_TRANSIT_CA_BYTES: usize = 256 * 1024;
const MAX_SA_TOKEN_BYTES: usize = 64 * 1024;
const MAX_TRANSIT_CONTEXT_BYTES: usize = 4096;
const MAX_TRANSIT_CIPHERTEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_TOKEN_BYTES: usize = 8192;
const VAULT_TOKEN_HEADER: &str = "X-Vault-Token";

/// Configuration validée et fail-closed du client `OpenBao` Transit KMS.
///
/// Tous les secrets (`static_token`, contenu CA) sont masqués dans `Debug` et `Display`.
#[derive(Clone)]
pub struct OpenBaoTransitConfig {
    endpoint: Url,
    key_name: String,
    k8s_role: Option<String>,
    sa_token_path: Option<PathBuf>,
    static_token: Option<Zeroizing<String>>,
    ca_cert_pem: Vec<u8>,
    endpoint_policy: OvptDamEndpointPolicy,
    timeouts: HttpTimeouts,
}

impl fmt::Debug for OpenBaoTransitConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenBaoTransitConfig")
            .field("endpoint", &self.endpoint.as_str())
            .field("key_name", &self.key_name)
            .field("k8s_role", &self.k8s_role)
            .field("sa_token_path", &self.sa_token_path)
            .field(
                "static_token",
                &if self.static_token.is_some() {
                    "[REDACTED]"
                } else {
                    "None"
                },
            )
            .field("ca_cert_pem", &"[REDACTED]")
            .field("endpoint_policy", &self.endpoint_policy)
            .field("timeouts", &self.timeouts)
            .finish()
    }
}

impl fmt::Display for OpenBaoTransitConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let auth_mode = if self.k8s_role.is_some() {
            "kubernetes"
        } else {
            "static_token"
        };
        write!(
            f,
            "OpenBaoTransitConfig(endpoint={}, key_name={}, auth={auth_mode}, credentials=[REDACTED])",
            self.endpoint, self.key_name
        )
    }
}

impl OpenBaoTransitConfig {
    /// Construit et valide en mode fail-closed une configuration `OpenBao` Transit KMS.
    ///
    /// Exactement un mode d'authentification doit être configuré :
    /// - soit `Kubernetes` Auth (`k8s_role: Some(...)` et `sa_token_path: Some(...)`, `static_token: None`),
    /// - soit jeton statique (`static_token: Some(...)`, `k8s_role: None`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::ScopeDenied`] si
    /// l'URL, `key_name`, le bundle CA PEM ou les paramètres d'authentification sont invalides.
    #[expect(
        clippy::too_many_arguments,
        reason = "constructeur explicite de tous les champs de OpenBaoTransitConfig"
    )]
    pub fn new(
        endpoint: impl AsRef<str>,
        key_name: impl Into<String>,
        k8s_role: Option<String>,
        sa_token_path: Option<PathBuf>,
        static_token: Option<Zeroizing<String>>,
        ca_cert_pem: Vec<u8>,
        endpoint_policy: OvptDamEndpointPolicy,
        timeouts: HttpTimeouts,
    ) -> Result<Self, ConnectorError> {
        let parsed_endpoint = endpoint_policy.validate_url(endpoint.as_ref())?;
        let key_name = key_name.into().trim().to_owned();
        validate_transit_key_name(&key_name)?;

        let ca_certs = reqwest::Certificate::from_pem_bundle(&ca_cert_pem).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "certificat CA PEM OpenBao Transit invalide ou illisible".to_owned(),
            }
        })?;
        if ca_certs.is_empty() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "bundle CA PEM OpenBao Transit vide".to_owned(),
            });
        }

        let k8s_role = k8s_role
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty());
        let static_token = static_token.map(|tok| Zeroizing::new(tok.trim().to_owned()));

        match (&k8s_role, &sa_token_path, &static_token) {
            (Some(role), Some(path), None) => {
                validate_k8s_role(role)?;
                validate_file_path_no_traversal(path, "OPENBAO_TRANSIT_SA_TOKEN_FILE")?;
            }
            (None, _, Some(token)) => {
                validate_vault_token(token)?;
            }
            (Some(_), _, Some(_)) => {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "configuration d'authentification OpenBao Transit ambiguë (choisir k8s_role ou static_token)"
                        .to_owned(),
                });
            }
            (Some(_), None, None) => {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "sa_token_path est obligatoire avec k8s_role pour OpenBao Transit"
                        .to_owned(),
                });
            }
            (None, _, None) => {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "aucune méthode d'authentification OpenBao Transit configurée"
                        .to_owned(),
                });
            }
        }

        Ok(Self {
            endpoint: parsed_endpoint,
            key_name,
            k8s_role,
            sa_token_path,
            static_token,
            ca_cert_pem,
            endpoint_policy,
            timeouts,
        })
    }

    /// Construit une configuration `OpenBao` Transit utilisant l'authentification `Kubernetes` JWT.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si l'un des paramètres ou le CA PEM échoue la validation.
    pub fn with_kubernetes_auth(
        endpoint: impl AsRef<str>,
        key_name: impl Into<String>,
        k8s_role: impl Into<String>,
        sa_token_path: impl Into<PathBuf>,
        ca_cert_pem: Vec<u8>,
        endpoint_policy: OvptDamEndpointPolicy,
        timeouts: HttpTimeouts,
    ) -> Result<Self, ConnectorError> {
        Self::new(
            endpoint,
            key_name,
            Some(k8s_role.into()),
            Some(sa_token_path.into()),
            None,
            ca_cert_pem,
            endpoint_policy,
            timeouts,
        )
    }

    /// Construit une configuration `OpenBao` Transit utilisant un jeton statique encapsulé dans [`Zeroizing`].
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si l'un des paramètres, le jeton ou le CA PEM échoue la validation.
    pub fn with_static_token(
        endpoint: impl AsRef<str>,
        key_name: impl Into<String>,
        static_token: Zeroizing<String>,
        ca_cert_pem: Vec<u8>,
        endpoint_policy: OvptDamEndpointPolicy,
        timeouts: HttpTimeouts,
    ) -> Result<Self, ConnectorError> {
        Self::new(
            endpoint,
            key_name,
            None,
            None,
            Some(static_token),
            ca_cert_pem,
            endpoint_policy,
            timeouts,
        )
    }

    /// Charge de manière opt-in la configuration `OpenBao` Transit depuis l'environnement.
    ///
    /// Retourne `Ok(None)` si `OPENBAO_TRANSIT_ADDR` est absent ou vide.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si `OPENBAO_TRANSIT_ADDR` est défini mais qu'une variable
    /// obligatoire (`OPENBAO_TRANSIT_KEY`, `OPENBAO_TRANSIT_ROLE`, `OPENBAO_TRANSIT_CA_FILE`)
    /// manque ou est invalide.
    pub fn from_env() -> Result<Option<Self>, ConnectorError> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Variante testable avec résolution d'environnement injectée.
    ///
    /// Retourne `Ok(None)` si `OPENBAO_TRANSIT_ADDR` n'est pas défini ou ne contient que des espaces.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] dès que `OPENBAO_TRANSIT_ADDR` est défini avec une configuration
    /// incomplète, non `https://`, SSRF ou un CA PEM invalide.
    pub fn from_lookup<F>(lookup: F) -> Result<Option<Self>, ConnectorError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let Some(endpoint_raw) = lookup("OPENBAO_TRANSIT_ADDR")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        else {
            return Ok(None);
        };

        let req_env = |key: &str| -> Result<String, ConnectorError> {
            lookup(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| ConnectorError::InvalidConfiguration {
                    reason: format!("variable d'environnement OpenBao Transit manquante : {key}"),
                })
        };

        let key_name = req_env("OPENBAO_TRANSIT_KEY")?;
        let k8s_role = req_env("OPENBAO_TRANSIT_ROLE")?;
        let ca_file_raw = req_env("OPENBAO_TRANSIT_CA_FILE")?;
        let sa_token_path = lookup("OPENBAO_TRANSIT_SA_TOKEN_FILE")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .map_or_else(|| PathBuf::from(DEFAULT_K8S_SA_TOKEN_PATH), PathBuf::from);

        let ca_path = PathBuf::from(ca_file_raw);
        let ca_bytes =
            read_bounded_regular_file(&ca_path, MAX_TRANSIT_CA_BYTES, "OPENBAO_TRANSIT_CA_FILE")?;

        let cfg = Self::with_kubernetes_auth(
            endpoint_raw,
            key_name,
            k8s_role,
            sa_token_path,
            ca_bytes.to_vec(),
            OvptDamEndpointPolicy::ClusterMtlsHttps,
            HttpTimeouts::default(),
        )?;
        Ok(Some(cfg))
    }

    /// URL `HTTPS` validée du serveur `OpenBao`.
    #[must_use]
    pub const fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    /// Nom de clé Transit validé (`^[a-z0-9][a-z0-9-]{0,63}$`).
    #[must_use]
    pub fn key_name(&self) -> &str {
        &self.key_name
    }

    /// Rôle `Kubernetes` Auth configuré le cas échéant.
    #[must_use]
    pub fn k8s_role(&self) -> Option<&str> {
        self.k8s_role.as_deref()
    }

    /// Chemin du fichier `JWT` de compte de service `Kubernetes`.
    #[must_use]
    pub fn sa_token_path(&self) -> Option<&Path> {
        self.sa_token_path.as_deref()
    }

    /// Politique réseau anti-SSRF active.
    #[must_use]
    pub const fn endpoint_policy(&self) -> OvptDamEndpointPolicy {
        self.endpoint_policy
    }

    /// Délais bornés HTTP configurés.
    #[must_use]
    pub const fn timeouts(&self) -> HttpTimeouts {
        self.timeouts
    }
}

struct CachedTransitToken {
    token: Zeroizing<String>,
    refresh_after: Option<Instant>,
}

/// Client `HTTPS` fail-closed pour `OpenBao` Transit KMS (`encrypt`, `decrypt`, `rewrap`).
///
/// Tous les jetons et plaintexts sont encapsulés dans [`Zeroizing`] et masqués (`[REDACTED]`)
/// dans `Debug`, `Display` et les erreurs retournées.
pub struct OpenBaoTransitClient {
    config: OpenBaoTransitConfig,
    client: reqwest::Client,
    cached_token: RwLock<Option<CachedTransitToken>>,
}

impl fmt::Debug for OpenBaoTransitClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenBaoTransitClient")
            .field("config", &self.config)
            .field("token", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl fmt::Display for OpenBaoTransitClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "OpenBaoTransitClient(endpoint={}, key_name={}, token=[REDACTED])",
            self.config.endpoint, self.config.key_name
        )
    }
}

#[derive(Serialize)]
struct K8sLoginRequest<'a> {
    role: &'a str,
    jwt: String,
}

impl Drop for K8sLoginRequest<'_> {
    fn drop(&mut self) {
        self.jwt.zeroize();
    }
}

#[derive(Serialize)]
struct TransitEncryptRequest {
    plaintext: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<String>,
}

impl Drop for TransitEncryptRequest {
    fn drop(&mut self) {
        self.plaintext.zeroize();
    }
}

#[derive(Serialize)]
struct TransitCiphertextRequest<'a> {
    ciphertext: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<String>,
}

#[derive(Deserialize)]
struct K8sLoginResponse {
    auth: Option<K8sLoginAuth>,
}

#[derive(Deserialize)]
struct K8sLoginAuth {
    client_token: String,
    #[serde(default)]
    lease_duration: u64,
}

impl Drop for K8sLoginAuth {
    fn drop(&mut self) {
        self.client_token.zeroize();
    }
}

#[derive(Deserialize)]
struct TransitCiphertextResponse {
    data: Option<TransitCiphertextData>,
}

#[derive(Deserialize)]
struct TransitCiphertextData {
    ciphertext: String,
}

#[derive(Deserialize)]
struct TransitPlaintextResponse {
    data: Option<TransitPlaintextData>,
}

#[derive(Deserialize)]
struct TransitPlaintextData {
    plaintext: String,
}

impl Drop for TransitPlaintextData {
    fn drop(&mut self) {
        self.plaintext.zeroize();
    }
}

impl OpenBaoTransitClient {
    /// Construit le client `OpenBao` Transit `HTTPS` (`rustls`, `TLS >= 1.2`, CA dédiée).
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si le bundle CA PEM ou le client `rustls`
    /// ne peut pas être initialisé.
    pub fn new(config: OpenBaoTransitConfig) -> Result<Self, ConnectorError> {
        let ca_certs =
            reqwest::Certificate::from_pem_bundle(&config.ca_cert_pem).map_err(|_| {
                ConnectorError::InvalidConfiguration {
                    reason: "échec de chargement du bundle CA OpenBao Transit".to_owned(),
                }
            })?;
        if ca_certs.is_empty() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "bundle CA OpenBao Transit vide".to_owned(),
            });
        }
        let allow_loopback_only = matches!(
            config.endpoint_policy,
            OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest
        );
        let client = reqwest::Client::builder()
            .tls_backend_rustls()
            .https_only(true)
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .dns_resolver(Arc::new(DamDnsResolver {
                allow_loopback_only,
            }))
            .tls_certs_only(ca_certs)
            .connect_timeout(Duration::from_millis(config.timeouts.connect_ms.max(1)))
            .read_timeout(Duration::from_millis(config.timeouts.read_ms.max(1)))
            .timeout(Duration::from_millis(config.timeouts.total_ms.max(1)))
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "échec de construction du client HTTPS rustls OpenBao Transit".to_owned(),
            })?;

        Ok(Self {
            config,
            client,
            cached_token: RwLock::new(None),
        })
    }

    /// Retourne la configuration validée associée à ce client.
    #[must_use]
    pub const fn config(&self) -> &OpenBaoTransitConfig {
        &self.config
    }

    /// Exécute une authentification `Kubernetes` (`POST /v1/auth/kubernetes/login`) en rechargeant
    /// à chaud le `JWT` depuis `sa_token_path` et met en cache le jeton client dans [`Zeroizing`].
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si le mode `Kubernetes` Auth n'est pas configuré, si le fichier
    /// `JWT` est illisible/vide ou si `OpenBao` refuse l'authentification.
    pub async fn login_kubernetes(&self) -> Result<(), ConnectorError> {
        let _ = self.login_kubernetes_inner().await?;
        Ok(())
    }

    /// Chiffre `plaintext` via `POST /v1/transit/encrypt/{key}` et exige un ciphertext `vault:v*`.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si l'entrée est invalide, si l'authentification/transport
    /// échoue ou si la réponse ne commence pas par `vault:v`.
    pub async fn encrypt(
        &self,
        plaintext: &[u8],
        context: Option<&[u8]>,
    ) -> Result<String, ConnectorError> {
        if plaintext.is_empty() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "plaintext OpenBao Transit vide refusé".to_owned(),
            });
        }
        if plaintext.len() > OPENBAO_TRANSIT_MAX_PLAINTEXT_BYTES {
            return Err(ConnectorError::PayloadTooLarge {
                max_bytes: OPENBAO_TRANSIT_MAX_PLAINTEXT_BYTES,
                actual_bytes: Some(plaintext.len()),
            });
        }
        let encoded_context = encode_optional_context(context)?;
        let req_payload = TransitEncryptRequest {
            plaintext: STANDARD.encode(plaintext),
            context: encoded_context,
        };

        let body_bytes = Zeroizing::new(serde_json::to_vec(&req_payload).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "échec de sérialisation de la requête encrypt OpenBao Transit".to_owned(),
            }
        })?);
        let path = format!("/v1/transit/encrypt/{}", self.config.key_name);
        let resp_bytes = self.post_transit_with_auth(&path, &body_bytes).await?;

        let parsed: TransitCiphertextResponse =
            serde_json::from_slice(&resp_bytes).map_err(|_| ConnectorError::ContractViolation {
                reason: "réponse JSON encrypt OpenBao Transit invalide".to_owned(),
            })?;
        let ciphertext =
            parsed
                .data
                .map(|d| d.ciphertext)
                .ok_or_else(|| ConnectorError::ContractViolation {
                    reason: "champ data.ciphertext absent de la réponse encrypt OpenBao Transit"
                        .to_owned(),
                })?;
        validate_transit_ciphertext(&ciphertext, true)?;
        Ok(ciphertext)
    }

    /// Déchiffre `ciphertext` (`vault:v*`) via `POST /v1/transit/decrypt/{key}` dans [`Zeroizing`].
    ///
    /// Échoue localement en mode fail-closed si `ciphertext` ne possède pas le préfixe `vault:v`.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si `ciphertext` est invalide, si l'appel échoue ou si la
    /// réponse base64 est corrompue.
    pub async fn decrypt(
        &self,
        ciphertext: &str,
        context: Option<&[u8]>,
    ) -> Result<Zeroizing<Vec<u8>>, ConnectorError> {
        validate_transit_ciphertext(ciphertext, false)?;
        let encoded_context = encode_optional_context(context)?;

        let req_payload = TransitCiphertextRequest {
            ciphertext,
            context: encoded_context,
        };

        let body_bytes = Zeroizing::new(serde_json::to_vec(&req_payload).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "échec de sérialisation de la requête decrypt OpenBao Transit".to_owned(),
            }
        })?);
        let path = format!("/v1/transit/decrypt/{}", self.config.key_name);
        let resp_bytes = self.post_transit_with_auth(&path, &body_bytes).await?;

        let parsed: TransitPlaintextResponse =
            serde_json::from_slice(&resp_bytes).map_err(|_| ConnectorError::ContractViolation {
                reason: "réponse JSON decrypt OpenBao Transit invalide".to_owned(),
            })?;
        let data = parsed
            .data
            .ok_or_else(|| ConnectorError::ContractViolation {
                reason: "champ data.plaintext absent de la réponse decrypt OpenBao Transit"
                    .to_owned(),
            })?;
        if data.plaintext.is_empty() {
            return Err(ConnectorError::ContractViolation {
                reason: "champ data.plaintext vide dans la réponse decrypt OpenBao Transit"
                    .to_owned(),
            });
        }
        let decoded = STANDARD.decode(data.plaintext.as_bytes()).map_err(|_| {
            ConnectorError::ContractViolation {
                reason: "plaintext base64 invalide dans la réponse decrypt OpenBao Transit"
                    .to_owned(),
            }
        })?;
        Ok(Zeroizing::new(decoded))
    }

    /// Ré-enveloppe `ciphertext` vers la dernière version de clé via `POST /v1/transit/rewrap/{key}`.
    ///
    /// Échoue localement en mode fail-closed si `ciphertext` ne possède pas le préfixe `vault:v`.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si `ciphertext` est invalide, si l'appel échoue ou si le
    /// ciphertext retourné ne commence pas par `vault:v`.
    pub async fn rewrap(
        &self,
        ciphertext: &str,
        context: Option<&[u8]>,
    ) -> Result<String, ConnectorError> {
        validate_transit_ciphertext(ciphertext, false)?;
        let encoded_context = encode_optional_context(context)?;

        let req_payload = TransitCiphertextRequest {
            ciphertext,
            context: encoded_context,
        };

        let body_bytes = Zeroizing::new(serde_json::to_vec(&req_payload).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "échec de sérialisation de la requête rewrap OpenBao Transit".to_owned(),
            }
        })?);
        let path = format!("/v1/transit/rewrap/{}", self.config.key_name);
        let resp_bytes = self.post_transit_with_auth(&path, &body_bytes).await?;

        let parsed: TransitCiphertextResponse =
            serde_json::from_slice(&resp_bytes).map_err(|_| ConnectorError::ContractViolation {
                reason: "réponse JSON rewrap OpenBao Transit invalide".to_owned(),
            })?;
        let new_ciphertext =
            parsed
                .data
                .map(|d| d.ciphertext)
                .ok_or_else(|| ConnectorError::ContractViolation {
                    reason: "champ data.ciphertext absent de la réponse rewrap OpenBao Transit"
                        .to_owned(),
                })?;
        validate_transit_ciphertext(&new_ciphertext, true)?;
        Ok(new_ciphertext)
    }

    fn build_endpoint_url(&self, relative_path: &str) -> Result<Url, ConnectorError> {
        let base_trimmed = self.config.endpoint.as_str().trim_end_matches('/');
        let rel_trimmed = relative_path.trim_start_matches('/');
        let full = format!("{base_trimmed}/{rel_trimmed}");
        self.config.endpoint_policy.validate_url(&full)
    }

    fn uses_kubernetes_auth(&self) -> bool {
        self.config.k8s_role.is_some() && self.config.sa_token_path.is_some()
    }

    async fn obtain_token(&self) -> Result<Zeroizing<String>, ConnectorError> {
        if self.uses_kubernetes_auth() {
            {
                let guard = self.cached_token.read().await;
                if let Some(ref entry) = *guard
                    && entry
                        .refresh_after
                        .is_none_or(|deadline| Instant::now() < deadline)
                {
                    return Ok(entry.token.clone());
                }
            }
            return self.login_kubernetes_inner().await;
        }
        self.config
            .static_token
            .clone()
            .ok_or_else(|| ConnectorError::InvalidConfiguration {
                reason: "aucun jeton OpenBao Transit disponible".to_owned(),
            })
    }

    async fn login_kubernetes_inner(&self) -> Result<Zeroizing<String>, ConnectorError> {
        let Some(ref role) = self.config.k8s_role else {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "authentification Kubernetes non configurée pour OpenBao Transit"
                    .to_owned(),
            });
        };
        let Some(ref sa_path) = self.config.sa_token_path else {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "sa_token_path manquant pour l'authentification Kubernetes OpenBao Transit"
                    .to_owned(),
            });
        };

        let jwt_raw = read_bounded_regular_file(
            sa_path,
            MAX_SA_TOKEN_BYTES,
            "OPENBAO_TRANSIT_SA_TOKEN_FILE",
        )?;
        let jwt_str = std::str::from_utf8(&jwt_raw)
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "jeton Kubernetes SA non UTF-8".to_owned(),
            })?
            .trim();
        if jwt_str.is_empty() || jwt_str.bytes().any(|b| b.is_ascii_control()) {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "jeton Kubernetes SA vide ou invalide".to_owned(),
            });
        }

        let login_payload = K8sLoginRequest {
            role,
            jwt: jwt_str.to_owned(),
        };
        let body_bytes = Zeroizing::new(serde_json::to_vec(&login_payload).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "échec de sérialisation de la requête login Kubernetes OpenBao".to_owned(),
            }
        })?);

        let url = self.build_endpoint_url("/v1/auth/kubernetes/login")?;
        let (status, resp_bytes) = self.send_post_json(url, None, &body_bytes).await?;
        if status != 200 {
            return Err(classify_openbao_error(status, true));
        }

        let parsed: K8sLoginResponse =
            serde_json::from_slice(&resp_bytes).map_err(|_| ConnectorError::ContractViolation {
                reason: "réponse JSON login Kubernetes OpenBao invalide".to_owned(),
            })?;
        let auth = parsed
            .auth
            .ok_or_else(|| ConnectorError::ContractViolation {
                reason: "objet auth absent de la réponse login Kubernetes OpenBao".to_owned(),
            })?;
        let client_token = Zeroizing::new(auth.client_token.trim().to_owned());
        validate_vault_token(&client_token)?;

        let refresh_after = if auth.lease_duration > 0 {
            let safe_secs = (auth.lease_duration.saturating_mul(3) / 4).max(1);
            Some(Instant::now() + Duration::from_secs(safe_secs))
        } else {
            None
        };

        {
            let mut guard = self.cached_token.write().await;
            *guard = Some(CachedTransitToken {
                token: client_token.clone(),
                refresh_after,
            });
        }
        Ok(client_token)
    }

    async fn post_transit_with_auth(
        &self,
        relative_path: &str,
        body_bytes: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, ConnectorError> {
        let url = self.build_endpoint_url(relative_path)?;
        let token = self.obtain_token().await?;
        let (status, resp_bytes) = self
            .send_post_json(url.clone(), Some(&token), body_bytes)
            .await?;

        if status == 200 {
            return Ok(resp_bytes);
        }

        // En mode Kubernetes Auth, un 401/403 déclenche une unique ré-authentification à chaud.
        if (status == 401 || status == 403) && self.uses_kubernetes_auth() {
            {
                let mut guard = self.cached_token.write().await;
                *guard = None;
            }
            let fresh_token = self.login_kubernetes_inner().await?;
            let (retry_status, retry_bytes) = self
                .send_post_json(url, Some(&fresh_token), body_bytes)
                .await?;
            if retry_status == 200 {
                return Ok(retry_bytes);
            }
            return Err(classify_openbao_error(retry_status, false));
        }

        Err(classify_openbao_error(status, false))
    }

    async fn send_post_json(
        &self,
        url: Url,
        vault_token: Option<&Zeroizing<String>>,
        body_bytes: &[u8],
    ) -> Result<(u16, Zeroizing<Vec<u8>>), ConnectorError> {
        let mut req_builder = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body_bytes.to_vec());
        if let Some(tok) = vault_token {
            req_builder = req_builder.header(VAULT_TOKEN_HEADER, tok.as_str());
        }
        let req = req_builder
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "échec de construction de la requête HTTPS OpenBao Transit".to_owned(),
            })?;

        let response =
            self.client
                .execute(req)
                .await
                .map_err(|err| ConnectorError::TransportUnavailable {
                    reason: sanitize_openbao_reqwest_error(&err),
                })?;

        let status = response.status();
        if status.is_redirection() {
            return Err(ConnectorError::ContractViolation {
                reason: format!(
                    "redirection HTTP {} refusée sur OpenBao Transit",
                    status.as_u16()
                ),
            });
        }

        let body = read_bounded_openbao_response(response).await?;
        Ok((status.as_u16(), body))
    }
}

fn validate_transit_key_name(key_name: &str) -> Result<(), ConnectorError> {
    let bytes = key_name.as_bytes();
    let Some(&first) = bytes.first() else {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "nom de clé OpenBao Transit vide".to_owned(),
        });
    };
    let valid_first = first.is_ascii_lowercase() || first.is_ascii_digit();
    let valid_rest = bytes
        .get(1..)
        .unwrap_or(&[])
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if bytes.len() > 64 || !valid_first || !valid_rest {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "nom de clé OpenBao Transit invalide (attendu ^[a-z0-9][a-z0-9-]{0,63}$)"
                .to_owned(),
        });
    }
    Ok(())
}

fn validate_k8s_role(role: &str) -> Result<(), ConnectorError> {
    if role.is_empty()
        || role.len() > 128
        || !role
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "rôle Kubernetes OpenBao Transit invalide".to_owned(),
        });
    }
    Ok(())
}

fn validate_vault_token(token: &str) -> Result<(), ConnectorError> {
    if token.is_empty()
        || token.len() > MAX_TOKEN_BYTES
        || token.bytes().any(|b| !b.is_ascii_graphic())
    {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "jeton OpenBao Transit vide ou invalide".to_owned(),
        });
    }
    Ok(())
}

fn validate_file_path_no_traversal(path: &Path, label: &str) -> Result<(), ConnectorError> {
    if path.as_os_str().is_empty() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(ConnectorError::InvalidConfiguration {
            reason: format!("chemin invalide ou contenant '..' pour {label}"),
        });
    }
    Ok(())
}

fn validate_transit_ciphertext(ciphertext: &str, from_server: bool) -> Result<(), ConnectorError> {
    let make_err = || {
        if from_server {
            ConnectorError::ContractViolation {
                reason: "ciphertext retourné par OpenBao Transit invalide (préfixe vault:v requis)"
                    .to_owned(),
            }
        } else {
            ConnectorError::InvalidConfiguration {
                reason: "ciphertext OpenBao Transit invalide (préfixe vault:v requis)".to_owned(),
            }
        }
    };

    if ciphertext.is_empty()
        || ciphertext.len() > MAX_TRANSIT_CIPHERTEXT_BYTES
        || ciphertext
            .bytes()
            .any(|b| !b.is_ascii_graphic() || b.is_ascii_control())
    {
        return Err(make_err());
    }
    let Some(after_prefix) = ciphertext.strip_prefix(OPENBAO_TRANSIT_CIPHERTEXT_PREFIX) else {
        return Err(make_err());
    };
    let Some((version_str, payload)) = after_prefix.split_once(':') else {
        return Err(make_err());
    };
    if version_str.is_empty()
        || !version_str.bytes().all(|b| b.is_ascii_digit())
        || version_str.parse::<u64>().ok().is_none_or(|v| v == 0)
        || payload.is_empty()
    {
        return Err(make_err());
    }
    Ok(())
}

fn encode_optional_context(context: Option<&[u8]>) -> Result<Option<String>, ConnectorError> {
    let Some(ctx) = context else {
        return Ok(None);
    };
    if ctx.is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "contexte OpenBao Transit vide refusé (passer None si absent)".to_owned(),
        });
    }
    if ctx.len() > MAX_TRANSIT_CONTEXT_BYTES {
        return Err(ConnectorError::PayloadTooLarge {
            max_bytes: MAX_TRANSIT_CONTEXT_BYTES,
            actual_bytes: Some(ctx.len()),
        });
    }
    Ok(Some(STANDARD.encode(ctx)))
}

fn read_bounded_regular_file(
    path: &Path,
    max_bytes: usize,
    label: &str,
) -> Result<Zeroizing<Vec<u8>>, ConnectorError> {
    validate_file_path_no_traversal(path, label)?;
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);

    for attempt in 0..2 {
        let resolved = match fs::canonicalize(path) {
            Ok(resolved) => resolved,
            Err(err) if attempt == 0 && err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: format!("fichier requis introuvable ou illisible : {label}"),
                });
            }
        };
        let meta = match fs::metadata(&resolved) {
            Ok(meta) => meta,
            Err(err) if attempt == 0 && err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: format!("métadonnées illisibles pour {label}"),
                });
            }
        };
        if !meta.is_file() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!("fichier non régulier refusé pour {label}"),
            });
        }
        if meta.len() == 0 {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!("fichier vide refusé pour {label}"),
            });
        }
        if meta.len() > max_u64 {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!("fichier trop volumineux (> {max_bytes} octets) pour {label}"),
            });
        }

        let file = match fs::File::open(&resolved) {
            Ok(file) => file,
            Err(err) if attempt == 0 && err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: format!("échec d'ouverture du fichier : {label}"),
                });
            }
        };
        let opened_meta = file
            .metadata()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: format!("métadonnées du descripteur illisibles pour {label}"),
            })?;
        if !opened_meta.is_file() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!("fichier non régulier refusé pour {label}"),
            });
        }

        let mut content = Zeroizing::new(Vec::new());
        file.take(max_u64.saturating_add(1))
            .read_to_end(&mut content)
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: format!("échec de lecture du fichier : {label}"),
            })?;
        if content.is_empty() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!("fichier vide refusé pour {label}"),
            });
        }
        if content.len() > max_bytes {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!("fichier trop volumineux (> {max_bytes} octets) pour {label}"),
            });
        }
        return Ok(content);
    }

    Err(ConnectorError::InvalidConfiguration {
        reason: format!("échec de lecture bornée pour {label}"),
    })
}

async fn read_bounded_openbao_response(
    mut response: reqwest::Response,
) -> Result<Zeroizing<Vec<u8>>, ConnectorError> {
    if let Some(declared) = response.content_length() {
        let max_u64 = u64::try_from(OPENBAO_TRANSIT_MAX_RESPONSE_BYTES).unwrap_or(u64::MAX);
        if declared > max_u64 {
            return Err(ConnectorError::PayloadTooLarge {
                max_bytes: OPENBAO_TRANSIT_MAX_RESPONSE_BYTES,
                actual_bytes: usize::try_from(declared).ok(),
            });
        }
    }
    let mut out = Zeroizing::new(Vec::new());
    loop {
        let maybe_chunk =
            response
                .chunk()
                .await
                .map_err(|err| ConnectorError::TransportUnavailable {
                    reason: sanitize_openbao_reqwest_error(&err),
                })?;
        let Some(chunk) = maybe_chunk else {
            break;
        };
        if out.len().saturating_add(chunk.len()) > OPENBAO_TRANSIT_MAX_RESPONSE_BYTES {
            return Err(ConnectorError::PayloadTooLarge {
                max_bytes: OPENBAO_TRANSIT_MAX_RESPONSE_BYTES,
                actual_bytes: Some(out.len().saturating_add(chunk.len())),
            });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn sanitize_openbao_reqwest_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "délai réseau OpenBao Transit dépassé".to_owned()
    } else if err.is_connect() {
        "échec de connexion TLS vers OpenBao Transit".to_owned()
    } else if err.is_body() || err.is_decode() {
        "flux HTTP OpenBao Transit interrompu ou tronqué".to_owned()
    } else {
        "erreur transport HTTPS vers OpenBao Transit".to_owned()
    }
}

fn classify_openbao_error(status: u16, is_login: bool) -> ConnectorError {
    match status {
        401 | 403 if is_login => ConnectorError::Unauthorized {
            reason: format!("authentification Kubernetes OpenBao Transit refusée (HTTP {status})"),
        },
        401 => ConnectorError::Unauthorized {
            reason: "jeton OpenBao Transit refusé (HTTP 401)".to_owned(),
        },
        403 => ConnectorError::AccessRevoked {
            reason: "accès OpenBao Transit refusé (HTTP 403)".to_owned(),
        },
        404 => ConnectorError::NotFound {
            resource: "openbao-transit-key".to_owned(),
        },
        429 => ConnectorError::RateLimited {
            retry_after_ms: None,
        },
        400 => ConnectorError::ContractViolation {
            reason: "requête OpenBao Transit rejetée (HTTP 400)".to_owned(),
        },
        500..=599 => ConnectorError::TransportUnavailable {
            reason: format!("indisponibilité OpenBao Transit (HTTP {status})"),
        },
        other => ConnectorError::ContractViolation {
            reason: format!("réponse HTTP inattendue OpenBao Transit ({other})"),
        },
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Connecteur natif mandaté `Unleash <-> OVPT-DAM` (`INT-015`, `INT-T11`, `INT-006`, `INT-007`).
//!
//! Opère exclusivement contre la surface service mTLS `:3443` d'`ovpt-dam` avec :
//! - Authentification mutuelle TLS 1.2/1.3 (`rustls`, CA dédiée `dam-ca.crt`, certificat client
//!   ECDSA P-256 `client.crt` + `client.key`, zéro repli vers les racines système),
//! - Signature de requête `RFC 9421` Ed25519 (`signing.key`, nonce CSPRNG 32 octets à usage unique,
//!   `Content-Digest` SHA-256 `RFC 9530`, couverture obligatoire de `Idempotency-Key` et `x-ovpt-actor`),
//! - Vérification systématique des signatures Ed25519 des réponses DAM (`dam-response.pub`,
//!   `DAM_RESPONSE_KID`, `x-ovpt-correlation-id`, `Content-Digest`) avant toute interprétation,
//! - Exécution bornée sous `grant_id` (périmètre d'assets/opérations, budget d'actions et d'octets,
//!   échéance, approbation `AI-Guard` `409 GUARD_APPROVAL_REQUIRED`, idempotence),
//! - Garde `INT-T11` / `INV-035` : aucune écriture ni double effet si un mandat expire ou est révoqué
//!   avant/pendant un redémarrage ou un retry, piste d'audit complète, zéro montage SMB et zéro
//!   credential S3.
//!
//! Ce module ne modifie aucun DTO fermé de `unleash-protocol` (`OPTIONAL-INTEGRATIONS.md` §10).

use core::fmt::{self, Write as _};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use unleash_domain::{ClockPort, TimestampMs};
use url::{Host, Url};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::policy::{HttpTimeouts, is_forbidden_ipv4, is_forbidden_ipv6};
use crate::types::ConnectorError;

/// Contrat service canonique entre Unleash et OVPT-DAM (`INT-015`).
pub const OVPT_DAM_CONTRACT: &str = "ovpt.dam-unleash.v1";

/// Audience stricte exigée dans `x-ovpt-actor` pour les appels vers OVPT-DAM.
pub const OVPT_DAM_AUDIENCE: &str = "ovpt.dam.service.v1";

/// Audience AIFM explicitement interdite sur le pont DAM (`INT-014`/`INT-015`).
pub const OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM: &str = "aifm.engine.v1";

/// Identifiant d'intégration normatif (`OPTIONAL-INTEGRATIONS.md`).
pub const OVPT_DAM_INTEGRATION_ID: &str = "INT-015";

/// Fenêtre maximale admissible d'une signature `RFC 9421` (en secondes).
pub const OVPT_DAM_MAX_SIGNATURE_WINDOW_SECS: i64 = 60;

/// Durée de vie par défaut d'une signature de requête `RFC 9421` (en secondes).
pub const OVPT_DAM_DEFAULT_SIGNATURE_TTL_SECS: i64 = 30;

/// Tolérance maximale de dérive d'horloge `RFC 9421` (en secondes).
pub const OVPT_DAM_MAX_CLOCK_SKEW_SECS: i64 = 5;

/// Plafond maximal de tuples dans `POST /service/v1/workspaces/{ws}/authorization/check`.
pub const OVPT_DAM_MAX_AUTHZ_TUPLES: usize = 100;

/// Plafond maximal de taille d'une réponse JSON DAM (2 Mio).
pub const OVPT_DAM_MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

const MAX_ACTOR_BYTES: usize = 4096;
const NONCE_RAW_BYTES: usize = 32;
const NONCE_B64URL_LEN: usize = 43;
const MAX_BRIDGE_FILE_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_PUB_KEYS: usize = 16;
const BEGIN_PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----";
const END_PUBLIC_KEY_PEM: &str = "-----END PUBLIC KEY-----";

/// Préfixe SPKI DER canonique RFC 8410 pour une clé publique Ed25519 (12 octets + 32 octets bruts).
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// Politique réseau de l'endpoint service DAM `:3443`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OvptDamEndpointPolicy {
    /// Mode production / cluster Kubernetes : `https://` strict, port `3000` interdit,
    /// IMDS/multicast/non-spécifiée interdits, services cluster `*.svc.cluster.local` autorisés.
    #[default]
    ClusterMtlsHttps,
    /// Mode test d'intégration : `https://127.0.0.1:<port>` ou `https://[::1]:<port>` avec mTLS réel.
    LoopbackMtlsHttpsForTest,
}

impl OvptDamEndpointPolicy {
    /// Valide l'URL de base de la surface service DAM (`INT-006`, `INT-007`, `INT-015`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::ScopeDenied`] si
    /// l'URL viole les règles mTLS, anti-SSRF ou interdit SMB/S3/port BFF `3000`.
    pub fn validate_url(&self, raw: &str) -> Result<Url, ConnectorError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "URL DAM vide ou contenant des caractères de contrôle".to_owned(),
            });
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("smb://") || lower.starts_with("s3://") {
            return Err(ConnectorError::ScopeDenied {
                reason:
                    "accès direct SMB ou S3 interdit pour le connecteur Unleash <-> DAM (INT-015)"
                        .to_owned(),
            });
        }
        if let Some((_, rest)) = trimmed.split_once("://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
            if authority.contains('@') {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "userinfo ('@') interdit dans l'URL DAM".to_owned(),
                });
            }
        }
        let parsed = Url::parse(trimmed).map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "URL DAM syntaxiquement invalide".to_owned(),
        })?;
        if parsed.scheme() != "https" {
            return Err(ConnectorError::ScopeDenied {
                reason: "le pont Unleash <-> DAM exige strictement https:// avec mTLS".to_owned(),
            });
        }
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "userinfo, query et fragment sont interdits dans l'URL de base DAM"
                    .to_owned(),
            });
        }
        let port = parsed.port_or_known_default().unwrap_or(0);
        if port == 0 || port == 3000 {
            return Err(ConnectorError::ScopeDenied {
                reason: "le port 0 et le port BFF navigateur 3000 sont interdits sur le pont service DAM (INT-006)"
                    .to_owned(),
            });
        }
        let Some(host) = parsed.host() else {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "hôte absent de l'URL DAM".to_owned(),
            });
        };
        match self {
            Self::ClusterMtlsHttps => validate_cluster_dam_host(&host)?,
            Self::LoopbackMtlsHttpsForTest => match host {
                Host::Ipv4(ip) if ip.is_loopback() => {}
                Host::Ipv6(ip) if ip.is_loopback() => {}
                _ => {
                    return Err(ConnectorError::ScopeDenied {
                        reason: "le mode test mTLS loopback DAM n'autorise que 127.0.0.1 ou [::1]"
                            .to_owned(),
                    });
                }
            },
        }
        Ok(parsed)
    }
}

fn validate_cluster_dam_host(host: &Host<&str>) -> Result<(), ConnectorError> {
    match host {
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty() || lower == "localhost" || lower.ends_with(".localhost") {
                return Err(ConnectorError::ScopeDenied {
                    reason: "hôte localhost interdit en mode ClusterMtlsHttps".to_owned(),
                });
            }
            Ok(())
        }
        Host::Ipv4(ip) => {
            if ip.is_link_local()
                || ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
            {
                return Err(ConnectorError::ScopeDenied {
                    reason: "adresse IPv4 IMDS/link-local/loopback/multicast interdite pour DAM"
                        .to_owned(),
                });
            }
            Ok(())
        }
        Host::Ipv6(ip) => {
            if ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || (ip.segments()[0] & 0xffc0) == 0xfe80
            {
                return Err(ConnectorError::ScopeDenied {
                    reason: "adresse IPv6 link-local/loopback/multicast interdite pour DAM"
                        .to_owned(),
                });
            }
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DamDnsResolver {
    pub(crate) allow_loopback_only: bool,
}

impl reqwest::dns::Resolve for DamDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allow_loopback_only = self.allow_loopback_only;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let trimmed = host.trim_start_matches('[').trim_end_matches(']');
            let candidates: Vec<SocketAddr> = if let Ok(ip) = trimmed.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else {
                tokio::net::lookup_host((trimmed, 0)).await?.collect()
            };
            let allowed: Vec<SocketAddr> = candidates
                .into_iter()
                .filter(|addr| {
                    let ip = addr.ip().to_canonical();
                    if allow_loopback_only {
                        return ip.is_loopback();
                    }
                    match ip {
                        IpAddr::V4(v4) => {
                            !v4.is_link_local()
                                && !v4.is_loopback()
                                && !v4.is_unspecified()
                                && !v4.is_multicast()
                                && !v4.is_broadcast()
                                && (!is_forbidden_ipv4(v4) || v4.is_private())
                        }
                        IpAddr::V6(v6) => {
                            !v6.is_loopback()
                                && !v6.is_unspecified()
                                && !v6.is_multicast()
                                && (v6.segments()[0] & 0xffc0) != 0xfe80
                                && !is_forbidden_ipv6(v6)
                        }
                    }
                })
                .collect();
            if allowed.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "résolution DNS DAM refusée par la politique anti-SSRF",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: reqwest::dns::Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

/// Configuration validée du connecteur mTLS + `RFC 9421` Ed25519 `Unleash <-> OVPT-DAM`.
///
/// Tous les matériaux privés (`client_key_pem`, `signing_key_pkcs8_pem`) sont encapsulés dans
/// [`Zeroizing`] et systématiquement masqués dans `Debug` et `Display` (`INV-052`).
#[derive(Clone)]
pub struct OvptDamConfig {
    dam_url: Url,
    contract: String,
    audience: String,
    forbidden_audiences: Vec<String>,
    key_id: String,
    response_key_id: Option<String>,
    client_cn: Option<String>,
    client_spiffe_uri: Option<String>,
    dam_ca_pem: Vec<u8>,
    client_cert_pem: Vec<u8>,
    client_key_pem: Zeroizing<Vec<u8>>,
    signing_key_pkcs8_pem: Zeroizing<Vec<u8>>,
    dam_response_pub_pem: Vec<u8>,
    bridge_dir: Option<PathBuf>,
    endpoint_policy: OvptDamEndpointPolicy,
    timeouts: HttpTimeouts,
    clock: Arc<dyn ClockPort>,
}

impl fmt::Debug for OvptDamConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OvptDamConfig")
            .field("dam_url", &self.dam_url.as_str())
            .field("contract", &self.contract)
            .field("audience", &self.audience)
            .field("forbidden_audiences", &self.forbidden_audiences)
            .field("key_id", &self.key_id)
            .field("response_key_id", &self.response_key_id)
            .field("client_cn", &self.client_cn)
            .field("client_spiffe_uri", &self.client_spiffe_uri)
            .field("bridge_dir", &self.bridge_dir)
            .field("client_key_pem", &"[REDACTED]")
            .field("signing_key_pkcs8_pem", &"[REDACTED]")
            .field("endpoint_policy", &self.endpoint_policy)
            .field("timeouts", &self.timeouts)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for OvptDamConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "OvptDamConfig(url={}, contract={}, key_id={}, keys=[REDACTED])",
            self.dam_url, self.contract, self.key_id
        )
    }
}

impl OvptDamConfig {
    /// Construit et valide de manière fail-closed la configuration du pont `Unleash <-> DAM`.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si l'URL, le contrat, l'audience, les clés PEM ou certificats
    /// mTLS violent le contrat `INT-015` / `INT-007`.
    #[expect(
        clippy::too_many_arguments,
        reason = "constructeur explicite de tous les matériaux PKI/ConfigMap du contrat Vague 1A"
    )]
    pub fn new(
        dam_url: impl AsRef<str>,
        contract: impl Into<String>,
        audience: impl Into<String>,
        forbidden_audiences: Vec<String>,
        key_id: impl Into<String>,
        response_key_id: Option<String>,
        client_cn: Option<String>,
        client_spiffe_uri: Option<String>,
        dam_ca_pem: Vec<u8>,
        client_cert_pem: Vec<u8>,
        client_key_pem: Vec<u8>,
        signing_key_pkcs8_pem: Vec<u8>,
        dam_response_pub_pem: Vec<u8>,
        endpoint_policy: OvptDamEndpointPolicy,
        timeouts: HttpTimeouts,
        clock: Arc<dyn ClockPort>,
    ) -> Result<Self, ConnectorError> {
        let contract = contract.into();
        let audience = audience.into();
        let key_id = key_id.into();
        Self::new_internal(
            dam_url.as_ref(),
            &contract,
            &audience,
            forbidden_audiences,
            &key_id,
            response_key_id,
            client_cn,
            client_spiffe_uri,
            dam_ca_pem,
            client_cert_pem,
            Zeroizing::new(client_key_pem),
            Zeroizing::new(signing_key_pkcs8_pem),
            dam_response_pub_pem,
            None,
            endpoint_policy,
            timeouts,
            clock,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "constructeur interne partagé entre OvptDamConfig::new et from_lookup_and_dir"
    )]
    fn new_internal(
        dam_url: &str,
        contract: &str,
        audience: &str,
        forbidden_audiences: Vec<String>,
        key_id: &str,
        response_key_id: Option<String>,
        client_cn: Option<String>,
        client_spiffe_uri: Option<String>,
        dam_ca_pem: Vec<u8>,
        client_cert_pem: Vec<u8>,
        client_key_pem: Zeroizing<Vec<u8>>,
        signing_key_pkcs8_pem: Zeroizing<Vec<u8>>,
        dam_response_pub_pem: Vec<u8>,
        bridge_dir: Option<PathBuf>,
        endpoint_policy: OvptDamEndpointPolicy,
        timeouts: HttpTimeouts,
        clock: Arc<dyn ClockPort>,
    ) -> Result<Self, ConnectorError> {
        let parsed_url = endpoint_policy.validate_url(dam_url)?;
        let contract = contract.trim().to_owned();
        if contract != OVPT_DAM_CONTRACT {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!(
                    "contrat DAM non supporté : attendu '{OVPT_DAM_CONTRACT}', observé '{contract}'"
                ),
            });
        }
        let audience = audience.trim().to_owned();
        if forbidden_audiences.iter().any(|f| f == &audience)
            || audience == OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM
            || audience != OVPT_DAM_AUDIENCE
        {
            return Err(ConnectorError::ScopeDenied {
                reason: format!(
                    "audience DAM refusée : attendu '{OVPT_DAM_AUDIENCE}' (aifm.engine.v1 interdit)"
                ),
            });
        }
        let key_id = key_id.trim().to_owned();
        validate_header_token(&key_id, "DAM_KID")?;
        if let Some(ref resp_kid) = response_key_id {
            validate_header_token(resp_kid.trim(), "DAM_RESPONSE_KID")?;
        }

        // Validation cryptographique immédiate (fail-closed) de tous les matériaux PEM.
        let ca_certs = reqwest::Certificate::from_pem_bundle(&dam_ca_pem).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "dam-ca.crt invalide ou illisible".to_owned(),
            }
        })?;
        if ca_certs.is_empty() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "dam-ca.crt vide".to_owned(),
            });
        }
        let _ = combine_mtls_identity(&client_cert_pem, &client_key_pem)?;
        let _ = parse_ed25519_signing_key_pem(&signing_key_pkcs8_pem)?;
        let _ = parse_ed25519_public_pems(&dam_response_pub_pem)?;

        Ok(Self {
            dam_url: parsed_url,
            contract,
            audience,
            forbidden_audiences,
            key_id,
            response_key_id: response_key_id.map(|v| v.trim().to_owned()),
            client_cn,
            client_spiffe_uri,
            dam_ca_pem,
            client_cert_pem,
            client_key_pem,
            signing_key_pkcs8_pem,
            dam_response_pub_pem,
            bridge_dir,
            endpoint_policy,
            timeouts,
            clock,
        })
    }

    /// Charge la configuration exacte provisionnée par Vague 1A (`ConfigMap/unleash-dam-bridge-config`
    /// dans l'environnement + `Secret/unleash-dam-bridge` monté dans `bridge_dir`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si une variable ou un fichier PEM requis manque ou est invalide.
    pub fn from_env_and_dir(
        bridge_dir: &Path,
        clock: Arc<dyn ClockPort>,
    ) -> Result<Self, ConnectorError> {
        Self::from_lookup_and_dir(bridge_dir, |k| std::env::var(k).ok(), clock)
    }

    /// Variante testable avec résolution d'environnement injectée.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si une variable ou un fichier PEM requis manque ou est invalide.
    pub fn from_lookup_and_dir<F>(
        bridge_dir: &Path,
        lookup: F,
        clock: Arc<dyn ClockPort>,
    ) -> Result<Self, ConnectorError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let req_env = |key: &str| -> Result<String, ConnectorError> {
            lookup(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| ConnectorError::InvalidConfiguration {
                    reason: format!("variable d'environnement DAM manquante : {key}"),
                })
        };

        let contract = req_env("OVPT_DAM_CONTRACT")?;
        let integration_ids = req_env("INTEGRATION_IDS")?;
        if !integration_ids
            .split(',')
            .any(|id| id.trim() == OVPT_DAM_INTEGRATION_ID)
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "INTEGRATION_IDS doit inclure INT-015".to_owned(),
            });
        }
        let dam_url = req_env("DAM_URL")?;
        let audience = req_env("DAM_AUDIENCE")?;
        let forbidden_raw = lookup("FORBIDDEN_AUDIENCES")
            .unwrap_or_else(|| OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM.to_owned());
        let forbidden_audiences: Vec<String> = forbidden_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let key_id = req_env("DAM_KID")?;
        let response_key_id = lookup("DAM_RESPONSE_KID")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let client_cn = lookup("CLIENT_CN")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let client_spiffe_uri = lookup("CLIENT_SPIFFE_URI")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());

        let bundle = read_dam_bridge_bundle(bridge_dir)?;

        Self::new_internal(
            &dam_url,
            &contract,
            &audience,
            forbidden_audiences,
            &key_id,
            response_key_id,
            client_cn,
            client_spiffe_uri,
            bundle.dam_ca,
            bundle.client_cert,
            bundle.client_key,
            bundle.signing_key_pkcs8,
            bundle.dam_response_pub,
            Some(bridge_dir.to_path_buf()),
            OvptDamEndpointPolicy::ClusterMtlsHttps,
            HttpTimeouts::default(),
            clock,
        )
    }

    /// Associe un répertoire de bundle PKI `unleash-dam-bridge` pour le rechargement à chaud.
    #[must_use]
    pub fn with_bridge_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.bridge_dir = Some(dir.into());
        self
    }

    /// Répertoire de bundle PKI `unleash-dam-bridge` configuré pour le rechargement à chaud.
    #[must_use]
    pub fn bridge_dir(&self) -> Option<&Path> {
        self.bridge_dir.as_deref()
    }

    /// URL de base validée du service DAM `:3443`.
    #[must_use]
    pub const fn dam_url(&self) -> &Url {
        &self.dam_url
    }

    /// Identifiant de clé Ed25519 configuré (`DAM_KID`).
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Identifiant de clé de réponse DAM attendu (`DAM_RESPONSE_KID`).
    #[must_use]
    pub fn response_key_id(&self) -> Option<&str> {
        self.response_key_id.as_deref()
    }
}

/// Contexte d'acteur propagé dans l'en-tête signé `x-ovpt-actor` (`INT-003`, `INT-015`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamActorContext {
    /// Audience DAM stricte (`ovpt.dam.service.v1`).
    pub aud: String,
    /// Émetteur OIDC de l'acteur humain.
    pub iss: String,
    /// Sujet OIDC de l'acteur humain.
    pub sub: String,
    /// Identifiant de tenant UUID non nul.
    pub tenant_id: Uuid,
    /// Niveau d'authentification (`urn:ovpt:loa:2`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acr: Option<String>,
    /// Méthodes d'authentification (`otp`, `pwd`, etc.).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amr: Vec<String>,
    /// Horodatage UNIX d'authentification si disponible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_time: Option<i64>,
    /// Claims `IdP` strictement allowlistés (`groups`, `affectation`, `affectations`, `entite`, `departments`, `org.affectation`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub idp_claims: Map<String, Value>,
}

impl DamActorContext {
    /// Construit un contexte d'acteur validé avec audience stricte `ovpt.dam.service.v1`.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si `iss`, `sub` ou `tenant_id` sont invalides.
    pub fn new(
        iss: impl Into<String>,
        sub: impl Into<String>,
        tenant_id: Uuid,
    ) -> Result<Self, ConnectorError> {
        let iss = iss.into().trim().to_owned();
        let sub = sub.into().trim().to_owned();
        let ctx = Self {
            aud: OVPT_DAM_AUDIENCE.to_owned(),
            iss,
            sub,
            tenant_id,
            acr: None,
            amr: Vec::new(),
            auth_time: None,
            idp_claims: Map::new(),
        };
        ctx.validate()?;
        Ok(ctx)
    }

    /// Valide les invariants d'audience, d'identité et de claims allowlistés.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::ScopeDenied`] ou [`ConnectorError::InvalidConfiguration`].
    pub fn validate(&self) -> Result<(), ConnectorError> {
        if self.aud == OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM || self.aud != OVPT_DAM_AUDIENCE {
            return Err(ConnectorError::ScopeDenied {
                reason: "x-ovpt-actor aud doit valoir exactement ovpt.dam.service.v1".to_owned(),
            });
        }
        if self.tenant_id.is_nil()
            || self.iss.is_empty()
            || self.iss.len() > 512
            || self.sub.is_empty()
            || self.sub.len() > 512
            || self.iss.chars().any(char::is_control)
            || self.sub.chars().any(char::is_control)
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "attributs d'identité x-ovpt-actor invalides".to_owned(),
            });
        }
        for key in self.idp_claims.keys() {
            if !matches!(
                key.as_str(),
                "groups" | "affectation" | "affectations" | "entite" | "departments" | "org"
            ) {
                return Err(ConnectorError::ScopeDenied {
                    reason: format!("claim IdP non autorisé dans x-ovpt-actor : {key}"),
                });
            }
        }
        Ok(())
    }

    /// Encode le contexte d'acteur en `base64url-nopad(JSON)` borné à 4096 octets.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] en cas de violation de validation ou de taille.
    pub fn encode_header(&self) -> Result<String, ConnectorError> {
        self.validate()?;
        let json_bytes =
            serde_json::to_vec(self).map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "échec de sérialisation x-ovpt-actor".to_owned(),
            })?;
        if json_bytes.is_empty() || json_bytes.len() > MAX_ACTOR_BYTES {
            return Err(ConnectorError::PayloadTooLarge {
                max_bytes: MAX_ACTOR_BYTES,
                actual_bytes: Some(json_bytes.len()),
            });
        }
        Ok(URL_SAFE_NO_PAD.encode(json_bytes))
    }
}

/// Opération mandatée allowlistée sur `ovpt-dam:3443` (`INT-015`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DamGrantOperation {
    /// Lecture des métadonnées d'une version immuable.
    ReadMetadata,
    /// Lecture du manifeste de contenu (zéro credential S3/SMB).
    ReadContent,
    /// Soumission d'une proposition de métadonnée soumise à approbation humaine.
    ProposeMetadata,
}

impl DamGrantOperation {
    /// Représentation filaire canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ReadMetadata => "read_metadata",
            Self::ReadContent => "read_content",
            Self::ProposeMetadata => "propose_metadata",
        }
    }
}

/// Limites exposées par `GET /service/v1/integrations/capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamServiceLimits {
    /// Plafond de tuples sur `authorization/check`.
    pub max_authz_tuples: usize,
    /// Plafond de page sur `integrations/snapshot`.
    pub max_snapshot_page: usize,
    /// Plafond de page sur `integrations/changes`.
    pub max_changes_page: usize,
    /// Plafond d'assets sur `collections/prepare`.
    pub max_collection_assets: usize,
}

/// Réponse vérifiée de `GET /service/v1/integrations/capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamCapabilitiesResponse {
    /// Version du contrat confirmée (`ovpt.dam-unleash.v1`).
    pub contract: String,
    /// Identifiant de pair authentifié.
    pub peer_id: String,
    /// Nature du pair (`unleash`).
    pub kind: String,
    /// Profil produit DAM (`ovpt-suite`).
    pub product_profile: String,
    /// Capacités actives côté serveur.
    pub capabilities: Vec<String>,
    /// Bornes publiées par le serveur.
    pub limits: DamServiceLimits,
}

/// Réponse vérifiée de `POST /service/v1/workspaces/{ws}/integrations/capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamWorkspaceCapabilitiesResponse {
    /// Version du contrat confirmée.
    pub contract: String,
    /// Nature du pair.
    pub kind: String,
    /// Workspace interrogé.
    pub workspace_id: Uuid,
    /// État administratif du connecteur (`DISABLED`, `CONFIGURED`, `ENABLED`, `PURGE_PENDING`, etc.).
    pub state: String,
    /// Révision de configuration.
    pub config_revision: i64,
    /// Époque d'intégration courante.
    pub integration_epoch: i64,
    /// Révision de mapping d'identité.
    pub mapping_revision: i64,
    /// Confirmation de purge si applicable.
    pub purge_confirmed: bool,
    /// Scopes autorisés.
    pub scopes: Vec<String>,
    /// Classifications admises.
    pub classifications: Vec<String>,
    /// Capacités du pair.
    pub capabilities: Vec<String>,
}

/// Tuple d'autorisation transmis à `POST /service/v1/workspaces/{ws}/authorization/check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamAuthzTuple {
    /// Identifiant de l'asset cible.
    pub asset_id: Uuid,
    /// Version précise si connue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<Uuid>,
    /// Action demandée.
    pub action: DamGrantOperation,
}

/// Décision unitaire retournée par `authorization/check` (anti-énumération : `allow` | `deny`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamAuthzDecision {
    /// Identifiant de l'asset évalué.
    pub asset_id: Uuid,
    /// Version évaluée.
    #[serde(default)]
    pub version_id: Option<Uuid>,
    /// Action évaluée.
    pub action: String,
    /// Décision (`allow` ou `deny`).
    pub decision: String,
}

/// Réponse vérifiée de `POST /service/v1/workspaces/{ws}/authorization/check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamAuthzCheckResponse {
    /// Identifiant du workspace.
    pub workspace_id: Uuid,
    /// Révision de politique du workspace.
    pub policy_revision: i64,
    /// Horodatage de vérification.
    pub checked_at: Value,
    /// Décisions ordonnées.
    pub decisions: Vec<DamAuthzDecision>,
}

/// Charge utile structurée de proposition de métadonnée (`propose_metadata`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamGrantProposal {
    /// Identifiant du champ catalogue DAM ciblé.
    pub field_id: Uuid,
    /// Valeur proposée (non nulle).
    pub value: Value,
    /// Provenance traçable (ex. `unleash:<run_id>`).
    pub provenance: String,
}

/// Mandat borné localement vérifié avant chaque appel `grants/execute` (`INT-015`, `INT-T11`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamMandatedGrant {
    /// Identifiant unique du mandat côté DAM.
    pub grant_id: Uuid,
    /// Workspace DAM autorisé.
    pub workspace_id: Uuid,
    /// Identifiant de run Unleash lié au mandat.
    pub run_id: String,
    /// Opérations explicitement autorisées.
    pub allowed_operations: BTreeSet<DamGrantOperation>,
    /// Assets explicitement autorisés (vide = refus fail-closed).
    pub allowed_assets: BTreeSet<Uuid>,
    /// Plafond maximal d'actions.
    pub max_actions: u32,
    /// Plafond maximal d'octets.
    pub max_bytes: u64,
    /// Horodatage d'expiration UTC en millisecondes.
    pub expires_at_ms: TimestampMs,
    /// Indique si une approbation `AI-Guard` est exigée par la politique locale.
    pub require_ai_guard_approval: bool,
    /// État de révocation localement observé ou déclenché.
    pub revoked: bool,
    /// Motif de révocation non sensible éventuel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_reason: Option<String>,
    /// Nombre d'actions déjà consommées.
    pub used_actions: u32,
    /// Volume d'octets déjà consommé.
    pub used_bytes: u64,
}

impl DamMandatedGrant {
    /// Construit un mandat borné validé.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si le mandat est vide ou mal borné.
    #[expect(
        clippy::too_many_arguments,
        reason = "paramètres normatifs d'un mandat DAM INT-004 / INT-015"
    )]
    pub fn new(
        grant_id: Uuid,
        workspace_id: Uuid,
        run_id: impl Into<String>,
        allowed_operations: BTreeSet<DamGrantOperation>,
        allowed_assets: BTreeSet<Uuid>,
        max_actions: u32,
        max_bytes: u64,
        expires_at_ms: TimestampMs,
        require_ai_guard_approval: bool,
    ) -> Result<Self, ConnectorError> {
        let run_id = run_id.into().trim().to_owned();
        if grant_id.is_nil()
            || workspace_id.is_nil()
            || run_id.is_empty()
            || run_id.len() > 128
            || allowed_operations.is_empty()
            || allowed_assets.is_empty()
            || max_actions == 0
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "mandat DAM incomplet (grant_id, workspace_id, run_id, opérations, assets et max_actions >= 1 requis)"
                    .to_owned(),
            });
        }
        Ok(Self {
            grant_id,
            workspace_id,
            run_id,
            allowed_operations,
            allowed_assets,
            max_actions,
            max_bytes,
            expires_at_ms,
            require_ai_guard_approval,
            revoked: false,
            revocation_reason: None,
            used_actions: 0,
            used_bytes: 0,
        })
    }

    /// Révoque immédiatement le mandat localement (`INT-T11`).
    pub fn revoke(&mut self, reason: impl Into<String>) {
        self.revoked = true;
        self.revocation_reason = Some(reason.into());
    }

    /// Vérifie fail-closed que le mandat autorise l'opération demandée à l'instant `now_ms`.
    ///
    /// # Errors
    /// Retourne `AccessRevoked`, `Unauthorized` (expiré) ou `ScopeDenied` (hors périmètre/budget).
    pub fn validate_for_execution(
        &self,
        workspace_id: Uuid,
        run_id: &str,
        asset_id: Uuid,
        operation: DamGrantOperation,
        bytes: u64,
        now_ms: TimestampMs,
    ) -> Result<(), ConnectorError> {
        if self.revoked {
            return Err(ConnectorError::AccessRevoked {
                reason: self
                    .revocation_reason
                    .clone()
                    .unwrap_or_else(|| "mandat DAM révoqué".to_owned()),
            });
        }
        if now_ms.as_i64() >= self.expires_at_ms.as_i64() {
            return Err(ConnectorError::Unauthorized {
                reason: "mandat DAM expiré (INT-T11)".to_owned(),
            });
        }
        if self.workspace_id != workspace_id || self.run_id != run_id {
            return Err(ConnectorError::ScopeDenied {
                reason: "workspace ou run_id hors périmètre du mandat DAM".to_owned(),
            });
        }
        if !self.allowed_operations.contains(&operation) {
            return Err(ConnectorError::ScopeDenied {
                reason: format!(
                    "opération '{}' non autorisée par ce mandat DAM",
                    operation.as_str()
                ),
            });
        }
        if !self.allowed_assets.contains(&asset_id) {
            return Err(ConnectorError::ScopeDenied {
                reason: format!("asset '{asset_id}' hors périmètre du mandat DAM"),
            });
        }
        if self.used_actions.saturating_add(1) > self.max_actions {
            return Err(ConnectorError::ScopeDenied {
                reason: "budget d'actions du mandat DAM épuisé".to_owned(),
            });
        }
        if self.used_bytes.saturating_add(bytes) > self.max_bytes {
            return Err(ConnectorError::ScopeDenied {
                reason: "budget d'octets du mandat DAM épuisé".to_owned(),
            });
        }
        Ok(())
    }

    fn record_consumed(&mut self, bytes: u64) {
        self.used_actions = self.used_actions.saturating_add(1);
        self.used_bytes = self.used_bytes.saturating_add(bytes);
    }
}

/// Requête d'exécution mandatée vers `POST /service/v1/workspaces/{ws}/grants/execute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamGrantExecuteInput {
    /// Workspace cible.
    pub workspace_id: Uuid,
    /// Mandat cible.
    pub grant_id: Uuid,
    /// Identifiant de run Unleash.
    pub run_id: String,
    /// Asset ciblé.
    pub asset_id: Uuid,
    /// Version immuable ciblée.
    pub version_id: Uuid,
    /// Opération mandatée demandée.
    pub operation: DamGrantOperation,
    /// Champs autorisés (obligatoire pour `propose_metadata`).
    #[serde(default)]
    pub fields: Vec<String>,
    /// Classification DAM déclarée.
    pub classification: String,
    /// Empreinte SHA-256 (64 hex minuscules) des paramètres approuvés.
    pub parameters_hash: String,
    /// Budget en octets réservé pour l'opération.
    #[serde(default)]
    pub bytes: u64,
    /// Proposition structurée (obligatoire pour `propose_metadata`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<DamGrantProposal>,
    /// Clé d'idempotence obligatoire (`Idempotency-Key`, couverte par la signature `RFC 9421`).
    pub idempotency_key: String,
}

impl DamGrantExecuteInput {
    fn validate(&self) -> Result<(), ConnectorError> {
        if self.workspace_id.is_nil()
            || self.grant_id.is_nil()
            || self.asset_id.is_nil()
            || self.version_id.is_nil()
            || self.run_id.trim().is_empty()
            || self.run_id.len() > 128
            || self.classification.trim().is_empty()
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "paramètres d'exécution mandatée DAM invalides".to_owned(),
            });
        }
        if self.parameters_hash.len() != 64
            || !self
                .parameters_hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "parameters_hash doit comporter exactement 64 caractères hexadécimaux minuscules"
                    .to_owned(),
            });
        }
        validate_header_token(&self.idempotency_key, "Idempotency-Key")?;
        if self.operation == DamGrantOperation::ProposeMetadata {
            let Some(ref prop) = self.proposal else {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "propose_metadata exige une charge utile proposal structurée"
                        .to_owned(),
                });
            };
            if prop.value.is_null()
                || prop.provenance.trim().is_empty()
                || prop.provenance.len() > 256
                || !self.fields.iter().any(|f| f == &prop.field_id.to_string())
            {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "proposal hors périmètre fields ou provenance invalide".to_owned(),
                });
            }
        }
        Ok(())
    }

    fn wire_body(&self) -> Value {
        let mut obj = json!({
            "grant_id": self.grant_id,
            "run_id": self.run_id,
            "asset_id": self.asset_id,
            "version_id": self.version_id,
            "operation": self.operation.as_str(),
            "fields": self.fields,
            "classification": self.classification,
            "parameters_hash": self.parameters_hash,
            "bytes": self.bytes,
        });
        if let Some(ref prop) = self.proposal
            && let Some(map) = obj.as_object_mut()
        {
            map.insert(
                "proposal".to_owned(),
                json!({
                    "field_id": prop.field_id,
                    "value": prop.value,
                    "provenance": prop.provenance,
                }),
            );
        }
        obj
    }

    fn canonical_request_hash(&self) -> Result<String, ConnectorError> {
        let raw = serde_json::to_vec(&self.wire_body()).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "impossible de sérialiser la requête grants/execute".to_owned(),
            }
        })?;
        Ok(hex::encode(Sha256::digest(&raw)))
    }
}

/// Nature d'un événement dans le journal d'audit durable des mandats DAM (`INT-015`, `INT-T11`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DamAuditEventKind {
    /// Intention durable enregistrée avant tout envoi réseau.
    IntentRecorded,
    /// Rejet fail-closed avant dispatch réseau (mandat expiré, révoqué, hors périmètre ou budget).
    PreDispatchRejected,
    /// Requête signée `RFC 9421` envoyée sur la surface `:3443`.
    Dispatched,
    /// Réponse `409 GUARD_APPROVAL_REQUIRED` exigeant une approbation explicite `AI-Guard`.
    GuardApprovalRequired,
    /// Exécution confirmée par réponse signée Ed25519 du DAM.
    Executed,
    /// Rejet signé par le DAM (`GRANT_REVOKED`, `GRANT_EXPIRED`, etc.).
    RemoteRejected,
    /// Issue inconnue après envoi (`INV-035` : jamais convertie en succès ni retry implicite).
    OutcomeUnknown,
    /// Révocation enregistrée sur le mandat.
    GrantRevoked,
    /// Réconciliation explicite réussie après reprise/redémarrage sans double effet.
    Reconciled,
}

/// Entrée immuable du journal d'audit DAM (zéro secret, corrélée par `correlation_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamAuditEntry {
    /// Horodatage UTC en millisecondes.
    pub timestamp_ms: TimestampMs,
    /// Nature de l'événement.
    pub kind: DamAuditEventKind,
    /// Identifiant du mandat concerné.
    pub grant_id: Uuid,
    /// Identifiant du run Unleash.
    pub run_id: String,
    /// Clé d'idempotence de l'exécution.
    pub idempotency_key: String,
    /// Identifiant de corrélation `x-ovpt-correlation-id` si un appel a été tenté.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    /// Détail diagnostique non sensible.
    pub detail: String,
}

/// État durable d'une tentative d'exécution mandatée dans le registre de reprise (`INT-T11`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum DamExecutionRecordState {
    /// Intention persistée avant dispatch.
    PendingDispatch,
    /// Issue inconnue après coupure/5xx post-dispatch (`INV-035`).
    OutcomeUnknown,
    /// Suspendue en attente d'approbation `AI-Guard`.
    GuardApprovalRequired {
        /// Identifiant d'évaluation `AI-Guard`.
        evaluation_id: String,
        /// Référence d'audit `AI-Guard`.
        audit_ref: String,
    },
    /// Exécution confirmée (statut HTTP 200 ou 201).
    Executed {
        /// Statut HTTP observé.
        status: u16,
        /// Charge utile validée et vérifiée sans credential S3/SMB.
        payload: Value,
    },
    /// Refusée définitivement (révocation, expiration ou erreur métier).
    Rejected {
        /// Code d'erreur normalisé.
        code: String,
    },
}

/// Enregistrement durable d'une exécution indexé par `idempotency_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamExecutionRecord {
    /// Requête originale immuable pour rejeu/réconciliation après redémarrage.
    pub input: DamGrantExecuteInput,
    /// Empreinte SHA-256 canonique du corps de requête.
    pub request_hash: String,
    /// État courant de l'exécution.
    pub state: DamExecutionRecordState,
    /// Indique si le budget local du mandat a déjà été comptabilisé pour cette clé.
    pub budget_charged: bool,
    /// Nombre d'envois réseau effectués (avec un nouveau nonce `RFC 9421` à chaque tentative).
    pub dispatch_count: u32,
}

/// Registre persistant et atomique des mandats DAM, exécutions idempotentes et journal d'audit
/// (`INT-015`, `INT-T11`, `INV-035`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamGrantExecutionLedger {
    grants: BTreeMap<Uuid, DamMandatedGrant>,
    executions: BTreeMap<String, DamExecutionRecord>,
    audit_log: Vec<DamAuditEntry>,
}

impl DamGrantExecutionLedger {
    /// Enregistre ou remplace la définition d'un mandat borné.
    pub fn register_grant(&mut self, grant: DamMandatedGrant) {
        self.grants.insert(grant.grant_id, grant);
    }

    /// Retourne un mandat enregistré par son identifiant.
    #[must_use]
    pub fn grant(&self, grant_id: Uuid) -> Option<&DamMandatedGrant> {
        self.grants.get(&grant_id)
    }

    /// Révoque localement un mandat et consigne l'événement d'audit (`INT-T11`).
    pub fn revoke_grant(&mut self, grant_id: Uuid, reason: impl Into<String>, now_ms: TimestampMs) {
        let reason_str = reason.into();
        if let Some(grant) = self.grants.get_mut(&grant_id) {
            let run_id = grant.run_id.clone();
            grant.revoke(reason_str.clone());
            self.audit_log.push(DamAuditEntry {
                timestamp_ms: now_ms,
                kind: DamAuditEventKind::GrantRevoked,
                grant_id,
                run_id,
                idempotency_key: String::new(),
                correlation_id: None,
                detail: reason_str,
            });
        }
    }

    /// Retourne le journal d'audit complet des opérations DAM.
    #[must_use]
    pub fn audit_log(&self) -> &[DamAuditEntry] {
        &self.audit_log
    }

    /// Retourne l'enregistrement d'exécution pour une clé d'idempotence.
    #[must_use]
    pub fn execution(&self, idempotency_key: &str) -> Option<&DamExecutionRecord> {
        self.executions.get(idempotency_key)
    }

    /// Persiste le registre de façon atomique (`write` + `sync_all` + `rename`, mode `0600` sur Unix).
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] en cas d'échec I/O ou sérialisation.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ConnectorError> {
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "échec de sérialisation du registre DAM".to_owned(),
            })?;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("dam-ledger"),
            Uuid::new_v4()
        );
        let tmp_path = parent.join(tmp_name);
        write_private_file(&tmp_path, &bytes)?;
        fs::rename(&tmp_path, path).map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "échec de remplacement atomique du registre DAM".to_owned(),
        })?;
        Ok(())
    }

    /// Charge un registre précédemment persisté après redémarrage (`INT-T11`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si le fichier est absent ou corrompu.
    pub fn load(path: &Path) -> Result<Self, ConnectorError> {
        let bytes = fs::read(path).map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "registre DAM introuvable ou illisible".to_owned(),
        })?;
        serde_json::from_slice(&bytes).map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "registre DAM JSON invalide ou corrompu".to_owned(),
        })
    }

    fn push_audit(&mut self, entry: DamAuditEntry) {
        self.audit_log.push(entry);
    }
}

#[cfg(unix)]
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), ConnectorError> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "échec de création du fichier temporaire de registre DAM".to_owned(),
        })?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "échec d'écriture fsync du registre DAM".to_owned(),
        })
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), ConnectorError> {
    use std::io::Write as _;

    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "échec de création du fichier temporaire de registre DAM".to_owned(),
        })?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "échec d'écriture fsync du registre DAM".to_owned(),
        })
}

/// Résultat typé d'une exécution mandatée DAM (`INT-015`, `INT-T11`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DamGrantExecutionOutcome {
    /// Action exécutée (200) ou proposition créée (201) et vérifiée par signature DAM.
    Executed {
        /// Code HTTP vérifié (`200` ou `201`).
        status: u16,
        /// Identifiant de corrélation de l'appel vérifié.
        correlation_id: String,
        /// Charge utile JSON vérifiée sans credential S3/SMB.
        payload: Value,
    },
    /// Action suspendue en attente d'une approbation explicite `AI-Guard` (`HTTP 409 GUARD_APPROVAL_REQUIRED`).
    GuardApprovalRequired {
        /// Identifiant de corrélation vérifié.
        correlation_id: String,
        /// Identifiant d'évaluation `AI-Guard`.
        evaluation_id: String,
        /// Référence d'audit `AI-Guard`.
        audit_ref: String,
        /// Contraintes retournées par `AI-Guard`.
        constraints: Value,
    },
}

struct DamCryptoMaterial {
    bundle_fingerprint: [u8; 32],
    client: reqwest::Client,
    signing_key: Ed25519KeyPair,
    response_pub_keys: Vec<[u8; 32]>,
}

/// Adaptateur client natif `Unleash <-> OVPT-DAM` (`INT-015`, `INT-T11`).
///
/// Ne conserve aucun état métier alternatif hors du [`DamGrantExecutionLedger`] explicite,
/// n'effectue aucun retry automatique sur mutation (`INV-035`) et vérifie systématiquement
/// la signature Ed25519 de chaque réponse du DAM.
pub struct OvptDamConnector {
    config: OvptDamConfig,
    material: RwLock<Arc<DamCryptoMaterial>>,
}

impl fmt::Debug for OvptDamConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OvptDamConnector")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for OvptDamConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "OvptDamConnector(url={}, contract={}, key_id={}, keys=[REDACTED])",
            self.config.dam_url, self.config.contract, self.config.key_id
        )
    }
}

impl OvptDamConnector {
    /// Construit l'adaptateur mTLS + `RFC 9421` Ed25519 en mode fail-closed.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si le client TLS ou les clés Ed25519
    /// sont invalides.
    pub fn new(config: OvptDamConfig) -> Result<Self, ConnectorError> {
        let initial_material = build_dam_crypto_material(
            config.endpoint_policy,
            config.timeouts,
            &config.dam_ca_pem,
            &config.client_cert_pem,
            &config.client_key_pem,
            &config.signing_key_pkcs8_pem,
            &config.dam_response_pub_pem,
        )?;
        Ok(Self {
            config,
            material: RwLock::new(Arc::new(initial_material)),
        })
    }

    /// Recharge à chaud les matériaux cryptographiques `unleash-dam-bridge` depuis `bridge_dir`.
    ///
    /// - Retourne `Ok(false)` sans accès disque lorsque `bridge_dir` n'est pas configuré.
    /// - Calcule une empreinte `SHA-256` sur les 5 fichiers confinés (`dam-ca.crt`, `client.crt`,
    ///   `client.key`, `signing.key`, `dam-response.pub`) et réutilise le jeu actif (`Ok(false)`)
    ///   lorsque l'empreinte est inchangée.
    /// - Si l'empreinte a changé, valide intégralement les 5 matériaux PEM (y compris 1 ou plusieurs
    ///   blocs `PUBLIC KEY` dans `dam-response.pub`), reconstruit le client mTLS `rustls` et
    ///   bascule atomiquement sous verrou (`Ok(true)`).
    /// - En mode fail-closed, tout fichier absent, vide, corrompu, surdimensionné (`> 256 KiB`) ou
    ///   échappant par symlink hors de `bridge_dir` retourne [`ConnectorError::InvalidConfiguration`]
    ///   sans jamais exposer de contenu PEM ou clé.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si la lecture confinée, la validation PEM
    /// ou la reconstruction du client mTLS échoue.
    pub fn reload_bridge_materials(&self) -> Result<bool, ConnectorError> {
        let Some(ref dir) = self.config.bridge_dir else {
            return Ok(false);
        };
        let bundle = read_dam_bridge_bundle(dir)?;
        let new_fp = compute_bundle_fingerprint(
            &bundle.dam_ca,
            &bundle.client_cert,
            &bundle.client_key,
            &bundle.signing_key_pkcs8,
            &bundle.dam_response_pub,
        );
        {
            let guard = self
                .material
                .read()
                .map_err(|_| ConnectorError::InvalidConfiguration {
                    reason: "verrou interne de matériaux cryptographiques DAM empoisonné"
                        .to_owned(),
                })?;
            if guard.bundle_fingerprint == new_fp {
                return Ok(false);
            }
        }
        let next_material = build_dam_crypto_material(
            self.config.endpoint_policy,
            self.config.timeouts,
            &bundle.dam_ca,
            &bundle.client_cert,
            &bundle.client_key,
            &bundle.signing_key_pkcs8,
            &bundle.dam_response_pub,
        )?;
        let mut write_guard =
            self.material
                .write()
                .map_err(|_| ConnectorError::InvalidConfiguration {
                    reason: "verrou d'écriture de matériaux cryptographiques DAM empoisonné"
                        .to_owned(),
                })?;
        *write_guard = Arc::new(next_material);
        Ok(true)
    }

    fn current_material(&self) -> Result<Arc<DamCryptoMaterial>, ConnectorError> {
        let guard = self
            .material
            .read()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "verrou interne de matériaux cryptographiques DAM empoisonné".to_owned(),
            })?;
        Ok(Arc::clone(&guard))
    }

    /// Interroge `GET /service/v1/integrations/capabilities` (sans `x-ovpt-actor`, signé `RFC 9421`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si le transport, mTLS, la signature de réponse ou le schéma échoue.
    ///
    /// # Sûreté à l'annulation
    /// Lecture idempotente sans effet de bord ; l'annulation ferme simplement la requête HTTP.
    pub async fn get_capabilities(&self) -> Result<DamCapabilitiesResponse, ConnectorError> {
        let (status, body, _corr) = self
            .send_signed_request(
                reqwest::Method::GET,
                "/service/v1/integrations/capabilities",
                None,
                None,
                None,
                false,
            )
            .await?;
        if status != 200 {
            return Err(classify_dam_error(status, &body));
        }
        let parsed: DamCapabilitiesResponse =
            serde_json::from_slice(&body).map_err(|_| ConnectorError::ContractViolation {
                reason: "réponse JSON capabilities DAM invalide".to_owned(),
            })?;
        if parsed.contract != self.config.contract || parsed.kind != "unleash" {
            return Err(ConnectorError::ContractViolation {
                reason: "contrat ou identité pair incohérents dans capabilities DAM".to_owned(),
            });
        }
        Ok(parsed)
    }

    /// Interroge `POST /service/v1/workspaces/{workspace_id}/integrations/capabilities`.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si l'acteur, mTLS, la signature ou la réponse échoue.
    ///
    /// # Sûreté à l'annulation
    /// Lecture idempotente sans effet externe.
    pub async fn workspace_capabilities(
        &self,
        workspace_id: Uuid,
        actor: &DamActorContext,
    ) -> Result<DamWorkspaceCapabilitiesResponse, ConnectorError> {
        if workspace_id.is_nil() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "workspace_id nul interdit".to_owned(),
            });
        }
        let path = format!("/service/v1/workspaces/{workspace_id}/integrations/capabilities");
        let (status, body, _corr) = self
            .send_signed_request(
                reqwest::Method::POST,
                &path,
                Some(actor),
                None,
                Some(b"{}"),
                false,
            )
            .await?;
        if status != 200 {
            return Err(classify_dam_error(status, &body));
        }
        serde_json::from_slice(&body).map_err(|_| ConnectorError::ContractViolation {
            reason: "réponse JSON workspace capabilities DAM invalide".to_owned(),
        })
    }

    /// Interroge `POST /service/v1/workspaces/{workspace_id}/authorization/check` (`1..=100` tuples).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si le lot dépasse 100 tuples ou si l'appel/signature échoue.
    ///
    /// # Sûreté à l'annulation
    /// Lecture idempotente sans réservation de budget ni effet externe.
    pub async fn authorization_check(
        &self,
        workspace_id: Uuid,
        actor: &DamActorContext,
        tuples: &[DamAuthzTuple],
    ) -> Result<DamAuthzCheckResponse, ConnectorError> {
        if workspace_id.is_nil() || tuples.is_empty() || tuples.len() > OVPT_DAM_MAX_AUTHZ_TUPLES {
            return Err(ConnectorError::InvalidConfiguration {
                reason: format!(
                    "authorization/check exige un workspace non nul et entre 1 et {OVPT_DAM_MAX_AUTHZ_TUPLES} tuples"
                ),
            });
        }
        let body_bytes = serde_json::to_vec(&json!({ "tuples": tuples })).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "échec de sérialisation authorization/check".to_owned(),
            }
        })?;
        let path = format!("/service/v1/workspaces/{workspace_id}/authorization/check");
        let (status, body, _corr) = self
            .send_signed_request(
                reqwest::Method::POST,
                &path,
                Some(actor),
                None,
                Some(&body_bytes),
                false,
            )
            .await?;
        if status != 200 {
            return Err(classify_dam_error(status, &body));
        }
        serde_json::from_slice(&body).map_err(|_| ConnectorError::ContractViolation {
            reason: "réponse JSON authorization/check DAM invalide".to_owned(),
        })
    }

    /// Exécute une action mandatée sur `POST /service/v1/workspaces/{ws}/grants/execute` (`INT-015`, `INT-T11`).
    ///
    /// Avant tout envoi réseau :
    /// 1. Valide la requête, l'acteur et le mandat borné (révocation, expiration, scope, budget).
    /// 2. Contrôle la cohérence de `Idempotency-Key` contre tout conflit de paramètres.
    /// 3. Persiste l'intention dans `ledger` et son journal d'audit.
    ///
    /// En cas d'interruption réseau ou `5xx` après envoi : consigne [`DamExecutionRecordState::OutcomeUnknown`]
    /// et retourne [`ConnectorError::OutcomeUnknown`] sans jamais réessayer automatiquement (`INV-035`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] sur refus local, refus signé DAM, fuite S3/SMB détectée ou `OutcomeUnknown`.
    ///
    /// # Sûreté à l'annulation
    /// Effet externe : l'intention est enregistrée avant dispatch ; une annulation en vol impose
    /// une réconciliation explicite via [`Self::reconcile_mandated_grant`].
    pub async fn execute_mandated_grant(
        &self,
        ledger: &mut DamGrantExecutionLedger,
        actor: &DamActorContext,
        input: &DamGrantExecuteInput,
    ) -> Result<DamGrantExecutionOutcome, ConnectorError> {
        input.validate()?;
        actor.validate()?;
        let request_hash = input.canonical_request_hash()?;
        let now_ms = self.config.clock.now_ms();

        // Vérifier le mandat localement AVANT toute consultation de cache ou d'envoi (INT-T11).
        Self::check_local_grant_or_audit(ledger, input, now_ms)?;

        if let Some(existing) = ledger.executions.get(&input.idempotency_key) {
            if existing.request_hash != request_hash {
                ledger.push_audit(DamAuditEntry {
                    timestamp_ms: now_ms,
                    kind: DamAuditEventKind::PreDispatchRejected,
                    grant_id: input.grant_id,
                    run_id: input.run_id.clone(),
                    idempotency_key: input.idempotency_key.clone(),
                    correlation_id: None,
                    detail: "conflit Idempotency-Key : paramètres divergents".to_owned(),
                });
                return Err(ConnectorError::ContractViolation {
                    reason: "Idempotency-Key réutilisée avec des paramètres divergents".to_owned(),
                });
            }
            if let DamExecutionRecordState::Executed { status, payload } = &existing.state {
                return Ok(DamGrantExecutionOutcome::Executed {
                    status: *status,
                    correlation_id: "local-idempotent-cache".to_owned(),
                    payload: payload.clone(),
                });
            }
            if matches!(existing.state, DamExecutionRecordState::OutcomeUnknown) {
                return Err(ConnectorError::OutcomeUnknown {
                    operation: input.operation.as_str().to_owned(),
                    reason: "exécution en issue inconnue : appeler reconcile_mandated_grant explicitement"
                        .to_owned(),
                });
            }
        }

        ledger.executions.insert(
            input.idempotency_key.clone(),
            DamExecutionRecord {
                input: input.clone(),
                request_hash,
                state: DamExecutionRecordState::PendingDispatch,
                budget_charged: false,
                dispatch_count: 0,
            },
        );
        ledger.push_audit(DamAuditEntry {
            timestamp_ms: now_ms,
            kind: DamAuditEventKind::IntentRecorded,
            grant_id: input.grant_id,
            run_id: input.run_id.clone(),
            idempotency_key: input.idempotency_key.clone(),
            correlation_id: None,
            detail: format!("intention enregistrée pour {}", input.operation.as_str()),
        });

        self.dispatch_grant_execution(ledger, actor, &input.idempotency_key, false)
            .await
    }

    /// Réconcilie explicitement après redémarrage ou `OutcomeUnknown` (`INT-T11`, `INV-035`).
    ///
    /// Re-vérifie impérativement la validité et la non-révocation du mandat localement AVANT
    /// d'émettre une requête re-signée avec un **nouveau nonce `RFC 9421`** et la **même
    /// `Idempotency-Key`**. Si le mandat a expiré ou été révoqué (localement ou côté DAM),
    /// garantit `0` commit et `0` double effet avec audit complet.
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] si l'enregistrement est absent, si le mandat est expiré/révoqué
    /// ou si le transport reste indisponible (`OutcomeUnknown`).
    ///
    /// # Sûreté à l'annulation
    /// Conserve l'état [`DamExecutionRecordState::OutcomeUnknown`] si annulée avant réception
    /// d'une réponse signée du DAM.
    pub async fn reconcile_mandated_grant(
        &self,
        ledger: &mut DamGrantExecutionLedger,
        actor: &DamActorContext,
        idempotency_key: &str,
    ) -> Result<DamGrantExecutionOutcome, ConnectorError> {
        let now_ms = self.config.clock.now_ms();
        let record_input = ledger
            .executions
            .get(idempotency_key)
            .map(|r| r.input.clone())
            .ok_or_else(|| ConnectorError::NotFound {
                resource: idempotency_key.to_owned(),
            })?;

        // INT-T11 : re-contrôle strict du mandat avant toute tentative de reprise post-redémarrage !
        Self::check_local_grant_or_audit(ledger, &record_input, now_ms)?;

        if let Some(existing) = ledger.executions.get(idempotency_key)
            && let DamExecutionRecordState::Executed { status, payload } = &existing.state
        {
            return Ok(DamGrantExecutionOutcome::Executed {
                status: *status,
                correlation_id: "reconciled-local".to_owned(),
                payload: payload.clone(),
            });
        }

        self.dispatch_grant_execution(ledger, actor, idempotency_key, true)
            .await
    }

    fn check_local_grant_or_audit(
        ledger: &mut DamGrantExecutionLedger,
        input: &DamGrantExecuteInput,
        now_ms: TimestampMs,
    ) -> Result<(), ConnectorError> {
        let Some(grant) = ledger.grants.get(&input.grant_id) else {
            ledger.push_audit(DamAuditEntry {
                timestamp_ms: now_ms,
                kind: DamAuditEventKind::PreDispatchRejected,
                grant_id: input.grant_id,
                run_id: input.run_id.clone(),
                idempotency_key: input.idempotency_key.clone(),
                correlation_id: None,
                detail: "mandat DAM inconnu dans le registre local".to_owned(),
            });
            return Err(ConnectorError::ScopeDenied {
                reason: "mandat DAM inconnu dans le registre local".to_owned(),
            });
        };
        if let Err(err) = grant.validate_for_execution(
            input.workspace_id,
            &input.run_id,
            input.asset_id,
            input.operation,
            input.bytes,
            now_ms,
        ) {
            ledger.push_audit(DamAuditEntry {
                timestamp_ms: now_ms,
                kind: DamAuditEventKind::PreDispatchRejected,
                grant_id: input.grant_id,
                run_id: input.run_id.clone(),
                idempotency_key: input.idempotency_key.clone(),
                correlation_id: None,
                detail: err.to_string(),
            });
            return Err(err);
        }
        Ok(())
    }

    async fn dispatch_grant_execution(
        &self,
        ledger: &mut DamGrantExecutionLedger,
        actor: &DamActorContext,
        idempotency_key: &str,
        is_reconcile: bool,
    ) -> Result<DamGrantExecutionOutcome, ConnectorError> {
        let input = ledger
            .executions
            .get(idempotency_key)
            .map(|r| r.input.clone())
            .ok_or_else(|| ConnectorError::NotFound {
                resource: idempotency_key.to_owned(),
            })?;
        let wire_bytes = serde_json::to_vec(&input.wire_body()).map_err(|_| {
            ConnectorError::InvalidConfiguration {
                reason: "échec de sérialisation du corps grants/execute".to_owned(),
            }
        })?;
        let path = format!(
            "/service/v1/workspaces/{}/grants/execute",
            input.workspace_id
        );
        let now_ms = self.config.clock.now_ms();

        if let Some(rec) = ledger.executions.get_mut(idempotency_key) {
            rec.dispatch_count = rec.dispatch_count.saturating_add(1);
        }
        ledger.push_audit(DamAuditEntry {
            timestamp_ms: now_ms,
            kind: DamAuditEventKind::Dispatched,
            grant_id: input.grant_id,
            run_id: input.run_id.clone(),
            idempotency_key: idempotency_key.to_owned(),
            correlation_id: None,
            detail: if is_reconcile {
                "réconciliation idempotente re-signée avec nouveau nonce RFC 9421".to_owned()
            } else {
                "envoi grants/execute signé RFC 9421".to_owned()
            },
        });

        let send_res = self
            .send_signed_request(
                reqwest::Method::POST,
                &path,
                Some(actor),
                Some(idempotency_key),
                Some(&wire_bytes),
                true,
            )
            .await;

        let after_ms = self.config.clock.now_ms();
        match send_res {
            Err(err) => {
                if let Some(rec) = ledger.executions.get_mut(idempotency_key) {
                    rec.state = DamExecutionRecordState::OutcomeUnknown;
                }
                ledger.push_audit(DamAuditEntry {
                    timestamp_ms: after_ms,
                    kind: DamAuditEventKind::OutcomeUnknown,
                    grant_id: input.grant_id,
                    run_id: input.run_id.clone(),
                    idempotency_key: idempotency_key.to_owned(),
                    correlation_id: None,
                    detail: err.to_string(),
                });
                Err(err)
            }
            Ok((status, body, corr_id)) => Self::handle_grant_execute_response(
                ledger,
                &input,
                idempotency_key,
                is_reconcile,
                after_ms,
                status,
                &body,
                corr_id,
            ),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "projection atomique d'une réponse signée grants/execute dans le registre"
    )]
    fn handle_grant_execute_response(
        ledger: &mut DamGrantExecutionLedger,
        input: &DamGrantExecuteInput,
        idempotency_key: &str,
        is_reconcile: bool,
        after_ms: TimestampMs,
        status: u16,
        body: &[u8],
        corr_id: String,
    ) -> Result<DamGrantExecutionOutcome, ConnectorError> {
        let parsed: Value =
            serde_json::from_slice(body).map_err(|_| ConnectorError::ContractViolation {
                reason: "corps JSON grants/execute invalide".to_owned(),
            })?;

        if status == 200 || status == 201 {
            return Self::record_grant_executed(
                ledger,
                input,
                idempotency_key,
                is_reconcile,
                after_ms,
                status,
                parsed,
                corr_id,
            );
        }

        let code = parsed
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("DAM_ERROR")
            .to_owned();

        if status == 409 && code == "GUARD_APPROVAL_REQUIRED" {
            return Self::record_guard_approval_required(
                ledger,
                input,
                idempotency_key,
                after_ms,
                &parsed,
                corr_id,
            );
        }

        if matches!(
            code.as_str(),
            "GRANT_REVOKED" | "GRANT_EPOCH_INVALID" | "CONNECTOR_DISABLED"
        ) && let Some(grant) = ledger.grants.get_mut(&input.grant_id)
        {
            grant.revoke(format!("révoqué côté DAM ({code})"));
        }
        if let Some(rec) = ledger.executions.get_mut(idempotency_key) {
            rec.state = DamExecutionRecordState::Rejected { code: code.clone() };
        }
        ledger.push_audit(DamAuditEntry {
            timestamp_ms: after_ms,
            kind: DamAuditEventKind::RemoteRejected,
            grant_id: input.grant_id,
            run_id: input.run_id.clone(),
            idempotency_key: idempotency_key.to_owned(),
            correlation_id: Some(corr_id),
            detail: format!("HTTP {status} {code}"),
        });
        Err(classify_dam_error(status, body))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "enregistrement atomique d'une exécution DAM 200/201 dans le registre"
    )]
    fn record_grant_executed(
        ledger: &mut DamGrantExecutionLedger,
        input: &DamGrantExecuteInput,
        idempotency_key: &str,
        is_reconcile: bool,
        after_ms: TimestampMs,
        status: u16,
        parsed: Value,
        corr_id: String,
    ) -> Result<DamGrantExecutionOutcome, ConnectorError> {
        verify_no_storage_credentials(&parsed)?;
        let mut charge_budget = false;
        if let Some(rec) = ledger.executions.get_mut(idempotency_key) {
            rec.state = DamExecutionRecordState::Executed {
                status,
                payload: parsed.clone(),
            };
            if !rec.budget_charged {
                rec.budget_charged = true;
                charge_budget = true;
            }
        }
        if charge_budget && let Some(grant) = ledger.grants.get_mut(&input.grant_id) {
            grant.record_consumed(input.bytes);
        }
        ledger.push_audit(DamAuditEntry {
            timestamp_ms: after_ms,
            kind: if is_reconcile {
                DamAuditEventKind::Reconciled
            } else {
                DamAuditEventKind::Executed
            },
            grant_id: input.grant_id,
            run_id: input.run_id.clone(),
            idempotency_key: idempotency_key.to_owned(),
            correlation_id: Some(corr_id.clone()),
            detail: format!("HTTP {status} vérifié Ed25519"),
        });
        Ok(DamGrantExecutionOutcome::Executed {
            status,
            correlation_id: corr_id,
            payload: parsed,
        })
    }

    fn record_guard_approval_required(
        ledger: &mut DamGrantExecutionLedger,
        input: &DamGrantExecuteInput,
        idempotency_key: &str,
        after_ms: TimestampMs,
        parsed: &Value,
        corr_id: String,
    ) -> Result<DamGrantExecutionOutcome, ConnectorError> {
        let evaluation_id = parsed
            .get("evaluation_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let audit_ref = parsed
            .get("audit_ref")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let constraints = parsed
            .get("constraints")
            .cloned()
            .unwrap_or(Value::Array(Vec::new()));
        if evaluation_id.is_empty() || audit_ref.is_empty() {
            return Err(ConnectorError::ContractViolation {
                reason: "réponse 409 GUARD_APPROVAL_REQUIRED sans evaluation_id/audit_ref"
                    .to_owned(),
            });
        }
        if let Some(rec) = ledger.executions.get_mut(idempotency_key) {
            rec.state = DamExecutionRecordState::GuardApprovalRequired {
                evaluation_id: evaluation_id.clone(),
                audit_ref: audit_ref.clone(),
            };
        }
        ledger.push_audit(DamAuditEntry {
            timestamp_ms: after_ms,
            kind: DamAuditEventKind::GuardApprovalRequired,
            grant_id: input.grant_id,
            run_id: input.run_id.clone(),
            idempotency_key: idempotency_key.to_owned(),
            correlation_id: Some(corr_id.clone()),
            detail: format!("AI-Guard approval required: {evaluation_id}"),
        });
        Ok(DamGrantExecutionOutcome::GuardApprovalRequired {
            correlation_id: corr_id,
            evaluation_id,
            audit_ref,
            constraints,
        })
    }

    async fn send_signed_request(
        &self,
        method: reqwest::Method,
        relative_path: &str,
        actor: Option<&DamActorContext>,
        idempotency_key: Option<&str>,
        body: Option<&[u8]>,
        is_write: bool,
    ) -> Result<(u16, Vec<u8>, String), ConnectorError> {
        if self.config.bridge_dir.is_some() {
            let _ = self.reload_bridge_materials()?;
        }
        let material = self.current_material()?;

        let base_trimmed = self.config.dam_url.as_str().trim_end_matches('/');
        let rel_trimmed = relative_path.trim_start_matches('/');
        let full_url_str = format!("{base_trimmed}/{rel_trimmed}");
        let url = self.config.endpoint_policy.validate_url(&full_url_str)?;

        let correlation_id = Uuid::new_v4().to_string();
        let now_unix = self.config.clock.now_ms().as_i64() / 1_000;
        let actor_header = match actor {
            Some(ctx) => Some(ctx.encode_header()?),
            None => None,
        };
        let body_slice = body.unwrap_or(&[]);

        let signed_headers = self.sign_rfc9421_request(
            &material.signing_key,
            method.as_str(),
            url.as_str(),
            &correlation_id,
            actor_header.as_deref(),
            idempotency_key,
            body_slice,
            now_unix,
        )?;

        let mut req_builder = material.client.request(method, url);
        for (name, value) in &signed_headers {
            req_builder = req_builder.header(name.as_str(), value.as_str());
        }
        if !body_slice.is_empty() {
            req_builder = req_builder.body(body_slice.to_vec());
        }
        let req = req_builder
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "échec de construction de la requête signée DAM".to_owned(),
            })?;

        let response = material.client.execute(req).await.map_err(|err| {
            let reason = sanitize_dam_reqwest_error(&err);
            if is_write {
                ConnectorError::OutcomeUnknown {
                    operation: "dam.grants.execute".to_owned(),
                    reason,
                }
            } else {
                ConnectorError::TransportUnavailable { reason }
            }
        })?;

        let status = response.status();
        let headers = response.headers().clone();
        if status.is_redirection() {
            return Err(ConnectorError::ContractViolation {
                reason: format!(
                    "redirection HTTP {} refusée sur le pont DAM",
                    status.as_u16()
                ),
            });
        }

        let resp_body = read_bounded_dam_response(response, is_write).await?;

        if status.is_server_error() && is_write {
            return Err(ConnectorError::OutcomeUnknown {
                operation: "dam.grants.execute".to_owned(),
                reason: format!(
                    "réponse HTTP {} après envoi grants/execute",
                    status.as_u16()
                ),
            });
        }

        // Vérification obligatoire de la signature Ed25519 de la réponse DAM avant toute interprétation !
        let verify_now_unix = self.config.clock.now_ms().as_i64() / 1_000;
        self.verify_rfc9421_response(
            &material.response_pub_keys,
            status.as_u16(),
            &headers,
            &resp_body,
            &correlation_id,
            verify_now_unix,
        )?;

        Ok((status.as_u16(), resp_body, correlation_id))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "composants canoniques RFC 9421 pour la surface service DAM"
    )]
    fn sign_rfc9421_request(
        &self,
        signing_key: &Ed25519KeyPair,
        method: &str,
        target_uri: &str,
        correlation_id: &str,
        actor_header: Option<&str>,
        idempotency_key: Option<&str>,
        body: &[u8],
        now_unix: i64,
    ) -> Result<Vec<(String, String)>, ConnectorError> {
        let mut nonce_raw = [0u8; NONCE_RAW_BYTES];
        getrandom::fill(&mut nonce_raw).map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "échec CSPRNG lors de la génération du nonce RFC 9421".to_owned(),
        })?;
        let nonce = URL_SAFE_NO_PAD.encode(nonce_raw);
        let created = now_unix;
        let expires = created.saturating_add(OVPT_DAM_DEFAULT_SIGNATURE_TTL_SECS);

        let mut headers: Vec<(String, String)> = vec![
            ("x-ovpt-contract".to_owned(), self.config.contract.clone()),
            (
                "x-ovpt-correlation-id".to_owned(),
                correlation_id.to_owned(),
            ),
        ];
        let mut covered: Vec<String> = vec![
            "@method".to_owned(),
            "@target-uri".to_owned(),
            "x-ovpt-contract".to_owned(),
            "x-ovpt-correlation-id".to_owned(),
        ];

        if let Some(actor) = actor_header {
            headers.push(("x-ovpt-actor".to_owned(), actor.to_owned()));
            covered.push("x-ovpt-actor".to_owned());
        }
        if let Some(idem) = idempotency_key {
            headers.push(("idempotency-key".to_owned(), idem.to_owned()));
            covered.push("idempotency-key".to_owned());
        }
        if !body.is_empty() {
            let content_digest = compute_content_digest(body);
            headers.push((
                CONTENT_TYPE.as_str().to_owned(),
                "application/json".to_owned(),
            ));
            headers.push(("content-digest".to_owned(), content_digest));
            covered.push("content-type".to_owned());
            covered.push("content-digest".to_owned());
        }

        let comp_list = covered
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(" ");
        let sig_params = format!(
            "({comp_list});created={created};expires={expires};nonce=\"{nonce}\";alg=\"ed25519\";keyid=\"{}\"",
            self.config.key_id
        );

        let mut base = String::new();
        for comp in &covered {
            let val = match comp.as_str() {
                "@method" => method,
                "@target-uri" => target_uri,
                hdr => headers
                    .iter()
                    .find(|(k, _)| k == hdr)
                    .map(|(_, v)| v.as_str())
                    .ok_or_else(|| ConnectorError::InvalidConfiguration {
                        reason: format!("en-tête RFC 9421 manquant : {hdr}"),
                    })?,
            };
            let _ = writeln!(base, "\"{comp}\": {val}");
        }
        let _ = write!(base, "\"@signature-params\": {sig_params}");

        let sig = signing_key.sign(base.as_bytes());
        headers.push(("signature-input".to_owned(), format!("sig1={sig_params}")));
        headers.push((
            "signature".to_owned(),
            format!("sig1=:{}:", STANDARD.encode(sig.as_ref())),
        ));
        Ok(headers)
    }

    fn verify_rfc9421_response(
        &self,
        response_pub_keys: &[[u8; 32]],
        status: u16,
        headers: &HeaderMap,
        body: &[u8],
        expected_correlation_id: &str,
        now_unix: i64,
    ) -> Result<(), ConnectorError> {
        let contract = single_header_str(headers, "x-ovpt-contract").ok_or_else(|| {
            ConnectorError::ContractViolation {
                reason: "en-tête x-ovpt-contract absent ou dupliqué dans la réponse DAM".to_owned(),
            }
        })?;
        if contract != self.config.contract {
            return Err(ConnectorError::ContractViolation {
                reason: "x-ovpt-contract de réponse DAM incompatible".to_owned(),
            });
        }

        let corr = single_header_str(headers, "x-ovpt-correlation-id").ok_or_else(|| {
            ConnectorError::ContractViolation {
                reason: "x-ovpt-correlation-id absent ou dupliqué dans la réponse DAM".to_owned(),
            }
        })?;
        if corr != expected_correlation_id {
            return Err(ConnectorError::ContractViolation {
                reason: "x-ovpt-correlation-id de réponse DAM divergent de la requête".to_owned(),
            });
        }

        let sig_input_raw = single_header_str(headers, "signature-input").ok_or_else(|| {
            ConnectorError::ContractViolation {
                reason: "en-tête signature-input absent ou dupliqué dans la réponse DAM".to_owned(),
            }
        })?;
        let sig_raw = single_header_str(headers, "signature").ok_or_else(|| {
            ConnectorError::ContractViolation {
                reason: "en-tête signature absent ou dupliqué dans la réponse DAM".to_owned(),
            }
        })?;

        let parsed = parse_rfc9421_signature_input(sig_input_raw)?;
        let sig_bytes = parse_rfc9421_signature_value(sig_raw)?;

        if let Some(ref expected_kid) = self.config.response_key_id
            && parsed.keyid != *expected_kid
        {
            return Err(ConnectorError::ContractViolation {
                reason: "keyid de signature de réponse DAM inattendu".to_owned(),
            });
        }

        if parsed.created <= 0
            || parsed.expires < parsed.created
            || parsed.expires.saturating_sub(parsed.created) > OVPT_DAM_MAX_SIGNATURE_WINDOW_SECS
            || parsed.created > now_unix.saturating_add(OVPT_DAM_MAX_CLOCK_SKEW_SECS)
            || parsed.expires < now_unix.saturating_sub(OVPT_DAM_MAX_CLOCK_SKEW_SECS)
        {
            return Err(ConnectorError::ContractViolation {
                reason: "fenêtre temporelle de signature de réponse DAM invalide ou expirée"
                    .to_owned(),
            });
        }

        let must_cover = |comp: &str| {
            if parsed.covered.iter().any(|c| c == comp) {
                Ok(())
            } else {
                Err(ConnectorError::ContractViolation {
                    reason: format!("composant RFC 9421 manquant dans la réponse DAM : {comp}"),
                })
            }
        };
        must_cover("@status")?;
        must_cover("x-ovpt-contract")?;
        must_cover("x-ovpt-correlation-id")?;
        if !body.is_empty() {
            must_cover("content-digest")?;
            let declared = single_header_str(headers, "content-digest").ok_or_else(|| {
                ConnectorError::ContractViolation {
                    reason: "en-tête content-digest absent sur réponse DAM non vide".to_owned(),
                }
            })?;
            let expected = compute_content_digest(body);
            if declared != expected {
                return Err(ConnectorError::ContractViolation {
                    reason: "Content-Digest SHA-256 de réponse DAM invalide".to_owned(),
                });
            }
        }

        let base = build_rfc9421_response_signature_base(&parsed, status, headers)?;
        let verified = response_pub_keys.iter().any(|pub_raw| {
            UnparsedPublicKey::new(&ED25519, pub_raw)
                .verify(base.as_bytes(), &sig_bytes)
                .is_ok()
        });
        if !verified {
            return Err(ConnectorError::ContractViolation {
                reason: "signature Ed25519 de réponse DAM invalide (fail-closed)".to_owned(),
            });
        }
        Ok(())
    }
}

fn build_rfc9421_response_signature_base(
    parsed: &ParsedSigInput,
    status: u16,
    headers: &HeaderMap,
) -> Result<String, ConnectorError> {
    let mut base = String::new();
    for comp in &parsed.covered {
        let val = if comp == "@status" {
            status.to_string()
        } else if comp.starts_with('@') {
            return Err(ConnectorError::ContractViolation {
                reason: format!("composant dérivé RFC 9421 non supporté : {comp}"),
            });
        } else {
            single_header_str(headers, comp)
                .ok_or_else(|| ConnectorError::ContractViolation {
                    reason: format!("en-tête couvert absent dans la réponse DAM : {comp}"),
                })?
                .to_owned()
        };
        let _ = writeln!(base, "\"{comp}\": {val}");
    }
    let _ = write!(base, "\"@signature-params\": {}", parsed.raw_params);
    Ok(base)
}

struct DamBridgeBundle {
    dam_ca: Vec<u8>,
    client_cert: Vec<u8>,
    client_key: Zeroizing<Vec<u8>>,
    signing_key_pkcs8: Zeroizing<Vec<u8>>,
    dam_response_pub: Vec<u8>,
}

enum ConfinedReadFailure {
    TransientNotFound,
    Fatal(ConnectorError),
}

fn read_dam_bridge_bundle(bridge_dir: &Path) -> Result<DamBridgeBundle, ConnectorError> {
    if bridge_dir.as_os_str().is_empty()
        || bridge_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "chemin de répertoire bridge DAM invalide ou contenant '..'".to_owned(),
        });
    }

    for attempt in 0..2 {
        let canon_dir = match fs::canonicalize(bridge_dir) {
            Ok(path) => path,
            Err(err) if attempt == 0 && err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "répertoire bridge DAM introuvable ou illisible".to_owned(),
                });
            }
        };
        if !canon_dir.is_dir() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "le chemin bridge DAM n'est pas un répertoire".to_owned(),
            });
        }

        let data_link_before = fs::read_link(canon_dir.join("..data")).ok();
        let read_all = || -> Result<DamBridgeBundle, ConfinedReadFailure> {
            let dam_ca = read_confined_bridge_file(&canon_dir, "dam-ca.crt")?.to_vec();
            let client_cert = read_confined_bridge_file(&canon_dir, "client.crt")?.to_vec();
            let client_key = read_confined_bridge_file(&canon_dir, "client.key")?;
            let signing_key_pkcs8 = read_confined_bridge_file(&canon_dir, "signing.key")?;
            let dam_response_pub =
                read_confined_bridge_file(&canon_dir, "dam-response.pub")?.to_vec();
            Ok(DamBridgeBundle {
                dam_ca,
                client_cert,
                client_key,
                signing_key_pkcs8,
                dam_response_pub,
            })
        };

        let bundle = match read_all() {
            Ok(bundle) => bundle,
            Err(ConfinedReadFailure::TransientNotFound) if attempt == 0 => continue,
            Err(ConfinedReadFailure::TransientNotFound) => {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "fichier PKI DAM manquant lors de la lecture du bundle".to_owned(),
                });
            }
            Err(ConfinedReadFailure::Fatal(err)) => return Err(err),
        };

        let data_link_after = fs::read_link(canon_dir.join("..data")).ok();
        if data_link_before != data_link_after {
            if attempt == 0 {
                continue;
            }
            return Err(ConnectorError::InvalidConfiguration {
                reason: "rotation atomique concurrente instable dans le répertoire bridge DAM"
                    .to_owned(),
            });
        }
        return Ok(bundle);
    }

    Err(ConnectorError::InvalidConfiguration {
        reason: "échec de lecture confinée du répertoire bridge DAM".to_owned(),
    })
}

fn read_confined_bridge_file(
    canon_dir: &Path,
    file_name: &str,
) -> Result<Zeroizing<Vec<u8>>, ConfinedReadFailure> {
    let resolved = resolve_confined_bridge_path(canon_dir, file_name)?;
    read_bounded_regular_bridge_file(&resolved, file_name)
}

fn resolve_confined_bridge_path(
    canon_dir: &Path,
    file_name: &str,
) -> Result<PathBuf, ConfinedReadFailure> {
    let mut comps = Path::new(file_name).components();
    let single_normal =
        matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none();
    if file_name.is_empty()
        || !single_normal
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.bytes().any(|b| b == 0 || b.is_ascii_control())
    {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: "nom de fichier PKI DAM invalide".to_owned(),
            },
        ));
    }

    let candidate = canon_dir.join(file_name);
    let sym_meta = match fs::symlink_metadata(&candidate) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConfinedReadFailure::TransientNotFound);
        }
        Err(_) => {
            return Err(ConfinedReadFailure::Fatal(
                ConnectorError::InvalidConfiguration {
                    reason: format!("fichier PKI DAM illisible : {file_name}"),
                },
            ));
        }
    };
    if sym_meta.file_type().is_symlink()
        && let Ok(target) = fs::read_link(&candidate)
        && target
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: format!("traversée '..' interdite dans le symlink PKI DAM : {file_name}"),
            },
        ));
    }

    let resolved = match fs::canonicalize(&candidate) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConfinedReadFailure::TransientNotFound);
        }
        Err(_) => {
            return Err(ConfinedReadFailure::Fatal(
                ConnectorError::InvalidConfiguration {
                    reason: format!("résolution canonique PKI DAM refusée : {file_name}"),
                },
            ));
        }
    };
    if !resolved.starts_with(canon_dir) || resolved == canon_dir {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: format!("symlink PKI DAM hors répertoire bridge refusé : {file_name}"),
            },
        ));
    }
    Ok(resolved)
}

fn read_bounded_regular_bridge_file(
    resolved: &Path,
    file_name: &str,
) -> Result<Zeroizing<Vec<u8>>, ConfinedReadFailure> {
    let meta = match fs::metadata(resolved) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConfinedReadFailure::TransientNotFound);
        }
        Err(_) => {
            return Err(ConfinedReadFailure::Fatal(
                ConnectorError::InvalidConfiguration {
                    reason: format!("métadonnées PKI DAM illisibles : {file_name}"),
                },
            ));
        }
    };
    let max_u64 = u64::try_from(MAX_BRIDGE_FILE_BYTES).unwrap_or(u64::MAX);
    if !meta.is_file() {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: format!("fichier PKI DAM non régulier refusé : {file_name}"),
            },
        ));
    }
    if meta.len() == 0 {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: format!("fichier PKI DAM vide refusé : {file_name}"),
            },
        ));
    }
    if meta.len() > max_u64 {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: format!(
                    "fichier PKI DAM dépasse la borne de {MAX_BRIDGE_FILE_BYTES} octets : {file_name}"
                ),
            },
        ));
    }

    let file = match fs::File::open(resolved) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConfinedReadFailure::TransientNotFound);
        }
        Err(_) => {
            return Err(ConfinedReadFailure::Fatal(
                ConnectorError::InvalidConfiguration {
                    reason: format!("ouverture du fichier PKI DAM refusée : {file_name}"),
                },
            ));
        }
    };
    let opened_meta = file.metadata().map_err(|_| {
        ConfinedReadFailure::Fatal(ConnectorError::InvalidConfiguration {
            reason: format!("métadonnées du fichier PKI DAM illisibles : {file_name}"),
        })
    })?;
    if !opened_meta.is_file() {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: format!("fichier PKI DAM non régulier refusé : {file_name}"),
            },
        ));
    }

    let mut content = Zeroizing::new(Vec::new());
    file.take(max_u64.saturating_add(1))
        .read_to_end(&mut content)
        .map_err(|_| {
            ConfinedReadFailure::Fatal(ConnectorError::InvalidConfiguration {
                reason: format!("échec de lecture du fichier PKI DAM : {file_name}"),
            })
        })?;
    if content.is_empty() {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: format!("fichier PKI DAM vide refusé : {file_name}"),
            },
        ));
    }
    if content.len() > MAX_BRIDGE_FILE_BYTES {
        return Err(ConfinedReadFailure::Fatal(
            ConnectorError::InvalidConfiguration {
                reason: format!(
                    "fichier PKI DAM dépasse la borne de {MAX_BRIDGE_FILE_BYTES} octets : {file_name}"
                ),
            },
        ));
    }
    Ok(content)
}

fn compute_bundle_fingerprint(
    dam_ca_pem: &[u8],
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    signing_key_pkcs8_pem: &[u8],
    dam_response_pub_pem: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"ovpt-dam-bridge-bundle-v1\0");
    for part in [
        dam_ca_pem,
        client_cert_pem,
        client_key_pem,
        signing_key_pkcs8_pem,
        dam_response_pub_pem,
    ] {
        let len = u64::try_from(part.len()).unwrap_or(u64::MAX);
        hasher.update(len.to_be_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

fn build_dam_crypto_material(
    endpoint_policy: OvptDamEndpointPolicy,
    timeouts: HttpTimeouts,
    dam_ca_pem: &[u8],
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    signing_key_pkcs8_pem: &[u8],
    dam_response_pub_pem: &[u8],
) -> Result<DamCryptoMaterial, ConnectorError> {
    let signing_key = parse_ed25519_signing_key_pem(signing_key_pkcs8_pem)?;
    let response_pub_keys = parse_ed25519_public_pems(dam_response_pub_pem)?;
    let identity = combine_mtls_identity(client_cert_pem, client_key_pem)?;
    let ca_certs = reqwest::Certificate::from_pem_bundle(dam_ca_pem).map_err(|_| {
        ConnectorError::InvalidConfiguration {
            reason: "échec de chargement du bundle CA dam-ca.crt".to_owned(),
        }
    })?;
    if ca_certs.is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "dam-ca.crt vide".to_owned(),
        });
    }

    let allow_loopback_only = matches!(
        endpoint_policy,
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
        .identity(identity)
        .tls_certs_only(ca_certs)
        .connect_timeout(Duration::from_millis(timeouts.connect_ms.max(1)))
        .read_timeout(Duration::from_millis(timeouts.read_ms.max(1)))
        .timeout(Duration::from_millis(timeouts.total_ms.max(1)))
        .build()
        .map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "échec de construction du client mTLS rustls vers OVPT-DAM".to_owned(),
        })?;

    let bundle_fingerprint = compute_bundle_fingerprint(
        dam_ca_pem,
        client_cert_pem,
        client_key_pem,
        signing_key_pkcs8_pem,
        dam_response_pub_pem,
    );

    Ok(DamCryptoMaterial {
        bundle_fingerprint,
        client,
        signing_key,
        response_pub_keys,
    })
}

/// Vérifie récursivement qu'aucun credential S3 ou SMB n'apparaît dans un payload DAM (`INT-015`).
///
/// # Errors
/// Retourne [`ConnectorError::ContractViolation`] dès qu'une clé ou valeur interdite est détectée.
pub fn verify_no_storage_credentials(value: &Value) -> Result<(), ConnectorError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "aws_access_key_id"
                        | "aws_secret_access_key"
                        | "aws_session_token"
                        | "s3_access_key"
                        | "s3_secret_key"
                        | "s3_credentials"
                        | "smb_password"
                        | "smb_username"
                        | "smb_secret"
                        | "ntlm_hash"
                        | "presigned_url"
                        | "bucket_credentials"
                ) {
                    return Err(ConnectorError::ContractViolation {
                        reason: format!(
                            "clé de credential stockage S3/SMB interdite dans réponse DAM (INT-015) : {k}"
                        ),
                    });
                }
                if lower == "storage_credentials" && v.as_str() != Some("forbidden") {
                    return Err(ConnectorError::ContractViolation {
                        reason: "storage_credentials doit valoir exactement 'forbidden' (INT-015)"
                            .to_owned(),
                    });
                }
                verify_no_storage_credentials(v)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                verify_no_storage_credentials(item)?;
            }
            Ok(())
        }
        Value::String(s) => {
            let lower = s.to_ascii_lowercase();
            if lower.starts_with("smb://")
                || lower.starts_with("s3://")
                || s.contains("PRIVATE KEY")
                || s.contains("AKIA")
            {
                return Err(ConnectorError::ContractViolation {
                    reason: "référence stockage S3/SMB ou secret interdit détecté dans réponse DAM (INT-015)"
                        .to_owned(),
                });
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn compute_content_digest(body: &[u8]) -> String {
    let hash = Sha256::digest(body);
    format!("sha-256=:{}:", STANDARD.encode(hash))
}

fn validate_header_token(value: &str, field: &str) -> Result<(), ConnectorError> {
    if value.is_empty()
        || value.len() > 128
        || value
            .bytes()
            .any(|b| !b.is_ascii_graphic() || b == b'"' || b == b'\\')
    {
        return Err(ConnectorError::InvalidConfiguration {
            reason: format!("valeur invalide pour {field}"),
        });
    }
    Ok(())
}

fn decode_pem_block(
    pem_bytes: &[u8],
    expected_label: &str,
) -> Result<Zeroizing<Vec<u8>>, ConnectorError> {
    let text =
        std::str::from_utf8(pem_bytes).map_err(|_| ConnectorError::InvalidConfiguration {
            reason: format!("PEM {expected_label} non UTF-8"),
        })?;
    let begin_marker = format!("-----BEGIN {expected_label}-----");
    let end_marker = format!("-----END {expected_label}-----");
    let (_, after_begin) =
        text.split_once(&begin_marker)
            .ok_or_else(|| ConnectorError::InvalidConfiguration {
                reason: format!("en-tête PEM '{begin_marker}' manquant"),
            })?;
    let (body_part, _) = after_begin.split_once(&end_marker).ok_or_else(|| {
        ConnectorError::InvalidConfiguration {
            reason: format!("pied PEM '{end_marker}' manquant"),
        }
    })?;
    let b64 = Zeroizing::new(
        body_part
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect::<String>(),
    );
    let decoded =
        STANDARD
            .decode(b64.as_bytes())
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: format!("contenu base64 PEM {expected_label} invalide"),
            })?;
    if decoded.is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: format!("bloc PEM {expected_label} vide"),
        });
    }
    Ok(Zeroizing::new(decoded))
}

fn parse_ed25519_signing_key_pem(pem_bytes: &[u8]) -> Result<Ed25519KeyPair, ConnectorError> {
    let der = decode_pem_block(pem_bytes, "PRIVATE KEY")?;
    Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der).map_err(|_| {
        ConnectorError::InvalidConfiguration {
            reason: "clé privée Ed25519 PKCS#8 (signing.key) invalide".to_owned(),
        }
    })
}

fn parse_ed25519_public_pems(pem_bytes: &[u8]) -> Result<Vec<[u8; 32]>, ConnectorError> {
    let text =
        std::str::from_utf8(pem_bytes).map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "PEM PUBLIC KEY non UTF-8 dans dam-response.pub".to_owned(),
        })?;
    let mut remaining = text.trim();
    if remaining.is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "dam-response.pub vide".to_owned(),
        });
    }
    let mut keys: Vec<[u8; 32]> = Vec::new();
    while !remaining.is_empty() {
        if keys.len() >= MAX_RESPONSE_PUB_KEYS {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "trop de blocs PUBLIC KEY dans dam-response.pub".to_owned(),
            });
        }
        let Some(after_begin) = remaining.strip_prefix(BEGIN_PUBLIC_KEY_PEM) else {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "bloc PEM PUBLIC KEY malformé dans dam-response.pub".to_owned(),
            });
        };
        let Some((body_part, after_end)) = after_begin.split_once(END_PUBLIC_KEY_PEM) else {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "pied PEM '-----END PUBLIC KEY-----' manquant dans dam-response.pub"
                    .to_owned(),
            });
        };
        if body_part.contains("-----BEGIN") {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "bloc PEM PUBLIC KEY imbriqué ou tronqué dans dam-response.pub".to_owned(),
            });
        }
        let b64: String = body_part
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        let der =
            STANDARD
                .decode(b64.as_bytes())
                .map_err(|_| ConnectorError::InvalidConfiguration {
                    reason: "contenu base64 PEM PUBLIC KEY invalide dans dam-response.pub"
                        .to_owned(),
                })?;
        if der.len() != ED25519_SPKI_PREFIX.len() + 32
            || der.get(..ED25519_SPKI_PREFIX.len()) != Some(ED25519_SPKI_PREFIX.as_slice())
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "clé publique Ed25519 SPKI (dam-response.pub) invalide".to_owned(),
            });
        }
        let raw_slice = der.get(ED25519_SPKI_PREFIX.len()..).ok_or_else(|| {
            ConnectorError::InvalidConfiguration {
                reason: "longueur SPKI Ed25519 invalide".to_owned(),
            }
        })?;
        let key: [u8; 32] =
            raw_slice
                .try_into()
                .map_err(|_| ConnectorError::InvalidConfiguration {
                    reason: "clé publique Ed25519 doit mesurer exactement 32 octets".to_owned(),
                })?;
        if !keys.contains(&key) {
            keys.push(key);
        }
        remaining = after_end.trim();
    }
    if keys.is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "aucune clé publique Ed25519 valide dans dam-response.pub".to_owned(),
        });
    }
    Ok(keys)
}

fn combine_mtls_identity(
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<reqwest::Identity, ConnectorError> {
    if cert_pem.is_empty() || key_pem.is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "client.crt et client.key sont obligatoires pour mTLS DAM".to_owned(),
        });
    }
    let mut combined = Zeroizing::new(Vec::with_capacity(cert_pem.len() + key_pem.len() + 2));
    combined.extend_from_slice(cert_pem);
    if !combined.ends_with(b"\n") {
        combined.push(b'\n');
    }
    combined.extend_from_slice(key_pem);
    reqwest::Identity::from_pem(&combined).map_err(|_| ConnectorError::InvalidConfiguration {
        reason: "paire mTLS client.crt + client.key PEM invalide".to_owned(),
    })
}

fn single_header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let hdr_name = HeaderName::from_bytes(name.as_bytes()).ok()?;
    let mut values = headers.get_all(&hdr_name).iter();
    let first: &HeaderValue = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

struct ParsedSigInput {
    covered: Vec<String>,
    raw_params: String,
    created: i64,
    expires: i64,
    keyid: String,
}

fn parse_rfc9421_signature_input(header_val: &str) -> Result<ParsedSigInput, ConnectorError> {
    let invalid = || ConnectorError::ContractViolation {
        reason: "en-tête signature-input RFC 9421 invalide".to_owned(),
    };
    let raw_params = header_val
        .trim()
        .strip_prefix("sig1=")
        .ok_or_else(invalid)?;
    let (list_part, rest) = raw_params
        .strip_prefix('(')
        .and_then(|s| s.split_once(')'))
        .ok_or_else(invalid)?;
    let mut covered = Vec::new();
    for tok in list_part.split_whitespace() {
        let inner = tok
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .ok_or_else(invalid)?;
        if covered.iter().any(|existing| existing == inner) {
            return Err(invalid());
        }
        covered.push(inner.to_owned());
    }
    if covered.is_empty() || !rest.starts_with(';') {
        return Err(invalid());
    }
    let mut created: Option<i64> = None;
    let mut expires: Option<i64> = None;
    let mut alg: Option<String> = None;
    let mut keyid: Option<String> = None;
    let mut nonce: Option<String> = None;

    for part in rest.get(1..).unwrap_or("").split(';') {
        let (k, v) = part.split_once('=').ok_or_else(invalid)?;
        match k {
            "created" => {
                if created.is_some() {
                    return Err(invalid());
                }
                created = Some(v.parse::<i64>().map_err(|_| invalid())?);
            }
            "expires" => {
                if expires.is_some() {
                    return Err(invalid());
                }
                expires = Some(v.parse::<i64>().map_err(|_| invalid())?);
            }
            "alg" => {
                if alg.is_some() {
                    return Err(invalid());
                }
                alg = Some(unquote_sf(v).ok_or_else(invalid)?.to_owned());
            }
            "keyid" => {
                if keyid.is_some() {
                    return Err(invalid());
                }
                keyid = Some(unquote_sf(v).ok_or_else(invalid)?.to_owned());
            }
            "nonce" => {
                if nonce.is_some() {
                    return Err(invalid());
                }
                let n = unquote_sf(v).ok_or_else(invalid)?;
                if n.len() != NONCE_B64URL_LEN
                    || URL_SAFE_NO_PAD
                        .decode(n.as_bytes())
                        .map_or(true, |b| b.len() != NONCE_RAW_BYTES)
                {
                    return Err(invalid());
                }
                nonce = Some(n.to_owned());
            }
            _ => return Err(invalid()),
        }
    }
    if alg.as_deref() != Some("ed25519") || nonce.is_none() {
        return Err(invalid());
    }
    Ok(ParsedSigInput {
        covered,
        raw_params: raw_params.to_owned(),
        created: created.ok_or_else(invalid)?,
        expires: expires.ok_or_else(invalid)?,
        keyid: keyid.ok_or_else(invalid)?,
    })
}

fn unquote_sf(raw: &str) -> Option<&str> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    if inner.is_empty()
        || inner
            .bytes()
            .any(|b| b == b'"' || b == b'\\' || !(0x20..0x7f).contains(&b))
    {
        return None;
    }
    Some(inner)
}

fn parse_rfc9421_signature_value(header_val: &str) -> Result<[u8; 64], ConnectorError> {
    let invalid = || ConnectorError::ContractViolation {
        reason: "en-tête signature RFC 9421 invalide".to_owned(),
    };
    let b64 = header_val
        .trim()
        .strip_prefix("sig1=:")
        .and_then(|s| s.strip_suffix(':'))
        .ok_or_else(invalid)?;
    let bytes = STANDARD.decode(b64.as_bytes()).map_err(|_| invalid())?;
    bytes.try_into().map_err(|_| invalid())
}

async fn read_bounded_dam_response(
    mut response: reqwest::Response,
    is_write: bool,
) -> Result<Vec<u8>, ConnectorError> {
    if let Some(declared) = response.content_length() {
        let max_u64 = u64::try_from(OVPT_DAM_MAX_RESPONSE_BYTES).unwrap_or(u64::MAX);
        if declared > max_u64 {
            return Err(if is_write {
                ConnectorError::OutcomeUnknown {
                    operation: "dam.grants.execute".to_owned(),
                    reason: "réponse DAM hors bornes après dispatch".to_owned(),
                }
            } else {
                ConnectorError::PayloadTooLarge {
                    max_bytes: OVPT_DAM_MAX_RESPONSE_BYTES,
                    actual_bytes: usize::try_from(declared).ok(),
                }
            });
        }
    }
    let mut out = Vec::new();
    loop {
        let maybe_chunk = response.chunk().await.map_err(|err| {
            let reason = sanitize_dam_reqwest_error(&err);
            if is_write {
                ConnectorError::OutcomeUnknown {
                    operation: "dam.grants.execute".to_owned(),
                    reason,
                }
            } else {
                ConnectorError::TransportUnavailable { reason }
            }
        })?;
        let Some(chunk) = maybe_chunk else {
            break;
        };
        if out.len().saturating_add(chunk.len()) > OVPT_DAM_MAX_RESPONSE_BYTES {
            return Err(if is_write {
                ConnectorError::OutcomeUnknown {
                    operation: "dam.grants.execute".to_owned(),
                    reason: "flux de réponse DAM dépassant le plafond après dispatch".to_owned(),
                }
            } else {
                ConnectorError::PayloadTooLarge {
                    max_bytes: OVPT_DAM_MAX_RESPONSE_BYTES,
                    actual_bytes: Some(out.len().saturating_add(chunk.len())),
                }
            });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn sanitize_dam_reqwest_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "délai réseau DAM dépassé".to_owned()
    } else if err.is_connect() {
        "échec de connexion mTLS vers OVPT-DAM".to_owned()
    } else if err.is_body() || err.is_decode() {
        "flux HTTP DAM interrompu ou tronqué".to_owned()
    } else {
        "erreur transport HTTP vers OVPT-DAM".to_owned()
    }
}

fn classify_dam_error(status: u16, body: &[u8]) -> ConnectorError {
    let code = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("code").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    match (status, code.as_str()) {
        (403, "GRANT_REVOKED" | "GRANT_EPOCH_INVALID" | "CONNECTOR_DISABLED") => {
            ConnectorError::AccessRevoked {
                reason: format!("accès ou mandat DAM révoqué ({code})"),
            }
        }
        (403, "GRANT_EXPIRED") | (401, _) => ConnectorError::Unauthorized {
            reason: if code.is_empty() {
                format!("authentification ou mandat DAM refusé (HTTP {status})")
            } else {
                format!("mandat DAM expiré ou authentification refusée ({code})")
            },
        },
        (403, "GUARD_DENIED" | "ACCESS_DENIED" | "BUDGET_EXCEEDED") => {
            ConnectorError::ScopeDenied {
                reason: format!("action DAM refusée ({code})"),
            }
        }
        (403, _) => ConnectorError::AccessUnverified {
            reason: format!("HTTP 403 DAM ({code})"),
        },
        (404, _) => ConnectorError::NotFound {
            resource: "dam-resource".to_owned(),
        },
        (409, "IDEMPOTENCY_CONFLICT") => ConnectorError::ContractViolation {
            reason: "conflit d'idempotence DAM (IDEMPOTENCY_CONFLICT)".to_owned(),
        },
        (409 | 412, _) => ConnectorError::RevisionConflict {
            expected: None,
            observed: if code.is_empty() { None } else { Some(code) },
        },
        (410, _) => ConnectorError::CursorExpired {
            reason: "curseur DAM expiré (HTTP 410)".to_owned(),
        },
        (429, _) => ConnectorError::RateLimited {
            retry_after_ms: None,
        },
        (500..=599, _) => ConnectorError::TransportUnavailable {
            reason: format!("indisponibilité DAM (HTTP {status})"),
        },
        _ => ConnectorError::ContractViolation {
            reason: format!("réponse DAM inattendue HTTP {status} ({code})"),
        },
    }
}

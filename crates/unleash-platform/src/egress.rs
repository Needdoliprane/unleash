// SPDX-License-Identifier: Apache-2.0
//! Proxy d'egress HTTP/`CONNECT` local partagé lié au mandat d'exécution (`REQ-SEC-006`,
//! `REQ-SEC-007`, `Q-05`, `F017`, `F019`).
//!
//! Filtre chaque requête HTTP et `CONNECT` selon la liste d'origines ou couples `host:port`
//! autorisés ([`EgressPolicy`]), bloque les cibles `SSRF` (loopback sauf exception explicite de
//! harnais local, IP privées `RFC 1918`, `CGNAT`, `link-local` / métadonnées cloud `169.254.169.254`,
//! `ULA`, `6to4`, `SIIT`, `fec0::/10`, `64:ff9b:1::/48`, adresses non spécifiées et résolution
//! `DNS` vers ces plages), élimine le `TOCTOU` `DNS` par connexion directe aux `SocketAddr`
//! validés, valide l'en-tête `Host`, bloque les redirections `301/302/303/307/308` hors mandat,
//! masque tout secret d'URL (`userinfo`, `query`, `fragment`) avant journalisation/erreur et bloque
//! les canaris modèles sous `ModelPolicy::Forbidden`.

use std::collections::{BTreeSet, VecDeque};
use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(unix)]
use std::os::fd::AsFd as _;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use bytes::Bytes;
use http::uri::Authority;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream, lookup_host};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use unleash_domain::{LeaseId, ModelPolicy, RunId};
use url::{Host, Url};

#[cfg(unix)]
use crate::paths::assert_not_under_claude;
#[cfg(unix)]
use crate::peer_cred::verify_same_uid_peer;
#[cfg(unix)]
use crate::rendezvous::{
    bind_private_unix_listener, ensure_private_rendezvous_dir, validate_socket_file,
};

type ProxyBody = BoxBody<Bytes, hyper::Error>;
type TunnelFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

const MAX_CONCURRENT_PROXY_TASKS: usize = 128;
const TUNNEL_QUEUE_CAPACITY: usize = 64;
const MAX_EGRESS_AUDIT_EVENTS: usize = 4096;
const PROXY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PROXY_IO_TIMEOUT: Duration = Duration::from_secs(300);

/// Erreur typée émise par [`EgressPolicy`], [`normalize_origin`] et [`EgressProxy`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum EgressError {
    /// Origine ou hôte bloqué par la politique d'egress, la garde `SSRF` ou `ModelPolicy::Forbidden`.
    #[error("Sortie réseau bloquée vers '{origin}' : {reason}")]
    EgressBlocked {
        /// Origine ou cible refusée (toujours rédigée sans identifiants ni query string).
        origin: String,
        /// Motif fermé du blocage.
        reason: String,
    },
    /// Paramètre de configuration ou URL invalide avant exécution.
    #[error("Configuration du proxy d'egress invalide : {reason}")]
    InvalidConfiguration {
        /// Détail de validation.
        reason: String,
    },
}

/// Rédige une URL ou autorité avant tout enregistrement d'audit, log ou erreur (`REQ-SEC-003`).
///
/// Remplace tout `userinfo` (`user:secret@`) par `[REDACTED]@` et supprime `query` et `fragment`.
#[must_use]
pub fn redact_url_for_audit(raw: &str) -> String {
    if let Ok(parsed) = Url::parse(raw)
        && matches!(parsed.scheme(), "http" | "https")
        && let Some(host) = parsed.host_str()
    {
        let mut out = String::new();
        out.push_str(parsed.scheme());
        out.push_str("://");
        if !parsed.username().is_empty() || parsed.password().is_some() {
            out.push_str("[REDACTED]@");
        }
        out.push_str(host);
        if let Some(port) = parsed.port() {
            use std::fmt::Write as _;
            let _ = write!(out, ":{port}");
        }
        out.push_str(parsed.path());
        return out;
    }

    let without_query = raw.split(['?', '#']).next().unwrap_or("");
    if let Some((scheme, rest)) = without_query.split_once("://") {
        let (auth, tail) = match rest.find('/') {
            Some(idx) => rest.split_at(idx),
            None => (rest, ""),
        };
        let clean_auth = match auth.rsplit_once('@') {
            Some((_, host_part)) => format!("[REDACTED]@{host_part}"),
            None => auth.to_owned(),
        };
        return format!("{scheme}://{clean_auth}{tail}");
    }

    let (auth, tail) = match without_query.find('/') {
        Some(idx) => without_query.split_at(idx),
        None => (without_query, ""),
    };
    match auth.rsplit_once('@') {
        Some((_, host_part)) => format!("[REDACTED]@{host_part}{tail}"),
        None => without_query.to_owned(),
    }
}

/// Politique d'egress autorisée par le mandat d'exécution (`Q-05` / `F017` / `F019`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressPolicy {
    /// Ensemble des origines normalisées (`scheme://host:port`) autorisées par le mandat.
    pub allowed_origins: BTreeSet<String>,
    /// Ensemble des couples `host:port` explicitement autorisés (utile pour mandats `CONNECT`).
    #[serde(default)]
    pub allowed_host_ports: BTreeSet<String>,
    /// Ensemble d'origines canaris de modèles à refuser sous `ModelPolicy::Forbidden`.
    pub model_canary_origins: BTreeSet<String>,
    /// Bloque toute redirection HTTP (`301/302/303/307/308`) pointant hors du mandat.
    pub block_redirects_outside_mandate: bool,
    /// Autorise explicitement les origines loopback déjà inscrites dans le mandat (fixtures
    /// locales uniquement), tout en maintenant le blocage `SSRF` pour toute autre IP ou DNS interne.
    #[serde(default)]
    pub allow_explicit_loopback_origins: bool,
}

impl EgressPolicy {
    /// Construit une politique stricte autorisant uniquement les origines `HTTP`/`HTTPS` fournies,
    /// en refusant toute cible `SSRF` (dont loopback, IP privées, `link-local` et métadonnées).
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si une URL est invalide ou sans hôte/port.
    /// - [`EgressError::EgressBlocked`] si le schéma, les identifiants URL ou une cible `SSRF`
    ///   sont interdits.
    pub fn from_urls(allowed: &[&str]) -> Result<Self, EgressError> {
        Self::build_from_urls(allowed, false)
    }

    /// Variante réservée aux harnais locaux autorisant les adresses loopback explicitement listées
    /// dans `allowed`, tout en conservant l'interdiction `SSRF` de toute autre cible interne.
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si une URL est invalide ou sans hôte/port.
    /// - [`EgressError::EgressBlocked`] si le schéma, les identifiants URL ou une cible `SSRF`
    ///   non loopback sont interdits.
    pub fn from_urls_allowing_loopback(allowed: &[&str]) -> Result<Self, EgressError> {
        Self::build_from_urls(allowed, true)
    }

    /// Construit une politique autorisant uniquement les couples `host:port` fournis (anti-`SSRF` actif).
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si une entrée `host:port` est invalide, sans port ou
    ///   porte `0`.
    /// - [`EgressError::EgressBlocked`] si l'hôte contient `userinfo` ou est bloqué par la garde `SSRF`.
    pub fn from_host_ports(host_ports: &[&str]) -> Result<Self, EgressError> {
        Self::build_from_host_ports(host_ports, false)
    }

    /// Variante de [`EgressPolicy::from_host_ports`] autorisant les hôtes loopback explicites.
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si une entrée `host:port` est invalide, sans port ou
    ///   porte `0`.
    /// - [`EgressError::EgressBlocked`] si l'hôte contient `userinfo` ou est bloqué par la garde
    ///   `SSRF` non loopback.
    pub fn from_host_ports_allowing_loopback(host_ports: &[&str]) -> Result<Self, EgressError> {
        Self::build_from_host_ports(host_ports, true)
    }

    fn build_from_urls(
        allowed: &[&str],
        allow_explicit_loopback_origins: bool,
    ) -> Result<Self, EgressError> {
        let mut allowed_origins = BTreeSet::new();
        for raw in allowed {
            let parsed = Url::parse(raw).map_err(|err| EgressError::InvalidConfiguration {
                reason: format!(
                    "URL d'origine autorisée invalide '{}' : {err}",
                    redact_url_for_audit(raw)
                ),
            })?;
            let origin = normalize_origin(&parsed)?;
            validate_url_ssrf(&parsed, allow_explicit_loopback_origins, &origin)?;
            allowed_origins.insert(origin);
        }
        Ok(Self {
            allowed_origins,
            allowed_host_ports: BTreeSet::new(),
            model_canary_origins: BTreeSet::new(),
            block_redirects_outside_mandate: true,
            allow_explicit_loopback_origins,
        })
    }

    fn build_from_host_ports(
        host_ports: &[&str],
        allow_explicit_loopback_origins: bool,
    ) -> Result<Self, EgressError> {
        let mut allowed_host_ports = BTreeSet::new();
        for raw in host_ports {
            let (canon_host, port, parsed) = parse_strict_host_port(raw, None).map_err(|code| {
                if code == "userinfo_in_url_forbidden" {
                    EgressError::EgressBlocked {
                        origin: redact_url_for_audit(raw),
                        reason: String::from(code),
                    }
                } else {
                    EgressError::InvalidConfiguration {
                        reason: format!(
                            "Couple host:port autorisé invalide '{}' ({code})",
                            redact_url_for_audit(raw)
                        ),
                    }
                }
            })?;
            let norm = format!("https://{canon_host}:{port}");
            validate_url_ssrf(&parsed, allow_explicit_loopback_origins, &norm)?;
            allowed_host_ports.insert(format!("{canon_host}:{port}"));
        }
        Ok(Self {
            allowed_origins: BTreeSet::new(),
            allowed_host_ports,
            model_canary_origins: BTreeSet::new(),
            block_redirects_outside_mandate: true,
            allow_explicit_loopback_origins,
        })
    }

    /// Ajoute une origine canari de modèle à refuser sous `ModelPolicy::Forbidden`.
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] ou [`EgressError::EgressBlocked`] si l'URL est invalide.
    pub fn add_model_canary_url(&mut self, raw: &str) -> Result<(), EgressError> {
        let parsed = Url::parse(raw).map_err(|err| EgressError::InvalidConfiguration {
            reason: format!(
                "URL canari invalide '{}' : {err}",
                redact_url_for_audit(raw)
            ),
        })?;
        self.model_canary_origins.insert(normalize_origin(&parsed)?);
        Ok(())
    }

    /// Vérifie si une origine normalisée est admise par ce mandat, la garde `SSRF` et `model_policy`.
    ///
    /// # Errors
    /// - [`EgressError::EgressBlocked`] si l'origine vise un canari modèle sous `Forbidden`, une
    ///   cible `SSRF` interdite ou est absente du mandat.
    pub fn check_origin(&self, origin: &str, model_policy: ModelPolicy) -> Result<(), EgressError> {
        let redacted = redact_url_for_audit(origin);
        let parsed = Url::parse(origin).map_err(|_| EgressError::EgressBlocked {
            origin: redacted.clone(),
            reason: String::from("invalid_origin"),
        })?;
        let normalized = normalize_origin(&parsed)?;

        if model_policy == ModelPolicy::Forbidden && self.matches_model_canary(&parsed, &normalized)
        {
            return Err(EgressError::EgressBlocked {
                origin: normalized,
                reason: String::from("model_policy_forbidden"),
            });
        }
        validate_url_ssrf(&parsed, self.allow_explicit_loopback_origins, &normalized)?;

        let host_port = host_port_of(&parsed);
        let in_origins = self.allowed_origins.contains(&normalized);
        let in_host_ports = host_port
            .as_deref()
            .is_some_and(|hp| self.allowed_host_ports.contains(hp));
        if !in_origins && !in_host_ports {
            return Err(EgressError::EgressBlocked {
                origin: normalized,
                reason: String::from("origin_not_in_mandate"),
            });
        }
        Ok(())
    }

    fn matches_model_canary(&self, target_url: &Url, normalized_origin: &str) -> bool {
        if self.model_canary_origins.contains(normalized_origin) {
            return true;
        }
        let Some(target_key) = canonical_canary_host_port(target_url) else {
            return false;
        };
        for raw_canary in &self.model_canary_origins {
            if let Ok(canary_url) = Url::parse(raw_canary)
                && canonical_canary_host_port(&canary_url).as_deref() == Some(target_key.as_str())
            {
                return true;
            }
        }
        false
    }
}

/// Événement d'audit enregistré par le proxy d'egress pour chaque requête ou redirection filtrée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressAuditEvent {
    /// Numéro séquentiel de l'événement au sein du proxy.
    pub sequence: u64,
    /// Méthode HTTP observée (`GET`, `POST`, `CONNECT`, etc.).
    pub method: String,
    /// Cible demandée, rédigée sans `userinfo` ni `query`/`fragment`.
    pub target_url: String,
    /// Origine normalisée évaluée.
    pub resolved_origin: String,
    /// `true` si autorisée, `false` si bloquée.
    pub allowed: bool,
    /// Motif de décision (`allowed`, `origin_not_in_mandate`, `redirect_origin_denied`, etc.).
    pub reason: String,
    /// Origine de destination en cas de redirection `3xx` inspectée.
    pub redirect_target_origin: Option<String>,
}

/// Normalise une URL vers sa forme canonique d'origine `scheme://host:port`.
///
/// Refuse tout schéma autre que `http`/`https` (`file:`, `javascript:`, `data:`) ainsi que
/// les identifiants intégrés dans l'URL (`user:pass@`).
///
/// # Errors
/// - [`EgressError::EgressBlocked`] si le schéma ou les identifiants URL sont refusés.
/// - [`EgressError::InvalidConfiguration`] si l'hôte ou le port est irrésoluble.
pub fn normalize_origin(url: &Url) -> Result<String, EgressError> {
    let scheme = url.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(EgressError::EgressBlocked {
            origin: redact_url_for_audit(url.as_str()),
            reason: format!("unsupported_scheme:{scheme}"),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(EgressError::EgressBlocked {
            origin: redact_url_for_audit(url.as_str()),
            reason: String::from("userinfo_in_url_forbidden"),
        });
    }
    let host = canonical_url_host(url)?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| EgressError::InvalidConfiguration {
            reason: format!(
                "URL sans port résoluble : '{}'",
                redact_url_for_audit(url.as_str())
            ),
        })?;
    if port == 0 {
        return Err(EgressError::InvalidConfiguration {
            reason: format!(
                "Port 0 interdit dans '{}'",
                redact_url_for_audit(url.as_str())
            ),
        });
    }
    Ok(format!("{scheme}://{host}:{port}"))
}

fn canonical_url_host(url: &Url) -> Result<String, EgressError> {
    match url.host() {
        Some(Host::Domain(domain)) => {
            let trimmed = domain.trim_end_matches('.').to_ascii_lowercase();
            if trimmed.is_empty() {
                return Err(EgressError::InvalidConfiguration {
                    reason: format!("Hôte vide dans '{}'", redact_url_for_audit(url.as_str())),
                });
            }
            Ok(trimmed)
        }
        Some(Host::Ipv4(ip)) => Ok(ip.to_string()),
        Some(Host::Ipv6(ip)) => Ok(format!("[{ip}]")),
        None => Err(EgressError::InvalidConfiguration {
            reason: format!("URL sans hôte : '{}'", redact_url_for_audit(url.as_str())),
        }),
    }
}

fn host_port_of(url: &Url) -> Option<String> {
    let host = canonical_url_host(url).ok()?;
    let port = url.port_or_known_default()?;
    Some(format!("{host}:{port}"))
}

fn canonical_canary_host_port(url: &Url) -> Option<String> {
    let port = url.port_or_known_default()?;
    let is_loopback = match url.host()? {
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Host::Domain(domain) => is_loopback_domain(domain),
    };
    if is_loopback {
        Some(format!("__loopback__:{port}"))
    } else {
        let host = canonical_url_host(url).ok()?;
        Some(format!("{host}:{port}"))
    }
}

fn parse_strict_host_port(
    raw: &str,
    default_port: Option<u16>,
) -> Result<(String, u16, Url), &'static str> {
    if raw.is_empty()
        || raw != raw.trim()
        || raw.contains(['/', '?', '#', '@'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        if raw.contains('@') {
            return Err("userinfo_in_url_forbidden");
        }
        return Err("invalid_authority");
    }
    let authority: Authority = raw.parse().map_err(|_| "invalid_authority")?;
    if authority.as_str().contains('@') {
        return Err("userinfo_in_url_forbidden");
    }
    let port = match authority.port_u16() {
        Some(0) => return Err("invalid_port_zero"),
        Some(p) => p,
        None => match default_port {
            Some(def) => def,
            None => return Err("missing_port"),
        },
    };
    let candidate = format!("https://{}:{port}", authority.host());
    let parsed = Url::parse(&candidate).map_err(|_| "invalid_authority")?;
    let canon_host = canonical_url_host(&parsed).map_err(|_| "invalid_authority")?;
    Ok((canon_host, port, parsed))
}

fn validate_url_ssrf(
    url: &Url,
    allow_explicit_loopback: bool,
    origin_label: &str,
) -> Result<(), EgressError> {
    match url.host() {
        Some(Host::Ipv4(ip)) => {
            check_ip_ssrf(IpAddr::V4(ip), allow_explicit_loopback, origin_label)
        }
        Some(Host::Ipv6(ip)) => {
            check_ip_ssrf(IpAddr::V6(ip), allow_explicit_loopback, origin_label)
        }
        Some(Host::Domain(domain)) => {
            if is_metadata_hostname(domain) {
                return Err(EgressError::EgressBlocked {
                    origin: origin_label.to_owned(),
                    reason: String::from("ssrf_blocked:metadata_host"),
                });
            }
            if is_loopback_domain(domain) && !allow_explicit_loopback {
                return Err(EgressError::EgressBlocked {
                    origin: origin_label.to_owned(),
                    reason: String::from("ssrf_blocked:loopback"),
                });
            }
            Ok(())
        }
        None => Err(EgressError::InvalidConfiguration {
            reason: format!(
                "URL sans hôte résoluble : '{}'",
                redact_url_for_audit(url.as_str())
            ),
        }),
    }
}

fn check_ip_ssrf(ip: IpAddr, allow_loopback: bool, origin_label: &str) -> Result<(), EgressError> {
    if let Some(code) = classify_restricted_ip(ip) {
        if code == "loopback" && allow_loopback {
            return Ok(());
        }
        return Err(EgressError::EgressBlocked {
            origin: origin_label.to_owned(),
            reason: format!("ssrf_blocked:{code}"),
        });
    }
    Ok(())
}

fn classify_restricted_ip(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => classify_restricted_ipv4(v4),
        IpAddr::V6(v6) => classify_restricted_ipv6(v6),
    }
}

fn classify_restricted_ipv4(ip: Ipv4Addr) -> Option<&'static str> {
    let [a, b, c, _d] = ip.octets();
    if ip.is_loopback() {
        Some("loopback")
    } else if ip.is_private() {
        Some("private_ipv4")
    } else if ip.is_link_local() {
        Some("link_local")
    } else if a == 0 {
        Some("unspecified_ipv4")
    } else if a == 100 && (b & 0b1100_0000) == 64 {
        Some("cgnat")
    } else if a == 192 && b == 0 && c == 0 {
        Some("ietf_protocol_ipv4")
    } else if a == 198 && (b == 18 || b == 19) {
        Some("benchmark_ipv4")
    } else if ip.is_multicast() {
        Some("multicast_ipv4")
    } else if a >= 240 {
        Some("reserved_ipv4")
    } else {
        None
    }
}

fn classify_restricted_ipv6(ip: Ipv6Addr) -> Option<&'static str> {
    if ip.is_loopback() {
        return Some("loopback");
    }
    if ip.is_unspecified() {
        return Some("unspecified_ipv6");
    }
    let [s0, s1, s2, s3, s4, s5, s6, s7] = ip.segments();
    // NAT64 local-use entier (64:ff9b:1::/48)
    if [s0, s1, s2] == [0x0064, 0xff9b, 0x0001] {
        return Some("nat64_local_ipv6");
    }
    // IPv4-translated SIIT entier (::ffff:0:0:0/96)
    if [s0, s1, s2, s3, s4, s5] == [0, 0, 0, 0, 0xffff, 0] {
        return Some("ipv4_translated_siit");
    }
    // 6to4 entier (2002::/16) — vecteur de rebond / relais anycast déprécié
    if s0 == 0x2002 {
        return Some("6to4_ipv6");
    }
    // IPv4-mapped (::ffff:0:0/96), IPv4-compatible (::/96) et NAT64 well-known (64:ff9b::/96)
    if matches!(
        [s0, s1, s2, s3, s4, s5],
        [0, 0, 0, 0, 0, 0xffff | 0] | [0x0064, 0xff9b, 0, 0, 0, 0]
    ) {
        let embedded = Ipv4Addr::from((u32::from(s6) << 16) | u32::from(s7));
        return classify_restricted_ipv4(embedded);
    }
    if (s0 & 0xfe00) == 0xfc00 {
        return Some("unique_local_ipv6");
    }
    if (s0 & 0xffc0) == 0xfe80 {
        return Some("link_local_ipv6");
    }
    if (s0 & 0xffc0) == 0xfec0 {
        return Some("site_local_ipv6");
    }
    if ip.is_multicast() {
        return Some("multicast_ipv6");
    }
    None
}

fn is_metadata_hostname(domain: &str) -> bool {
    let trimmed = domain.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        trimmed.as_str(),
        "metadata.google.internal" | "metadata.goog" | "instance-data" | "169.254.169.254"
    ) || trimmed.ends_with(".metadata.google.internal")
        || trimmed.ends_with(".metadata.goog")
}

fn is_loopback_domain(domain: &str) -> bool {
    let trimmed = domain.trim_end_matches('.').to_ascii_lowercase();
    trimmed == "localhost" || trimmed.ends_with(".localhost")
}

async fn resolve_validated_addrs(
    url: &Url,
    allow_explicit_loopback: bool,
) -> Result<Option<Vec<SocketAddr>>, &'static str> {
    let Some(port) = url.port_or_known_default() else {
        return Err("invalid_target_port");
    };
    match url.host() {
        Some(Host::Ipv4(ip)) => Ok(Some(vec![SocketAddr::new(IpAddr::V4(ip), port)])),
        Some(Host::Ipv6(ip)) => Ok(Some(vec![SocketAddr::new(IpAddr::V6(ip), port)])),
        Some(Host::Domain(domain)) => {
            let clean_domain = domain.trim_end_matches('.');
            let explicit_loopback_domain = is_loopback_domain(clean_domain);
            let Ok(Ok(addrs)) =
                tokio::time::timeout(PROXY_CONNECT_TIMEOUT, lookup_host((clean_domain, port)))
                    .await
            else {
                return Ok(None);
            };
            let collected: Vec<SocketAddr> = addrs.collect();
            for addr in &collected {
                if let Some(code) = classify_restricted_ip(addr.ip())
                    && !(code == "loopback" && allow_explicit_loopback && explicit_loopback_domain)
                {
                    return Err("ssrf_blocked_dns_resolution");
                }
            }
            if collected.is_empty() {
                Ok(None)
            } else {
                Ok(Some(collected))
            }
        }
        None => Err("invalid_target_host"),
    }
}

/// Configuration d'un proxy HTTP/`CONNECT` amont imposé (`OPUS-031`).
#[derive(Clone)]
pub struct UpstreamProxyConfig {
    addr: SocketAddr,
    proxy_authorization: Option<SecretString>,
}

impl std::fmt::Debug for UpstreamProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamProxyConfig")
            .field("addr", &self.addr)
            .field(
                "proxy_authorization",
                &self.proxy_authorization.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl UpstreamProxyConfig {
    /// Crée une configuration chaînant tout trafic vers l'adresse TCP du proxy amont.
    #[must_use]
    pub const fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            proxy_authorization: None,
        }
    }

    /// Attache un jeton Bearer (`Proxy-Authorization: Bearer <token>`) sans jamais le journaliser.
    ///
    /// # Errors
    /// Retourne [`EgressError::InvalidConfiguration`] si le jeton est vide ou contient `\r`/`\n`.
    pub fn with_bearer_token(mut self, token: impl AsRef<str>) -> Result<Self, EgressError> {
        let trimmed = token.as_ref().trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b == b'\r' || b == b'\n') {
            return Err(EgressError::InvalidConfiguration {
                reason: String::from("Jeton Proxy-Authorization amont vide ou invalide"),
            });
        }
        let header_val = format!("Bearer {trimmed}");
        HeaderValue::from_str(&header_val).map_err(|_| EgressError::InvalidConfiguration {
            reason: String::from("Jeton Proxy-Authorization amont invalide en en-tête HTTP"),
        })?;
        self.proxy_authorization = Some(SecretString::from(header_val));
        Ok(self)
    }

    /// Adresse socket du proxy amont.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn proxy_authorization_header(&self) -> Option<HeaderValue> {
        self.proxy_authorization
            .as_ref()
            .and_then(|s| HeaderValue::from_str(s.expose_secret()).ok())
    }
}

#[derive(Debug)]
struct ProxyState {
    run_id: RunId,
    lease_id: LeaseId,
    model_policy: ModelPolicy,
    policy: EgressPolicy,
    upstream: Option<UpstreamProxyConfig>,
    alive: AtomicBool,
    revoked: AtomicBool,
    next_seq: AtomicU64,
    blocked_count: AtomicU64,
    events: Mutex<VecDeque<EgressAuditEvent>>,
}

impl ProxyState {
    fn record_event(
        &self,
        method: &Method,
        raw_target: &str,
        resolved_origin: &str,
        allowed: bool,
        reason: &str,
        redirect_target_origin: Option<String>,
    ) {
        let safe_target = redact_url_for_audit(raw_target);
        let safe_origin = redact_url_for_audit(resolved_origin);
        let safe_redirect = redirect_target_origin.map(|r| redact_url_for_audit(&r));
        if !allowed {
            self.blocked_count.fetch_add(1, Ordering::SeqCst);
            tracing::warn!(
                run_id = %self.run_id,
                lease_id = %self.lease_id,
                %method,
                target_url = %safe_target,
                resolved_origin = %safe_origin,
                reason,
                redirect_target_origin = ?safe_redirect,
                "EgressProxy a bloqué une sortie ou redirection hors mandat"
            );
        }
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut guard) = self.events.lock() {
            if guard.len() >= MAX_EGRESS_AUDIT_EVENTS {
                let _ = guard.pop_front();
            }
            guard.push_back(EgressAuditEvent {
                sequence: seq,
                method: method.as_str().to_owned(),
                target_url: safe_target,
                resolved_origin: safe_origin,
                allowed,
                reason: reason.to_owned(),
                redirect_target_origin: safe_redirect,
            });
        }
    }
}

/// Preuve vivante qu'un [`EgressProxy`] loopback est actif, non arrêté et non révoqué.
#[derive(Debug, Clone)]
pub struct EgressProxyBinding {
    addr: SocketAddr,
    state: Weak<ProxyState>,
}

impl EgressProxyBinding {
    /// Adresse loopback sur laquelle le proxy d'egress écoute.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Indique si le proxy lié est toujours actif et non révoqué au moment du contrôle.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.state
            .upgrade()
            .is_some_and(|st| st.alive.load(Ordering::SeqCst) && !st.revoked.load(Ordering::SeqCst))
    }
}

struct AcceptLoopAliveGuard(Arc<ProxyState>);

impl Drop for AcceptLoopAliveGuard {
    fn drop(&mut self) {
        self.0.alive.store(false, Ordering::SeqCst);
    }
}

/// Serveur proxy HTTP/1.1 (`HTTP` + `CONNECT`) loopback lié au mandat d'exécution.
#[derive(Debug)]
pub struct EgressProxy {
    addr: SocketAddr,
    state: Arc<ProxyState>,
    cancel_tx: watch::Sender<bool>,
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl EgressProxy {
    /// Démarre un [`EgressProxy`] sur `127.0.0.1:0` pour le mandat indiqué.
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si le bind loopback échoue.
    pub async fn start(
        run_id: RunId,
        lease_id: LeaseId,
        model_policy: ModelPolicy,
        policy: EgressPolicy,
    ) -> Result<Self, EgressError> {
        Self::start_with_upstream(run_id, lease_id, model_policy, policy, None).await
    }

    /// Démarre un [`EgressProxy`] sur `127.0.0.1:0`, optionnellement chaîné vers un proxy amont
    /// imposé (`OPUS-031`) sans jamais ouvrir de connexion TCP directe vers la cible.
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si le bind loopback échoue.
    pub async fn start_with_upstream(
        run_id: RunId,
        lease_id: LeaseId,
        model_policy: ModelPolicy,
        policy: EgressPolicy,
        upstream: Option<UpstreamProxyConfig>,
    ) -> Result<Self, EgressError> {
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|err| {
            EgressError::InvalidConfiguration {
                reason: format!("Impossible de binder EgressProxy sur 127.0.0.1:0 : {err}"),
            }
        })?;
        let addr = listener
            .local_addr()
            .map_err(|err| EgressError::InvalidConfiguration {
                reason: format!("Impossible de lire l'adresse locale d'EgressProxy : {err}"),
            })?;

        let state = Arc::new(ProxyState {
            run_id,
            lease_id,
            model_policy,
            policy,
            upstream,
            alive: AtomicBool::new(true),
            revoked: AtomicBool::new(false),
            next_seq: AtomicU64::new(0),
            blocked_count: AtomicU64::new(0),
            events: Mutex::new(VecDeque::new()),
        });

        let (cancel_tx, _) = watch::channel(false);
        let (shutdown_tx, accept_shutdown_rx) = watch::channel(false);
        let loop_cancel_rx = cancel_tx.subscribe();
        let loop_shutdown_rx = shutdown_tx.subscribe();
        let accept_state = Arc::clone(&state);

        let task = tokio::spawn(run_accept_loop(
            listener,
            accept_state,
            accept_shutdown_rx,
            loop_cancel_rx,
            loop_shutdown_rx,
        ));

        Ok(Self {
            addr,
            state,
            cancel_tx,
            shutdown_tx,
            task: Some(task),
        })
    }

    /// Adresse socket loopback sur laquelle le proxy écoute.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Retourne une preuve vérifiable de liaison active de ce proxy loopback.
    #[must_use]
    pub fn binding_proof(&self) -> EgressProxyBinding {
        EgressProxyBinding {
            addr: self.addr,
            state: Arc::downgrade(&self.state),
        }
    }

    /// URL HTTP du proxy (`http://127.0.0.1:<port>`).
    #[must_use]
    pub fn proxy_url_string(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Drapeaux de ligne de commande `Chrome for Testing` forçant le trafic via le proxy
    /// et désactivant `QUIC` / `UDP` `WebRTC` non proxifié.
    #[must_use]
    pub fn chrome_proxy_flags(&self) -> Vec<String> {
        vec![
            format!("--proxy-server={}", self.proxy_url_string()),
            String::from("--proxy-bypass-list=<-loopback>"),
            String::from("--disable-quic"),
            String::from("--webrtc-ip-handling-policy=disable_non_proxied_udp"),
            String::from("--force-webrtc-ip-handling-policy"),
        ]
    }

    /// Démarre un pont Unix domain socket (`0600`) reliant `socket_path` vers ce proxy loopback.
    ///
    /// Doit être appelé depuis un runtime Tokio actif. Les tunnels et connexions actifs sur ce
    /// pont sont immédiatement interrompus si [`EgressProxy::revoke`] ou [`EgressProxy::shutdown`]
    /// est appelé, et le socket est supprimé à l'arrêt ou au relâchement du pont (`SEC-002`, `Q-05`).
    ///
    /// # Errors
    /// - [`EgressError::EgressBlocked`] si le mandat est déjà révoqué ou arrêté.
    /// - [`EgressError::InvalidConfiguration`] si le chemin, ses permissions ou le bind UDS échouent.
    #[cfg(unix)]
    pub fn start_unix_bridge(
        &self,
        socket_path: impl AsRef<Path>,
    ) -> Result<EgressUnixBridge, EgressError> {
        if self.state.revoked.load(Ordering::SeqCst) || !self.state.alive.load(Ordering::SeqCst) {
            return Err(EgressError::EgressBlocked {
                origin: socket_path.as_ref().display().to_string(),
                reason: String::from("mandate_revoked"),
            });
        }
        let socket_path = socket_path.as_ref().to_path_buf();
        let std_listener = prepare_bridge_unix_listener(&socket_path)?;
        let tokio_listener = UnixListener::from_std(std_listener).map_err(|err| {
            cleanup_bridge_socket(&socket_path);
            EgressError::InvalidConfiguration {
                reason: format!(
                    "Impossible d'enregistrer le pont UDS '{}' sur Tokio : {err}",
                    socket_path.display()
                ),
            }
        })?;

        let (local_shutdown_tx, local_shutdown_rx) = watch::channel(false);
        let task_socket = socket_path.clone();
        let target_addr = self.addr;
        let state = Some(Arc::clone(&self.state));
        let proxy_cancel_rx = Some(self.cancel_tx.subscribe());
        let proxy_shutdown_rx = Some(self.shutdown_tx.subscribe());

        let task = tokio::spawn(run_unix_bridge_loop(
            tokio_listener,
            task_socket,
            target_addr,
            state,
            proxy_cancel_rx,
            proxy_shutdown_rx,
            local_shutdown_rx,
        ));

        Ok(EgressUnixBridge {
            socket_path,
            target_addr,
            local_shutdown_tx,
            task: Some(task),
        })
    }

    /// Révoque immédiatement le mandat : coupe sur-le-champ les tunnels `CONNECT` et
    /// connexions keep-alive déjà ouverts (y compris via pont UDS) et bloque toute requête
    /// ultérieure (`403 Forbidden`, `mandate_revoked`).
    pub fn revoke(&self) {
        self.state.revoked.store(true, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
    }

    /// Indique si le mandat du proxy a déjà été révoqué.
    #[must_use]
    pub fn is_revoked(&self) -> bool {
        self.state.revoked.load(Ordering::SeqCst)
    }

    /// Nombre total de requêtes ou redirections bloquées depuis le démarrage.
    #[must_use]
    pub fn blocked_count(&self) -> u64 {
        self.state.blocked_count.load(Ordering::SeqCst)
    }

    /// Retourne une copie des événements d'audit capturés.
    #[must_use]
    pub fn audit_events(&self) -> Vec<EgressAuditEvent> {
        self.state
            .events
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Arrête proprement le serveur proxy ainsi que toutes les connexions et tunnels actifs.
    pub async fn shutdown(mut self) {
        self.revoke();
        self.state.alive.store(false, Ordering::SeqCst);
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.task.take() {
            let abort_handle = handle.abort_handle();
            if tokio::time::timeout(PROXY_CONNECT_TIMEOUT, handle)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
    }
}

impl Drop for EgressProxy {
    fn drop(&mut self) {
        self.state.revoked.store(true, Ordering::SeqCst);
        self.state.alive.store(false, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

/// Pont Unix domain socket (`0600`) asynchrone lié à un [`EgressProxy`] (`SEC-002`, `Q-05`).
///
/// Relaye chaque connexion entrante du socket Unix vers le proxy loopback de l'hôte, propage
/// immédiatement la révocation ou l'arrêt du proxy aux tunnels UDS ouverts et supprime le socket
/// à la fermeture ou au relâchement.
#[cfg(unix)]
#[derive(Debug)]
pub struct EgressUnixBridge {
    socket_path: PathBuf,
    target_addr: SocketAddr,
    local_shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

#[cfg(unix)]
impl EgressUnixBridge {
    /// Chemin du socket Unix écouté côté hôte.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Adresse loopback du [`EgressProxy`] cible.
    #[must_use]
    pub const fn target_addr(&self) -> SocketAddr {
        self.target_addr
    }

    /// Arrête proprement le pont, ferme les relais actifs et supprime le fichier socket.
    pub async fn shutdown(mut self) {
        let _ = self.local_shutdown_tx.send(true);
        if let Some(handle) = self.task.take() {
            let abort_handle = handle.abort_handle();
            if tokio::time::timeout(PROXY_CONNECT_TIMEOUT, handle)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
        cleanup_bridge_socket(&self.socket_path);
    }
}

#[cfg(unix)]
impl Drop for EgressUnixBridge {
    fn drop(&mut self) {
        let _ = self.local_shutdown_tx.send(true);
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
        cleanup_bridge_socket(&self.socket_path);
    }
}

/// Pont Unix domain socket (`0600`) synchrone autonome pour appelants sans runtime Tokio
/// (notamment `unleash-process-host` sous Linux `--unshare-net`).
#[cfg(unix)]
#[derive(Debug)]
pub struct SyncEgressUnixBridge {
    socket_path: PathBuf,
    target_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl SyncEgressUnixBridge {
    /// Démarre de manière synchrone un pont UDS<->TCP reliant `socket_path` vers `target_addr`
    /// et vérifie qu'il écoute avant de retourner (`SEC-002`).
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si `target_addr` n'est pas loopback non nul, si le
    ///   répertoire/socket UDS échoue les contrôles `0700`/`0600`/`SUN_LEN`, ou si le thread échoue.
    pub fn start(
        socket_path: impl AsRef<Path>,
        target_addr: SocketAddr,
    ) -> Result<Self, EgressError> {
        if !target_addr.ip().is_loopback() || target_addr.port() == 0 {
            return Err(EgressError::InvalidConfiguration {
                reason: format!(
                    "Cible de pont d'egress doit être loopback avec port non nul, reçu {target_addr}"
                ),
            });
        }
        let socket_path = socket_path.as_ref().to_path_buf();
        let std_listener = prepare_bridge_unix_listener(&socket_path)?;
        let (shutdown_tx, local_shutdown_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        let thread_socket = socket_path.clone();
        let thread = std::thread::Builder::new()
            .name(String::from("unleash-egress-uds-bridge"))
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!(
                            "Impossible de créer le runtime Tokio du pont UDS : {err}"
                        )));
                        cleanup_bridge_socket(&thread_socket);
                        return;
                    }
                };
                rt.block_on(async move {
                    let tokio_listener = match UnixListener::from_std(std_listener) {
                        Ok(l) => l,
                        Err(err) => {
                            let _ = ready_tx.send(Err(format!(
                                "Impossible d'enregistrer le socket UDS '{}' : {err}",
                                thread_socket.display()
                            )));
                            cleanup_bridge_socket(&thread_socket);
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    run_unix_bridge_loop(
                        tokio_listener,
                        thread_socket,
                        target_addr,
                        None,
                        None,
                        None,
                        local_shutdown_rx,
                    )
                    .await;
                });
            })
            .map_err(|err| {
                cleanup_bridge_socket(&socket_path);
                EgressError::InvalidConfiguration {
                    reason: format!("Impossible de démarrer le thread pont UDS : {err}"),
                }
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                socket_path,
                target_addr,
                shutdown_tx,
                thread: Some(thread),
            }),
            Ok(Err(reason)) => {
                let _ = thread.join();
                cleanup_bridge_socket(&socket_path);
                Err(EgressError::InvalidConfiguration { reason })
            }
            Err(err) => {
                let _ = thread.join();
                cleanup_bridge_socket(&socket_path);
                Err(EgressError::InvalidConfiguration {
                    reason: format!("Échec d'initialisation du pont UDS : {err}"),
                })
            }
        }
    }

    /// Chemin du socket Unix écouté côté hôte.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Adresse TCP loopback cible du pont.
    #[must_use]
    pub const fn target_addr(&self) -> SocketAddr {
        self.target_addr
    }

    /// Arrête le pont UDS, attend la fermeture de sa boucle et supprime le socket.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        cleanup_bridge_socket(&self.socket_path);
    }
}

#[cfg(unix)]
impl Drop for SyncEgressUnixBridge {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Proxy d'egress HTTP/`CONNECT` géré sur un thread Tokio dédié pour appelants synchrones.
#[derive(Debug)]
pub struct SyncEgressProxy {
    addr: SocketAddr,
    state: Arc<ProxyState>,
    cancel_tx: watch::Sender<bool>,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SyncEgressProxy {
    /// Démarre un [`EgressProxy`] sur un thread Tokio dédié et attend qu'il écoute sur loopback.
    ///
    /// # Errors
    /// Retourne [`EgressError::InvalidConfiguration`] si la politique, le runtime Tokio ou la
    /// liaison TCP échoue.
    pub fn start(
        run_id: RunId,
        lease_id: LeaseId,
        model_policy: ModelPolicy,
        policy: EgressPolicy,
    ) -> Result<Self, EgressError> {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<
            Result<(SocketAddr, Arc<ProxyState>, watch::Sender<bool>), EgressError>,
        >(1);

        let thread = std::thread::Builder::new()
            .name(String::from("unleash-egress-sync-proxy"))
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = ready_tx.send(Err(EgressError::InvalidConfiguration {
                        reason: String::from("Impossible de créer le runtime Tokio du proxy sync"),
                    }));
                    return;
                };
                rt.block_on(async move {
                    let proxy =
                        match EgressProxy::start(run_id, lease_id, model_policy, policy).await {
                            Ok(p) => p,
                            Err(err) => {
                                let _ = ready_tx.send(Err(err));
                                return;
                            }
                        };
                    let info = (
                        proxy.addr(),
                        Arc::clone(&proxy.state),
                        proxy.cancel_tx.clone(),
                    );
                    let _ = ready_tx.send(Ok(info));
                    wait_for_cancel(&mut shutdown_rx).await;
                    proxy.shutdown().await;
                });
            })
            .map_err(|err| EgressError::InvalidConfiguration {
                reason: format!("Impossible de démarrer le thread proxy sync : {err}"),
            })?;

        match ready_rx.recv() {
            Ok(Ok((addr, state, cancel_tx))) => Ok(Self {
                addr,
                state,
                cancel_tx,
                shutdown_tx,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(err) => {
                let _ = thread.join();
                Err(EgressError::InvalidConfiguration {
                    reason: format!("Échec d'initialisation du proxy sync : {err}"),
                })
            }
        }
    }

    /// Adresse loopback TCP d'écoute du proxy.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Révoque immédiatement le mandat et coupe sur-le-champ les connexions et tunnels actifs.
    pub fn revoke(&self) {
        self.state.revoked.store(true, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
    }

    /// Indique si le mandat du proxy a déjà été révoqué.
    #[must_use]
    pub fn is_revoked(&self) -> bool {
        self.state.revoked.load(Ordering::SeqCst)
    }

    /// Nombre total de requêtes ou redirections bloquées depuis le démarrage.
    #[must_use]
    pub fn blocked_count(&self) -> u64 {
        self.state.blocked_count.load(Ordering::SeqCst)
    }

    /// Arrête proprement le proxy synchrone et attend la fin de son thread.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.revoke();
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SyncEgressProxy {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[cfg(unix)]
fn prepare_bridge_unix_listener(
    socket_path: &Path,
) -> Result<std::os::unix::net::UnixListener, EgressError> {
    assert_not_under_claude(socket_path).map_err(|err| EgressError::InvalidConfiguration {
        reason: err.to_string(),
    })?;
    let parent = socket_path
        .parent()
        .ok_or_else(|| EgressError::InvalidConfiguration {
            reason: format!(
                "Chemin de socket pont UDS sans répertoire parent : '{}'",
                socket_path.display()
            ),
        })?;
    ensure_private_rendezvous_dir(parent).map_err(|err| EgressError::InvalidConfiguration {
        reason: err.to_string(),
    })?;

    match std::fs::symlink_metadata(socket_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(EgressError::InvalidConfiguration {
                    reason: format!(
                        "Lien symbolique interdit sur le chemin de pont UDS '{}'",
                        socket_path.display()
                    ),
                });
            }
            if !std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type()) {
                return Err(EgressError::InvalidConfiguration {
                    reason: format!(
                        "Entrée non-socket existante sur le chemin de pont UDS '{}'",
                        socket_path.display()
                    ),
                });
            }
            std::fs::remove_file(socket_path).map_err(|err| EgressError::InvalidConfiguration {
                reason: format!(
                    "Impossible de nettoyer l'ancien socket UDS '{}' : {err}",
                    socket_path.display()
                ),
            })?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(EgressError::InvalidConfiguration {
                reason: format!(
                    "Impossible d'inspecter le chemin de pont UDS '{}' : {err}",
                    socket_path.display()
                ),
            });
        }
    }

    let listener = bind_private_unix_listener(socket_path).map_err(|err| {
        EgressError::InvalidConfiguration {
            reason: err.to_string(),
        }
    })?;
    validate_socket_file(socket_path).map_err(|err| {
        cleanup_bridge_socket(socket_path);
        EgressError::InvalidConfiguration {
            reason: err.to_string(),
        }
    })?;
    listener.set_nonblocking(true).map_err(|err| {
        cleanup_bridge_socket(socket_path);
        EgressError::InvalidConfiguration {
            reason: format!(
                "Impossible de passer le socket UDS '{}' en non-bloquant : {err}",
                socket_path.display()
            ),
        }
    })?;
    Ok(listener)
}

#[cfg(unix)]
fn cleanup_bridge_socket(socket_path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(socket_path)
        && std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type())
    {
        let _ = std::fs::remove_file(socket_path);
    }
}

#[cfg(unix)]
async fn wait_for_optional_cancel(rx: &mut Option<watch::Receiver<bool>>) {
    match rx.as_mut() {
        Some(inner) => wait_for_cancel(inner).await,
        None => std::future::pending().await,
    }
}

#[cfg(unix)]
async fn run_unix_bridge_loop(
    listener: UnixListener,
    socket_path: PathBuf,
    target_addr: SocketAddr,
    proxy_state: Option<Arc<ProxyState>>,
    proxy_cancel_rx: Option<watch::Receiver<bool>>,
    mut proxy_shutdown_rx: Option<watch::Receiver<bool>>,
    mut local_shutdown_rx: watch::Receiver<bool>,
) {
    let mut child_tasks: JoinSet<()> = JoinSet::new();

    loop {
        tokio::select! {
            () = wait_for_cancel(&mut local_shutdown_rx) => break,
            () = wait_for_optional_cancel(&mut proxy_shutdown_rx) => break,
            Some(_) = child_tasks.join_next(), if !child_tasks.is_empty() => {}
            accepted = listener.accept(), if child_tasks.len() < MAX_CONCURRENT_PROXY_TASKS => {
                match accepted {
                    Ok((unix_stream, _peer)) => {
                        if verify_same_uid_peer(unix_stream.as_fd()).is_err() {
                            continue;
                        }
                        let accepted_while_revoked = proxy_state
                            .as_ref()
                            .is_some_and(|st| st.revoked.load(Ordering::SeqCst));
                        let mut conn_cancel = if accepted_while_revoked {
                            None
                        } else {
                            proxy_cancel_rx.clone()
                        };
                        let mut conn_proxy_shutdown = proxy_shutdown_rx.clone();
                        let mut conn_local_shutdown = local_shutdown_rx.clone();
                        child_tasks.spawn(async move {
                            let Ok(Ok(tcp_stream)) = tokio::time::timeout(
                                PROXY_CONNECT_TIMEOUT,
                                TcpStream::connect(target_addr),
                            )
                            .await
                            else {
                                return;
                            };
                            let io_timeout = if accepted_while_revoked {
                                PROXY_CONNECT_TIMEOUT
                            } else {
                                PROXY_IO_TIMEOUT
                            };
                            tokio::select! {
                                () = wait_for_cancel(&mut conn_local_shutdown) => {}
                                () = wait_for_optional_cancel(&mut conn_proxy_shutdown) => {}
                                () = wait_for_optional_cancel(&mut conn_cancel) => {}
                                _ = tokio::time::timeout(
                                    io_timeout,
                                    relay_unix_tcp(unix_stream, tcp_stream),
                                ) => {}
                            }
                        });
                    }
                    Err(_) => break,
                }
            }
        }
    }

    child_tasks.shutdown().await;
    cleanup_bridge_socket(&socket_path);
}

#[cfg(unix)]
async fn relay_unix_tcp(unix_stream: UnixStream, tcp_stream: TcpStream) {
    use tokio::io::AsyncWriteExt as _;

    let (mut u_read, mut u_write) = tokio::io::split(unix_stream);
    let (mut t_read, mut t_write) = tokio::io::split(tcp_stream);

    let mut u_to_t = std::pin::pin!(async {
        let res = tokio::io::copy(&mut u_read, &mut t_write).await;
        if res.is_ok() {
            let _ = t_write.shutdown().await;
        }
        res
    });

    let mut t_to_u = std::pin::pin!(async {
        let res = tokio::io::copy(&mut t_read, &mut u_write).await;
        let _ = u_write.flush().await;
        res
    });

    let mut u_to_t_done = false;
    loop {
        tokio::select! {
            // Dès que `tcp -> unix` se termine (EOF ou erreur, ex. révocation côté EgressProxy),
            // couper immédiatement les deux directions et relâcher les sockets sans attendre
            // `PROXY_IO_TIMEOUT` (300 s).
            _ = &mut t_to_u => break,
            res = &mut u_to_t, if !u_to_t_done => {
                u_to_t_done = true;
                if res.is_err() {
                    break;
                }
            }
        }
    }
}

async fn run_accept_loop(
    listener: TcpListener,
    accept_state: Arc<ProxyState>,
    mut accept_shutdown_rx: watch::Receiver<bool>,
    loop_cancel_rx: watch::Receiver<bool>,
    loop_shutdown_rx: watch::Receiver<bool>,
) {
    let _alive_guard = AcceptLoopAliveGuard(Arc::clone(&accept_state));
    let (tunnel_tx, mut tunnel_rx) = mpsc::channel::<TunnelFuture>(TUNNEL_QUEUE_CAPACITY);
    let mut child_tasks: JoinSet<()> = JoinSet::new();

    loop {
        tokio::select! {
            () = wait_for_cancel(&mut accept_shutdown_rx) => {
                break;
            }
            Some(_) = child_tasks.join_next(), if !child_tasks.is_empty() => {}
            Some(tunnel_fut) = tunnel_rx.recv(),
                if child_tasks.len() < MAX_CONCURRENT_PROXY_TASKS =>
            {
                child_tasks.spawn(tunnel_fut);
            }
            accepted = listener.accept(), if child_tasks.len() < MAX_CONCURRENT_PROXY_TASKS / 2 => {
                match accepted {
                    Ok((stream, _peer)) => {
                        let accepted_while_revoked = accept_state.revoked.load(Ordering::SeqCst);
                        let conn_state = Arc::clone(&accept_state);
                        let conn_tunnel_tx = tunnel_tx.clone();
                        let mut conn_cancel = loop_cancel_rx.clone();
                        let mut conn_shutdown = loop_shutdown_rx.clone();
                        let svc_cancel = loop_cancel_rx.clone();
                        child_tasks.spawn(async move {
                            let io = TokioIo::new(stream);
                            let svc = service_fn(move |req| {
                                let state = Arc::clone(&conn_state);
                                let tx = conn_tunnel_tx.clone();
                                let cancel = svc_cancel.clone();
                                async move { handle_proxy_request(&state, &tx, &cancel, req).await }
                            });
                            let conn_fut = hyper::server::conn::http1::Builder::new()
                                .preserve_header_case(true)
                                .title_case_headers(true)
                                .serve_connection(io, svc)
                                .with_upgrades();
                            if accepted_while_revoked {
                                tokio::select! {
                                    () = wait_for_cancel(&mut conn_shutdown) => {}
                                    _ = tokio::time::timeout(PROXY_CONNECT_TIMEOUT, conn_fut) => {}
                                }
                            } else {
                                tokio::select! {
                                    () = wait_for_cancel(&mut conn_cancel) => {}
                                    () = wait_for_cancel(&mut conn_shutdown) => {}
                                    _ = tokio::time::timeout(PROXY_IO_TIMEOUT, conn_fut) => {}
                                }
                            }
                        });
                    }
                    Err(_) => break,
                }
            }
        }
    }

    tunnel_rx.close();
    drop(tunnel_tx);
    child_tasks.shutdown().await;
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    let _ = cancel_rx.wait_for(|cancelled| *cancelled).await;
}

async fn handle_proxy_request(
    state: &ProxyState,
    tunnel_tx: &mpsc::Sender<TunnelFuture>,
    cancel_rx: &watch::Receiver<bool>,
    req: Request<Incoming>,
) -> Result<Response<ProxyBody>, Infallible> {
    let method = req.method().clone();
    let raw_target = req.uri().to_string();

    if state.revoked.load(Ordering::SeqCst) {
        state.record_event(&method, &raw_target, "", false, "mandate_revoked", None);
        let mut resp = forbidden_response("mandate_revoked", "Mandat d'egress révoqué");
        resp.headers_mut()
            .insert(http::header::CONNECTION, HeaderValue::from_static("close"));
        return Ok(resp);
    }

    if method == Method::CONNECT {
        return Ok(handle_connect_request(state, tunnel_tx, cancel_rx, req).await);
    }

    let (target_url, origin, dial_addrs) =
        match authorize_http_request(state, &method, &raw_target, &req).await {
            Ok(ok) => ok,
            Err(resp) => return Ok(*resp),
        };

    forward_http_to_validated_addrs(state, cancel_rx, req, &target_url, &origin, &dial_addrs).await
}

async fn authorize_http_request(
    state: &ProxyState,
    method: &Method,
    raw_target: &str,
    req: &Request<Incoming>,
) -> Result<(Url, String, Vec<SocketAddr>), Box<Response<ProxyBody>>> {
    let target_url = extract_and_validate_http_target(req).map_err(|reason| {
        state.record_event(method, raw_target, "", false, reason, None);
        forbidden_boxed(reason, "Requête ou en-tête Host invalide")
    })?;

    let origin = match normalize_origin(&target_url) {
        Ok(o) => o,
        Err(EgressError::EgressBlocked { reason, .. }) => {
            state.record_event(method, target_url.as_str(), "", false, &reason, None);
            return Err(forbidden_boxed(&reason, "Origine refusée par EgressProxy"));
        }
        Err(_) => {
            state.record_event(
                method,
                target_url.as_str(),
                "",
                false,
                "invalid_origin",
                None,
            );
            return Err(forbidden_boxed("invalid_origin", "Origine invalide"));
        }
    };

    if let Err(EgressError::EgressBlocked { reason, .. }) =
        state.policy.check_origin(&origin, state.model_policy)
    {
        state.record_event(method, target_url.as_str(), &origin, false, &reason, None);
        return Err(forbidden_boxed(&reason, "Origine hors mandat"));
    }

    if target_url.scheme() != "http" {
        state.record_event(
            method,
            target_url.as_str(),
            &origin,
            false,
            "https_requires_connect",
            None,
        );
        return Err(forbidden_boxed(
            "https_requires_connect",
            "Le trafic HTTPS doit passer par CONNECT",
        ));
    }

    let dial_addrs = if let Some(ref upstream) = state.upstream {
        vec![upstream.addr()]
    } else {
        resolve_http_dial_addrs(state, method, &target_url, &origin).await?
    };
    Ok((target_url, origin, dial_addrs))
}

async fn resolve_http_dial_addrs(
    state: &ProxyState,
    method: &Method,
    target_url: &Url,
    origin: &str,
) -> Result<Vec<SocketAddr>, Box<Response<ProxyBody>>> {
    match resolve_validated_addrs(target_url, state.policy.allow_explicit_loopback_origins).await {
        Ok(Some(addrs)) => Ok(addrs),
        Ok(None) => {
            state.record_event(
                method,
                target_url.as_str(),
                origin,
                false,
                "upstream_dns_unresolved",
                None,
            );
            Err(error_boxed(
                StatusCode::BAD_GATEWAY,
                "upstream_dns_unresolved",
                "Hôte amont introuvable",
            ))
        }
        Err(code) => {
            state.record_event(method, target_url.as_str(), origin, false, code, None);
            Err(forbidden_boxed(
                code,
                "Destination résolue bloquée par la garde SSRF",
            ))
        }
    }
}

fn extract_validated_host_header(
    headers: &HeaderMap,
    default_port: u16,
) -> Result<Option<(String, u16)>, &'static str> {
    let all: Vec<&HeaderValue> = headers.get_all(http::header::HOST).iter().collect();
    if all.is_empty() {
        return Ok(None);
    }
    if all.len() > 1 {
        return Err("multiple_host_headers");
    }
    let Some(first) = all.first() else {
        return Ok(None);
    };
    let raw = first.to_str().map_err(|_| "invalid_host_header")?;
    let (host, port, _) =
        parse_strict_host_port(raw, Some(default_port)).map_err(|_| "invalid_host_header")?;
    Ok(Some((host, port)))
}

fn extract_and_validate_http_target(req: &Request<Incoming>) -> Result<Url, &'static str> {
    let uri = req.uri();
    if let Some(scheme_str) = uri.scheme_str() {
        let lower_scheme = scheme_str.to_ascii_lowercase();
        let raw_url = Url::parse(&uri.to_string()).map_err(|_| "invalid_target_url")?;
        if !matches!(lower_scheme.as_str(), "http" | "https") {
            return Ok(raw_url);
        }
        let default_port = if lower_scheme == "https" { 443 } else { 80 };
        let uri_host = canonical_url_host(&raw_url).map_err(|_| "invalid_target_url")?;
        let uri_port = raw_url
            .port_or_known_default()
            .ok_or("invalid_target_url")?;
        if let Some((hdr_host, hdr_port)) =
            extract_validated_host_header(req.headers(), default_port)?
            && (hdr_host != uri_host || hdr_port != uri_port)
        {
            return Err("host_uri_mismatch");
        }
        return Ok(raw_url);
    }

    if uri.authority().is_some() {
        return Err("invalid_target_url");
    }
    let Some((host, port)) = extract_validated_host_header(req.headers(), 80)? else {
        return Err("missing_host_header");
    };
    let path_and_query = uri
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str);
    Url::parse(&format!("http://{host}:{port}{path_and_query}")).map_err(|_| "invalid_target_url")
}

struct ValidatedConnectTarget {
    origin: String,
    dial_addrs: Vec<SocketAddr>,
}

async fn validate_connect_target(
    state: &ProxyState,
    method: &Method,
    authority_str: &str,
    headers: &HeaderMap,
) -> Result<ValidatedConnectTarget, Box<Response<ProxyBody>>> {
    let (canon_host, port, parsed) =
        parse_connect_authority(state, method, authority_str, headers)?;
    let origin = check_connect_policy(state, method, authority_str, &parsed, &canon_host, port)?;

    match resolve_validated_addrs(&parsed, state.policy.allow_explicit_loopback_origins).await {
        Ok(Some(dial_addrs)) => Ok(ValidatedConnectTarget { origin, dial_addrs }),
        Ok(None) => {
            state.record_event(
                method,
                authority_str,
                &origin,
                false,
                "connect_dns_unresolved",
                None,
            );
            Err(error_boxed(
                StatusCode::BAD_GATEWAY,
                "connect_dns_unresolved",
                "Hôte CONNECT introuvable",
            ))
        }
        Err(code) => {
            state.record_event(method, authority_str, &origin, false, code, None);
            Err(forbidden_boxed(
                code,
                "Cible CONNECT bloquée par la garde SSRF",
            ))
        }
    }
}

fn parse_connect_authority(
    state: &ProxyState,
    method: &Method,
    authority_str: &str,
    headers: &HeaderMap,
) -> Result<(String, u16, Url), Box<Response<ProxyBody>>> {
    let (canon_host, port, parsed) = match parse_strict_host_port(authority_str, None) {
        Ok(ok) => ok,
        Err(code) => {
            let reason = match code {
                "invalid_port_zero" | "missing_port" => "invalid_connect_port",
                "userinfo_in_url_forbidden" => "userinfo_in_url_forbidden",
                _ => "invalid_connect_target",
            };
            state.record_event(method, authority_str, "", false, reason, None);
            return Err(forbidden_boxed(reason, "Cible CONNECT invalide"));
        }
    };

    match extract_validated_host_header(headers, 443) {
        Ok(Some((hdr_host, hdr_port))) if hdr_host != canon_host || hdr_port != port => {
            state.record_event(method, authority_str, "", false, "host_uri_mismatch", None);
            return Err(forbidden_boxed(
                "host_uri_mismatch",
                "En-tête Host incohérent avec la cible CONNECT",
            ));
        }
        Err(reason) => {
            state.record_event(method, authority_str, "", false, reason, None);
            return Err(forbidden_boxed(reason, "En-tête Host CONNECT invalide"));
        }
        Ok(_) => {}
    }

    Ok((canon_host, port, parsed))
}

fn check_connect_policy(
    state: &ProxyState,
    method: &Method,
    authority_str: &str,
    parsed: &Url,
    canon_host: &str,
    port: u16,
) -> Result<String, Box<Response<ProxyBody>>> {
    let origin = format!("https://{canon_host}:{port}");
    if state.model_policy == ModelPolicy::Forbidden {
        let http_equiv = format!("http://{canon_host}:{port}");
        if state.policy.matches_model_canary(parsed, &origin)
            || state.policy.matches_model_canary(parsed, &http_equiv)
        {
            state.record_event(
                method,
                authority_str,
                &origin,
                false,
                "model_policy_forbidden",
                None,
            );
            return Err(forbidden_boxed(
                "model_policy_forbidden",
                "Destination modèle interdite sous ModelPolicy::Forbidden",
            ));
        }
    }

    if let Err(EgressError::EgressBlocked { reason, .. }) =
        state.policy.check_origin(&origin, state.model_policy)
    {
        state.record_event(method, authority_str, &origin, false, &reason, None);
        return Err(forbidden_boxed(
            &reason,
            "Tunnel CONNECT hors mandat refusé",
        ));
    }
    Ok(origin)
}

async fn handle_connect_request(
    state: &ProxyState,
    tunnel_tx: &mpsc::Sender<TunnelFuture>,
    cancel_rx: &watch::Receiver<bool>,
    req: Request<Incoming>,
) -> Response<ProxyBody> {
    let method = req.method().clone();
    let authority_str = req
        .uri()
        .authority()
        .map_or("", http::uri::Authority::as_str)
        .to_owned();

    let mut tunnel_cancel = cancel_rx.clone();
    let (origin, tunnel_fut): (String, TunnelFuture) = if let Some(ref upstream) = state.upstream {
        let (canon_host, port, parsed) =
            match parse_connect_authority(state, &method, &authority_str, req.headers()) {
                Ok(v) => v,
                Err(resp) => return *resp,
            };
        let origin = match check_connect_policy(
            state,
            &method,
            &authority_str,
            &parsed,
            &canon_host,
            port,
        ) {
            Ok(o) => o,
            Err(resp) => return *resp,
        };
        let (upstream_stream, trailing) = match open_upstream_connect(
            state,
            upstream,
            &method,
            &authority_str,
            &origin,
            &canon_host,
            port,
        )
        .await
        {
            Ok(s) => s,
            Err(resp) => return *resp,
        };
        let fut: TunnelFuture = Box::pin(async move {
            tokio::select! {
                () = wait_for_cancel(&mut tunnel_cancel) => {}
                () = run_connect_tunnel_with_stream(req, upstream_stream, trailing) => {}
            }
        });
        (origin, fut)
    } else {
        let validated =
            match validate_connect_target(state, &method, &authority_str, req.headers()).await {
                Ok(v) => v,
                Err(resp) => return *resp,
            };
        let dial_addrs = validated.dial_addrs;
        let fut: TunnelFuture = Box::pin(async move {
            tokio::select! {
                () = wait_for_cancel(&mut tunnel_cancel) => {}
                () = run_connect_tunnel(req, dial_addrs) => {}
            }
        });
        (validated.origin, fut)
    };

    if !matches!(
        tokio::time::timeout(PROXY_CONNECT_TIMEOUT, tunnel_tx.send(tunnel_fut)).await,
        Ok(Ok(()))
    ) {
        state.record_event(
            &method,
            &authority_str,
            &origin,
            false,
            "proxy_tunnel_queue_unavailable",
            None,
        );
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "proxy_tunnel_queue_unavailable",
            "File de tunnels CONNECT indisponible",
        );
    }

    state.record_event(
        &method,
        &authority_str,
        &origin,
        true,
        "allowed_connect",
        None,
    );

    Response::builder()
        .status(StatusCode::OK)
        .body(empty_body())
        .unwrap_or_else(|_| Response::new(empty_body()))
}

async fn read_connect_response_head(stream: &mut TcpStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = buf.get(..pos).unwrap_or_default().to_vec();
            let tail = buf
                .get(pos.saturating_add(4)..)
                .unwrap_or_default()
                .to_vec();
            return Ok((head, tail));
        }
        if buf.len() >= 8192 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "réponse CONNECT amont trop volumineuse",
            ));
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "EOF amont avant fin d'en-têtes CONNECT",
            ));
        }
        if let Some(slice) = chunk.get(..n) {
            buf.extend_from_slice(slice);
        }
    }
}

async fn open_upstream_connect(
    state: &ProxyState,
    upstream: &UpstreamProxyConfig,
    method: &Method,
    authority_str: &str,
    origin: &str,
    canon_host: &str,
    port: u16,
) -> Result<(TcpStream, Vec<u8>), Box<Response<ProxyBody>>> {
    let mut stream = match tokio::time::timeout(
        PROXY_CONNECT_TIMEOUT,
        TcpStream::connect(upstream.addr()),
    )
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(err)) => {
            state.record_event(method, authority_str, origin, false, "upstream_error", None);
            return Err(error_boxed(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                &format!("Échec connexion proxy amont : {err}"),
            ));
        }
        Err(_) => {
            state.record_event(
                method,
                authority_str,
                origin,
                false,
                "upstream_timeout",
                None,
            );
            return Err(error_boxed(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "Délai de connexion proxy amont dépassé",
            ));
        }
    };

    let mut req_head =
        format!("CONNECT {canon_host}:{port} HTTP/1.1\r\nHost: {canon_host}:{port}\r\n");
    if let Some(auth) = upstream.proxy_authorization.as_ref() {
        req_head.push_str("Proxy-Authorization: ");
        req_head.push_str(auth.expose_secret());
        req_head.push_str("\r\n");
    }
    req_head.push_str("\r\n");

    let head_result = tokio::time::timeout(PROXY_CONNECT_TIMEOUT, async {
        stream.write_all(req_head.as_bytes()).await?;
        read_connect_response_head(&mut stream).await
    })
    .await;

    let (raw_head, trailing) = match head_result {
        Ok(Ok(pair)) => pair,
        Ok(Err(_)) => {
            state.record_event(method, authority_str, origin, false, "upstream_error", None);
            return Err(error_boxed(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                "Échec échange CONNECT avec le proxy amont",
            ));
        }
        Err(_) => {
            state.record_event(
                method,
                authority_str,
                origin,
                false,
                "upstream_timeout",
                None,
            );
            return Err(error_boxed(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "Délai échange CONNECT proxy amont dépassé",
            ));
        }
    };

    let status = parse_http_status_line(&raw_head).unwrap_or(StatusCode::BAD_GATEWAY);
    if status != StatusCode::OK {
        state.record_event(
            method,
            authority_str,
            origin,
            false,
            "upstream_connect_denied",
            None,
        );
        return Err(error_boxed(
            status,
            "upstream_connect_denied",
            "Tunnel CONNECT refusé par le proxy amont",
        ));
    }
    Ok((stream, trailing))
}

fn parse_http_status_line(head: &[u8]) -> Option<StatusCode> {
    let line = std::str::from_utf8(head).ok()?.lines().next()?;
    let code_str = line.split_ascii_whitespace().nth(1)?;
    let code: u16 = code_str.parse().ok()?;
    StatusCode::from_u16(code).ok()
}

async fn run_connect_tunnel_with_stream(
    req: Request<Incoming>,
    mut server_stream: TcpStream,
    trailing: Vec<u8>,
) {
    let Ok(Ok(upgraded)) =
        tokio::time::timeout(PROXY_CONNECT_TIMEOUT, hyper::upgrade::on(req)).await
    else {
        return;
    };
    let mut client_io = TokioIo::new(upgraded);
    if !trailing.is_empty() && client_io.write_all(&trailing).await.is_err() {
        return;
    }
    let _ = tokio::time::timeout(
        PROXY_IO_TIMEOUT,
        tokio::io::copy_bidirectional(&mut client_io, &mut server_stream),
    )
    .await;
}

async fn run_connect_tunnel(req: Request<Incoming>, dial_addrs: Vec<SocketAddr>) {
    let Ok(Ok(upgraded)) =
        tokio::time::timeout(PROXY_CONNECT_TIMEOUT, hyper::upgrade::on(req)).await
    else {
        return;
    };
    let Ok(Ok(mut server_stream)) = tokio::time::timeout(
        PROXY_CONNECT_TIMEOUT,
        TcpStream::connect(dial_addrs.as_slice()),
    )
    .await
    else {
        return;
    };
    let mut client_io = TokioIo::new(upgraded);
    let _ = tokio::time::timeout(
        PROXY_IO_TIMEOUT,
        tokio::io::copy_bidirectional(&mut client_io, &mut server_stream),
    )
    .await;
}

async fn forward_http_to_validated_addrs(
    state: &ProxyState,
    cancel_rx: &watch::Receiver<bool>,
    req: Request<Incoming>,
    target_url: &Url,
    origin: &str,
    dial_addrs: &[SocketAddr],
) -> Result<Response<ProxyBody>, Infallible> {
    let method = req.method().clone();
    let outbound_res = match state.upstream {
        Some(ref upstream) => build_upstream_proxy_http_request(req, target_url, upstream),
        None => build_origin_form_request(req, target_url),
    };
    let outbound = match outbound_res {
        Ok(r) => r,
        Err(reason) => {
            state.record_event(&method, target_url.as_str(), origin, false, reason, None);
            return Ok(forbidden_response(reason, "URI ou en-tête amont invalide"));
        }
    };

    let upstream_resp = match connect_and_send_upstream(
        state, cancel_rx, &method, target_url, origin, dial_addrs, outbound,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err_resp) => return Ok(*err_resp),
    };

    if state.policy.block_redirects_outside_mandate
        && is_redirect_status(upstream_resp.status())
        && let Some(blocked) =
            check_redirect_response(state, &method, target_url, origin, &upstream_resp)
    {
        return Ok(blocked);
    }

    state.record_event(&method, target_url.as_str(), origin, true, "allowed", None);
    Ok(upstream_resp.map(BodyExt::boxed))
}

async fn connect_and_send_upstream(
    state: &ProxyState,
    cancel_rx: &watch::Receiver<bool>,
    method: &Method,
    target_url: &Url,
    origin: &str,
    dial_addrs: &[SocketAddr],
    outbound: Request<ProxyBody>,
) -> Result<Response<Incoming>, Box<Response<ProxyBody>>> {
    let stream =
        match tokio::time::timeout(PROXY_CONNECT_TIMEOUT, TcpStream::connect(dial_addrs)).await {
            Ok(Ok(s)) => s,
            Ok(Err(err)) => {
                state.record_event(
                    method,
                    target_url.as_str(),
                    origin,
                    false,
                    "upstream_error",
                    None,
                );
                return Err(error_boxed(
                    StatusCode::BAD_GATEWAY,
                    "upstream_error",
                    &format!("Échec connexion amont EgressProxy : {err}"),
                ));
            }
            Err(_) => {
                state.record_event(
                    method,
                    target_url.as_str(),
                    origin,
                    false,
                    "upstream_timeout",
                    None,
                );
                return Err(error_boxed(
                    StatusCode::GATEWAY_TIMEOUT,
                    "upstream_timeout",
                    "Délai de connexion amont dépassé",
                ));
            }
        };

    let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await
    else {
        state.record_event(
            method,
            target_url.as_str(),
            origin,
            false,
            "upstream_handshake_error",
            None,
        );
        return Err(error_boxed(
            StatusCode::BAD_GATEWAY,
            "upstream_handshake_error",
            "Échec handshake HTTP amont",
        ));
    };
    let mut upstream_cancel = cancel_rx.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = wait_for_cancel(&mut upstream_cancel) => {}
            _ = conn => {}
        }
    });

    match tokio::time::timeout(PROXY_IO_TIMEOUT, sender.send_request(outbound)).await {
        Ok(Ok(resp)) => Ok(resp),
        Ok(Err(err)) => {
            state.record_event(
                method,
                target_url.as_str(),
                origin,
                false,
                "upstream_error",
                None,
            );
            Err(error_boxed(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                &format!("Échec amont EgressProxy : {err}"),
            ))
        }
        Err(_) => {
            state.record_event(
                method,
                target_url.as_str(),
                origin,
                false,
                "upstream_timeout",
                None,
            );
            Err(error_boxed(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "Délai réponse amont dépassé",
            ))
        }
    }
}

fn build_origin_form_request(
    req: Request<Incoming>,
    target_url: &Url,
) -> Result<Request<ProxyBody>, &'static str> {
    let origin_form = match target_url.query() {
        Some(q) => format!("{}?{q}", target_url.path()),
        None => target_url.path().to_owned(),
    };
    let origin_uri = origin_form
        .parse::<Uri>()
        .map_err(|_| "invalid_upstream_uri")?;
    let canon_host = canonical_url_host(target_url).map_err(|_| "invalid_host_header")?;
    let port = target_url
        .port_or_known_default()
        .ok_or("invalid_host_header")?;
    let normalized_host = if port == 80 {
        canon_host
    } else {
        format!("{canon_host}:{port}")
    };
    let host_val = HeaderValue::from_str(&normalized_host).map_err(|_| "invalid_host_header")?;

    let (mut parts, body) = req.into_parts();
    parts.uri = origin_uri;
    parts.headers.remove("proxy-connection");
    parts.headers.remove(http::header::PROXY_AUTHORIZATION);
    parts.headers.insert(http::header::HOST, host_val);
    Ok(Request::from_parts(parts, body.boxed()))
}

fn build_upstream_proxy_http_request(
    req: Request<Incoming>,
    target_url: &Url,
    upstream: &UpstreamProxyConfig,
) -> Result<Request<ProxyBody>, &'static str> {
    let abs_uri = target_url
        .as_str()
        .parse::<Uri>()
        .map_err(|_| "invalid_upstream_uri")?;
    let mut outbound = build_origin_form_request(req, target_url)?;
    *outbound.uri_mut() = abs_uri;
    if let Some(auth_hdr) = upstream.proxy_authorization_header() {
        outbound
            .headers_mut()
            .insert(http::header::PROXY_AUTHORIZATION, auth_hdr);
    }
    Ok(outbound)
}

const fn is_redirect_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

fn check_redirect_response(
    state: &ProxyState,
    method: &Method,
    target_url: &Url,
    origin: &str,
    upstream_resp: &Response<Incoming>,
) -> Option<Response<ProxyBody>> {
    let Some(loc_str) = upstream_resp
        .headers()
        .get(http::header::LOCATION)
        .and_then(|v| v.to_str().ok())
    else {
        state.record_event(
            method,
            target_url.as_str(),
            origin,
            false,
            "redirect_missing_location",
            None,
        );
        return Some(forbidden_response(
            "redirect_origin_denied",
            "Redirection sans cible vérifiable bloquée",
        ));
    };

    let Ok(resolved_redir) = target_url.join(loc_str) else {
        state.record_event(
            method,
            target_url.as_str(),
            origin,
            false,
            "redirect_unparseable",
            None,
        );
        return Some(forbidden_response(
            "redirect_origin_denied",
            "En-tête Location illisible bloqué",
        ));
    };

    let redir_origin = match normalize_origin(&resolved_redir) {
        Ok(o) => o,
        Err(EgressError::EgressBlocked { reason, .. }) => {
            state.record_event(
                method,
                target_url.as_str(),
                origin,
                false,
                &format!("redirect_{reason}"),
                Some(resolved_redir.to_string()),
            );
            return Some(forbidden_response(
                "redirect_origin_denied",
                "Schéma de redirection interdit",
            ));
        }
        Err(_) => {
            state.record_event(
                method,
                target_url.as_str(),
                origin,
                false,
                "redirect_invalid_origin",
                None,
            );
            return Some(forbidden_response(
                "redirect_origin_denied",
                "Redirection invalide bloquée",
            ));
        }
    };

    if let Err(EgressError::EgressBlocked { reason, .. }) =
        state.policy.check_origin(&redir_origin, state.model_policy)
    {
        state.record_event(
            method,
            target_url.as_str(),
            origin,
            false,
            &format!("redirect_{reason}"),
            Some(redir_origin),
        );
        return Some(forbidden_response(
            "redirect_origin_denied",
            "Redirection hors mandat bloquée par EgressProxy",
        ));
    }

    None
}

fn empty_body() -> ProxyBody {
    Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed()
}

fn full_body(msg: &str) -> ProxyBody {
    Full::new(Bytes::from(msg.to_owned()))
        .map_err(|never| match never {})
        .boxed()
}

fn forbidden_response(code: &str, msg: &str) -> Response<ProxyBody> {
    error_response(StatusCode::FORBIDDEN, code, msg)
}

fn forbidden_boxed(code: &str, msg: &str) -> Box<Response<ProxyBody>> {
    Box::new(forbidden_response(code, msg))
}

fn error_boxed(status: StatusCode, code: &str, msg: &str) -> Box<Response<ProxyBody>> {
    Box::new(error_response(status, code, msg))
}

fn error_response(status: StatusCode, code: &str, msg: &str) -> Response<ProxyBody> {
    let mut resp = Response::new(full_body(msg));
    *resp.status_mut() = status;
    if let Ok(val) = HeaderValue::from_str(code) {
        resp.headers_mut().insert("x-unleash-egress-blocked", val);
    }
    resp
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn normalize_origin_normalizes_case_and_rejects_userinfo_and_file() {
        let plain = Url::parse("http://EXAMPLE.com./path").unwrap();
        assert_eq!(normalize_origin(&plain).unwrap(), "http://example.com:80");

        let tls = Url::parse("https://127.0.0.1:8443/v1").unwrap();
        assert_eq!(normalize_origin(&tls).unwrap(), "https://127.0.0.1:8443");

        let file = Url::parse("file:///etc/passwd").unwrap();
        assert!(matches!(
            normalize_origin(&file),
            Err(EgressError::EgressBlocked { .. })
        ));

        let userinfo = Url::parse("https://alice:topsecret@example.com/p?k=secret").unwrap();
        let err = normalize_origin(&userinfo).unwrap_err();
        assert!(!format!("{err:?}").contains("topsecret"));
        assert!(!format!("{err:?}").contains("secret"));
    }

    #[test]
    fn host_port_allowlist_handles_443_and_rejects_bad_inputs() {
        let ok = EgressPolicy::from_host_ports(&["api.anthropic.com:443"]).unwrap();
        assert!(
            ok.check_origin("https://api.anthropic.com:443", ModelPolicy::Forbidden)
                .is_ok()
        );
        assert!(EgressPolicy::from_host_ports(&["api.anthropic.com"]).is_err());
        assert!(EgressPolicy::from_host_ports(&["api.anthropic.com:0"]).is_err());
        assert!(EgressPolicy::from_host_ports(&["api.anthropic.com:443/path"]).is_err());
        assert!(matches!(
            EgressPolicy::from_host_ports(&["user:secret@api.anthropic.com:443"]),
            Err(EgressError::EgressBlocked { .. })
        ));
        assert!(matches!(
            EgressPolicy::from_host_ports(&["169.254.169.254:80"]),
            Err(EgressError::EgressBlocked { .. })
        ));
        assert!(matches!(
            EgressPolicy::from_host_ports(&["127.0.0.1:8080"]),
            Err(EgressError::EgressBlocked { .. })
        ));
    }

    #[test]
    fn canary_matching_normalizes_loopback_dot_and_scheme() {
        let mut policy = EgressPolicy::from_urls(&["https://allowed.example.com"]).unwrap();
        policy
            .add_model_canary_url("http://127.0.0.1:9090/v1/chat")
            .unwrap();
        policy
            .add_model_canary_url("https://api.openai.com./v1/responses")
            .unwrap();

        for target in [
            "http://127.0.0.1:9090",
            "https://127.0.0.1:9090",
            "http://localhost:9090",
            "http://localhost.:9090",
            "https://[::1]:9090",
            "https://api.openai.com:443",
            "http://api.openai.com:443",
        ] {
            assert!(
                matches!(
                    policy.check_origin(target, ModelPolicy::Forbidden),
                    Err(EgressError::EgressBlocked { ref reason, .. })
                        if reason == "model_policy_forbidden"
                ),
                "canary non bloqué pour {target}"
            );
        }
    }

    #[test]
    fn audit_events_are_fifo_bounded_and_accept_guard_clears_active_on_drop() {
        let state = Arc::new(ProxyState {
            run_id: RunId::from_u128(1),
            lease_id: LeaseId::from_u128(2),
            model_policy: ModelPolicy::Forbidden,
            policy: EgressPolicy::default(),
            upstream: None,
            alive: AtomicBool::new(true),
            revoked: AtomicBool::new(false),
            next_seq: AtomicU64::new(0),
            blocked_count: AtomicU64::new(0),
            events: Mutex::new(VecDeque::new()),
        });
        let binding = EgressProxyBinding {
            addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 18080)),
            state: Arc::downgrade(&state),
        };
        let guard = AcceptLoopAliveGuard(Arc::clone(&state));
        assert!(binding.is_active());
        drop(guard);
        assert!(!binding.is_active());

        let total = MAX_EGRESS_AUDIT_EVENTS + 10;
        for idx in 0..total {
            state.record_event(
                &Method::GET,
                &format!("https://u:sec{idx}@example.com/p?k=val{idx}#frag"),
                "https://example.com:443",
                false,
                "blocked",
                None,
            );
        }
        let guard_events = state.events.lock().unwrap();
        assert_eq!(guard_events.len(), MAX_EGRESS_AUDIT_EVENTS);
        assert_eq!(guard_events.front().unwrap().sequence, 11);
        assert_eq!(guard_events.back().unwrap().sequence, total as u64);
        assert!(!guard_events.front().unwrap().target_url.contains("sec"));
        assert!(!guard_events.front().unwrap().target_url.contains("val"));
    }

    async fn spawn_fake_upstream_proxy() -> (SocketAddr, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded_bg = Arc::clone(&recorded);
        let task = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let rec = Arc::clone(&recorded_bg);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    let head =
                        String::from_utf8_lossy(buf.get(..n).unwrap_or_default()).to_string();
                    rec.lock().unwrap().push(head.clone());
                    let first_line = head.lines().next().unwrap_or("");
                    if first_line.starts_with("CONNECT allowed.example.org:443 ") {
                        let _ = sock
                            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                            .await;
                        let mut ping = [0u8; 4];
                        if sock.read_exact(&mut ping).await.is_ok() {
                            let _ = sock.write_all(b"pong-via-upstream").await;
                        }
                    } else if first_line.starts_with("CONNECT ") {
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 13\r\n\r\negress_denied",
                            )
                            .await;
                    } else {
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 18\r\nConnection: close\r\n\r\nplain-via-upstream",
                            )
                            .await;
                    }
                });
            }
        });
        (addr, recorded, task)
    }

    #[tokio::test]
    async fn opus_031_upstream_proxy_chains_connect_and_http_without_direct_dial() {
        use std::sync::atomic::AtomicUsize;

        let spy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let spy_addr = spy_listener.local_addr().unwrap();
        let spy_hits = Arc::new(AtomicUsize::new(0));
        let spy_hits_bg = Arc::clone(&spy_hits);
        let spy_task = tokio::spawn(async move {
            while spy_listener.accept().await.is_ok() {
                spy_hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        let (upstream_addr, recorded, upstream_task) = spawn_fake_upstream_proxy().await;
        let policy = EgressPolicy::from_urls_allowing_loopback(&[
            "https://allowed.example.org:443",
            "https://denied.example.org:443",
            &format!("http://{spy_addr}"),
            &format!("https://{spy_addr}"),
        ])
        .unwrap();
        let upstream_cfg = UpstreamProxyConfig::new(upstream_addr)
            .with_bearer_token("tok-opus031-secret")
            .unwrap();
        assert!(!format!("{upstream_cfg:?}").contains("tok-opus031-secret"));

        let proxy = EgressProxy::start_with_upstream(
            RunId::from_u128(31),
            LeaseId::from_u128(31),
            ModelPolicy::Forbidden,
            policy,
            Some(upstream_cfg),
        )
        .await
        .unwrap();

        // 1. CONNECT autorisé -> 200 + tunnel bidirectionnel via l'amont (sans DNS local).
        let mut s_ok = TcpStream::connect(proxy.addr()).await.unwrap();
        s_ok.write_all(
            b"CONNECT allowed.example.org:443 HTTP/1.1\r\nHost: allowed.example.org:443\r\n\r\n",
        )
        .await
        .unwrap();
        let mut hdr = vec![0u8; 512];
        let n = s_ok.read(&mut hdr).await.unwrap();
        let status_line = String::from_utf8_lossy(hdr.get(..n).unwrap_or_default());
        assert!(
            status_line.starts_with("HTTP/1.1 200 "),
            "got {status_line}"
        );
        s_ok.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 17];
        s_ok.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong-via-upstream");

        // 2. CONNECT refusé par l'amont -> 403 relayé sans ouvrir de tunnel.
        let mut s_deny = TcpStream::connect(proxy.addr()).await.unwrap();
        s_deny
            .write_all(
                b"CONNECT denied.example.org:443 HTTP/1.1\r\nHost: denied.example.org:443\r\n\r\n",
            )
            .await
            .unwrap();
        let mut deny_buf = vec![0u8; 512];
        let dn = s_deny.read(&mut deny_buf).await.unwrap();
        let deny_str = String::from_utf8_lossy(deny_buf.get(..dn).unwrap_or_default());
        assert!(deny_str.starts_with("HTTP/1.1 403 "), "got {deny_str}");

        // 3. CONNECT et GET vers l'adresse espionne -> 0 dial direct vers spy_addr.
        let mut s_spy_c = TcpStream::connect(proxy.addr()).await.unwrap();
        s_spy_c
            .write_all(
                format!("CONNECT {spy_addr} HTTP/1.1\r\nHost: {spy_addr}\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let mut spy_resp = vec![0u8; 512];
        let _ = s_spy_c.read(&mut spy_resp).await.unwrap();

        let mut s_spy_h = TcpStream::connect(proxy.addr()).await.unwrap();
        s_spy_h
            .write_all(
                format!("GET http://{spy_addr}/probe HTTP/1.1\r\nHost: {spy_addr}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut http_resp = Vec::new();
        let _ = s_spy_h.read_to_end(&mut http_resp).await.unwrap();
        assert!(String::from_utf8_lossy(&http_resp).contains("plain-via-upstream"));

        assert_eq!(spy_hits.load(Ordering::SeqCst), 0);
        {
            let rec = recorded.lock().unwrap();
            assert!(rec.iter().any(|h| {
                h.starts_with("CONNECT allowed.example.org:443 ")
                    && h.to_ascii_lowercase()
                        .contains("proxy-authorization: bearer tok-opus031-secret")
            }));
            assert!(
                rec.iter()
                    .any(|h| h.starts_with(&format!("GET http://{spy_addr}/probe ")))
            );
        }

        proxy.shutdown().await;
        upstream_task.abort();
        spy_task.abort();
    }
}

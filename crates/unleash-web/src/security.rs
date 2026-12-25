// SPDX-License-Identifier: Apache-2.0
//! Durcissement HTTP de `unleash-web` (`ADR-27`) :
//! - Résolution `trusted_proxies` anti-spoofing (`X-Forwarded-For` de droite à gauche, `X-Forwarded-Proto`) ;
//! - Validation `Host` anti-DNS-rebinding ;
//! - Protection CSRF (`Origin`, `Sec-Fetch-Site`, `X-Unleash-CSRF` temps constant) ;
//! - En-têtes de sécurité systématiques (CSP stricte, HSTS, `Clear-Site-Data`, `nosniff`, `DENY`, COOP/CORP) ;
//! - Rate-limiting borné anti brute-force par IP client et par compte.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use http::HeaderMap;
use http::header::{
    CONTENT_SECURITY_POLICY, HOST, HeaderName, HeaderValue, ORIGIN, REFERRER_POLICY,
    STRICT_TRANSPORT_SECURITY, VARY, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use ipnet::IpNet;

use crate::config::{NormalizedOrigin, TrustedProxyConfig, is_loopback_host};
use crate::error::HttpApiError;
use crate::session::sha256_digest;

/// Politique Content-Security-Policy stricte appliquée à chaque réponse d'`unleash-web`.
pub const STRICT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'sha256-38RhXrc7EdReTKsOm23ZPOCUgniTUUcjky8QOOrQx6o='; img-src 'self' data:; font-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; object-src 'none'; form-action 'self'";

/// En-tête CSRF applicatif vérifié en temps constant.
pub const CSRF_HEADER_NAME: &str = "x-unleash-csrf";

/// En-tête Fetch Metadata vérifié contre les requêtes cross-site.
pub const SEC_FETCH_SITE_HEADER: &str = "sec-fetch-site";

/// Nom du cookie de session en contexte HTTPS (`__Host-` impose `Secure; Path=/`, sans `Domain`).
pub const SECURE_SESSION_COOKIE_NAME: &str = "__Host-unleash_session";

/// Nom du cookie de session en loopback HTTP local uniquement.
pub const LOCAL_SESSION_COOKIE_NAME: &str = "unleash_session";

/// Nom du cookie CSRF pré-authentification en contexte HTTPS.
pub const SECURE_PREAUTH_CSRF_COOKIE_NAME: &str = "__Host-unleash_preauth_csrf";

/// Nom du cookie CSRF pré-authentification en loopback HTTP local.
pub const LOCAL_PREAUTH_CSRF_COOKIE_NAME: &str = "unleash_preauth_csrf";

/// Nom du cookie de liaison de transaction OIDC en contexte HTTPS (`__Host-` impose `Secure; Path=/`, sans `Domain`, contre le cookie-tossing inter-sous-domaines, `OPUS-188`).
pub const SECURE_OIDC_TX_COOKIE_NAME: &str = "__Host-unleash_oidc_tx";

/// Nom du cookie de liaison de transaction OIDC en loopback HTTP local.
pub const LOCAL_OIDC_TX_COOKIE_NAME: &str = "unleash_oidc_tx";

const MAX_RATE_LIMIT_ENTRIES: usize = 4_096;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(300);

/// Contexte réseau résolu pour une requête entrante après contrôle `trusted_proxies`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerContext {
    /// Adresse TCP directe du pair connecté.
    pub peer_addr: SocketAddr,
    /// `true` uniquement si `peer_addr.ip()` appartient à `trusted_proxies`.
    pub from_trusted_proxy: bool,
    /// IP client effective (extraite de droite à gauche de `X-Forwarded-For` si proxy approuvé, sinon `peer_addr.ip()`).
    pub client_ip: IpAddr,
    /// `true` si la requête arrive en TLS natif ou via un proxy approuvé déclarant `X-Forwarded-Proto: https`.
    pub is_secure: bool,
    /// Identité utilisateur injectée par le proxy (uniquement si `from_trusted_proxy == true`).
    pub trusted_proxy_user: Option<String>,
    /// Groupes injectés par le proxy (uniquement si `from_trusted_proxy == true`).
    pub trusted_proxy_groups: Vec<String>,
}

/// Résout le contexte réseau et proxy d'une requête entrante en ignorant totalement tout en-tête
/// `X-Forwarded-*` si le pair TCP n'appartient pas à `trusted_proxies`.
#[must_use]
pub fn resolve_peer_context(
    peer_addr: SocketAddr,
    headers: &HeaderMap,
    is_native_tls: bool,
    trusted_proxies: &[IpNet],
    trusted_proxy_cfg: Option<&TrustedProxyConfig>,
) -> PeerContext {
    let canonical_peer_ip = peer_addr.ip().to_canonical();
    let from_trusted_proxy = is_trusted_proxy_ip(canonical_peer_ip, trusted_proxies);
    if !from_trusted_proxy {
        return PeerContext {
            peer_addr,
            from_trusted_proxy: false,
            client_ip: canonical_peer_ip,
            is_secure: is_native_tls,
            trusted_proxy_user: None,
            trusted_proxy_groups: Vec::new(),
        };
    }

    let forwarded_proto_https = extract_rightmost_header_token(headers, "x-forwarded-proto")
        .is_some_and(|proto| proto.eq_ignore_ascii_case("https"));
    let is_secure = is_native_tls || forwarded_proto_https;
    let client_ip = resolve_client_ip_from_xff(headers, canonical_peer_ip, trusted_proxies);

    let (trusted_proxy_user, trusted_proxy_groups) = match trusted_proxy_cfg {
        Some(cfg) => extract_trusted_proxy_identity(headers, cfg),
        None => (None, Vec::new()),
    };

    PeerContext {
        peer_addr,
        from_trusted_proxy: true,
        client_ip,
        is_secure,
        trusted_proxy_user,
        trusted_proxy_groups,
    }
}

fn is_trusted_proxy_ip(ip: IpAddr, trusted_proxies: &[IpNet]) -> bool {
    let canonical = ip.to_canonical();
    trusted_proxies
        .iter()
        .any(|net| net.contains(&canonical) || net.contains(&ip))
}

fn extract_rightmost_header_token(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut last: Option<String> = None;
    for val in headers.get_all(name) {
        if let Ok(text) = val.to_str() {
            for part in text.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    last = Some(trimmed.to_owned());
                }
            }
        }
    }
    last
}

fn resolve_client_ip_from_xff(
    headers: &HeaderMap,
    peer_ip: IpAddr,
    trusted_proxies: &[IpNet],
) -> IpAddr {
    let mut tokens: Vec<&str> = Vec::new();
    for val in headers.get_all("x-forwarded-for") {
        let Ok(text) = val.to_str() else {
            return peer_ip;
        };
        for part in text.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                tokens.push(trimmed);
            }
        }
    }
    for token in tokens.into_iter().rev() {
        let Ok(raw_ip) = token.parse::<IpAddr>() else {
            return peer_ip;
        };
        let ip = raw_ip.to_canonical();
        if !is_trusted_proxy_ip(ip, trusted_proxies) {
            return ip;
        }
    }
    peer_ip
}

fn extract_trusted_proxy_identity(
    headers: &HeaderMap,
    cfg: &TrustedProxyConfig,
) -> (Option<String>, Vec<String>) {
    let Ok(user_hdr_name) = HeaderName::from_bytes(cfg.user_header.as_bytes()) else {
        return (None, Vec::new());
    };
    let mut user_values = headers.get_all(&user_hdr_name).iter();
    let Some(first_user) = user_values.next() else {
        return (None, Vec::new());
    };
    // Anti-smuggling : rejeter si l'en-tête utilisateur est dupliqué.
    if user_values.next().is_some() {
        return (None, Vec::new());
    }
    let Ok(raw_user) = first_user.to_str() else {
        return (None, Vec::new());
    };
    let user = raw_user.trim();
    if user.is_empty() || user.len() > 256 || user.chars().any(char::is_control) {
        return (None, Vec::new());
    }

    let mut groups = Vec::new();
    if let Some(ref groups_hdr_str) = cfg.groups_header
        && let Ok(groups_hdr_name) = HeaderName::from_bytes(groups_hdr_str.as_bytes())
    {
        for val in headers.get_all(&groups_hdr_name) {
            if let Ok(text) = val.to_str() {
                for item in text.split([',', ';', ' ', '\t']) {
                    let g = item.trim();
                    if !g.is_empty() && g.len() <= 256 && !g.chars().any(char::is_control) {
                        groups.push(g.to_owned());
                    }
                }
            }
        }
    }

    (Some(user.to_owned()), groups)
}

/// Valide l'en-tête `Host` contre l'origine publique ou les hôtes loopback autorisés (anti DNS-rebinding).
///
/// # Errors
/// Retourne [`HttpApiError`] (`421 Misdirected Request`) si l'en-tête `Host` est absent, dupliqué
/// ou ne correspond ni à `public_origin` ni à l'hôte loopback attendu.
#[cfg(test)]
pub(crate) fn validate_host_header(
    headers: &HeaderMap,
    public_origin: Option<&NormalizedOrigin>,
    bound_addr: SocketAddr,
) -> Result<(), HttpApiError> {
    validate_host_header_for_mode(headers, public_origin, bound_addr, false)
}

/// Variante de [`validate_host_header`] acceptant un hôte interne sur `bound_addr.port()` lorsque
/// le mode `persistent_confined_ui` (passerelle signée HMAC `ai-guard`) est explicitement actif.
///
/// # Errors
/// Retourne [`HttpApiError`] (`421 Misdirected Request`) si l'en-tête `Host` est absent, dupliqué,
/// malformé ou hors périmètre autorisé.
pub(crate) fn validate_host_header_for_mode(
    headers: &HeaderMap,
    public_origin: Option<&NormalizedOrigin>,
    bound_addr: SocketAddr,
    allow_confined_internal_host: bool,
) -> Result<(), HttpApiError> {
    let mut all_hosts = headers.get_all(HOST).iter();
    let Some(first) = all_hosts.next() else {
        return Err(HttpApiError::misdirected_request("En-tête Host manquant."));
    };
    if all_hosts.next().is_some() {
        return Err(HttpApiError::misdirected_request(
            "En-têtes Host multiples refusés.",
        ));
    }
    let Ok(host_str) = first.to_str() else {
        return Err(HttpApiError::misdirected_request(
            "En-tête Host non ASCII invalide.",
        ));
    };
    let trimmed = host_str.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        || trimmed.contains(['/', '@', '\\'])
    {
        return Err(HttpApiError::misdirected_request("En-tête Host malformé."));
    }

    if let Some(origin) = public_origin {
        if origin.matches_host_header(trimmed)
            || matches_exact_bound_addr_header(trimmed, bound_addr)
            || (allow_confined_internal_host
                && matches_bound_port_host_header(trimmed, bound_addr.port()))
        {
            return Ok(());
        }
        return Err(HttpApiError::misdirected_request(
            "En-tête Host non autorisé (protection anti DNS-rebinding).",
        ));
    }

    if matches_loopback_host_header(trimmed, bound_addr.port())
        || (allow_confined_internal_host
            && matches_bound_port_host_header(trimmed, bound_addr.port()))
    {
        return Ok(());
    }

    Err(HttpApiError::misdirected_request(
        "En-tête Host non autorisé (protection anti DNS-rebinding).",
    ))
}

fn matches_bound_port_host_header(host_header: &str, bound_port: u16) -> bool {
    let lower = host_header.to_ascii_lowercase();
    match split_host_and_port(&lower) {
        Some((host_part, Some(port))) => !host_part.is_empty() && port == bound_port,
        Some((host_part, None)) => !host_part.is_empty() && (bound_port == 80 || bound_port == 443),
        None => false,
    }
}

fn matches_exact_bound_addr_header(host_header: &str, bound_addr: SocketAddr) -> bool {
    let expected = bound_addr.to_string();
    host_header.eq_ignore_ascii_case(&expected)
}

fn matches_loopback_host_header(host_header: &str, bound_port: u16) -> bool {
    let lower = host_header.to_ascii_lowercase();
    if let Some((host_part, port_part)) = split_host_and_port(&lower) {
        if !is_loopback_host(host_part) {
            return false;
        }
        return match port_part {
            Some(p) => p == bound_port,
            None => true,
        };
    }
    false
}

fn split_host_and_port(host_header: &str) -> Option<(&str, Option<u16>)> {
    if let Some(rest) = host_header.strip_prefix('[') {
        let end_bracket = rest.find(']')?;
        let end_pos = end_bracket.checked_add(1)?;
        let host = host_header.get(..=end_pos)?;
        let after = rest.get(end_pos..)?;
        if after.is_empty() {
            return Some((host, None));
        }
        let port_str = after.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    match host_header.rsplit_once(':') {
        Some((host, port_str)) if !host.contains(':') => {
            let port = port_str.parse::<u16>().ok()?;
            Some((host, Some(port)))
        }
        _ => Some((host_header, None)),
    }
}

/// Vérifie les en-têtes anti-CSRF `Sec-Fetch-Site` et `Origin` avant authentification, avec prise
/// en charge du mode `persistent_confined_ui` (passerelle `ai-guard`).
///
/// # Errors
/// Retourne [`HttpApiError`] (`403 Forbidden`) si `Sec-Fetch-Site` ou `Origin` viole la garde CSRF.
pub(crate) fn validate_origin_and_fetch_site_for_mode(
    headers: &HeaderMap,
    public_origin: Option<&NormalizedOrigin>,
    bound_addr: SocketAddr,
    is_secure: bool,
    require_origin: bool,
    allow_confined_proxy_origin: bool,
) -> Result<(), HttpApiError> {
    // 1. Sec-Fetch-Site : accepter uniquement "same-origin" ou "none" s'il est présent.
    let mut fetch_sites = headers.get_all(SEC_FETCH_SITE_HEADER).iter();
    if let Some(first_site) = fetch_sites.next() {
        if fetch_sites.next().is_some() {
            return Err(HttpApiError::forbidden(
                "En-têtes Sec-Fetch-Site multiples refusés.",
            ));
        }
        let Ok(site_val) = first_site.to_str() else {
            return Err(HttpApiError::forbidden("En-tête Sec-Fetch-Site invalide."));
        };
        let site = site_val.trim();
        if !site.eq_ignore_ascii_case("same-origin") && !site.eq_ignore_ascii_case("none") {
            return Err(HttpApiError::forbidden(
                "Requête cross-site ou same-site refusée par Sec-Fetch-Site.",
            ));
        }
    }

    // 2. Origin : obligatoire sur tout POST ; si présent sur GET /api/v1/events, doit correspondre.
    let mut origins = headers.get_all(ORIGIN).iter();
    let Some(first_origin) = origins.next() else {
        if require_origin {
            return Err(HttpApiError::forbidden(
                "En-tête Origin obligatoire pour les requêtes mutantes.",
            ));
        }
        return Ok(());
    };
    if origins.next().is_some() {
        return Err(HttpApiError::forbidden(
            "En-têtes Origin multiples refusés.",
        ));
    }
    let Ok(origin_str) = first_origin.to_str() else {
        return Err(HttpApiError::forbidden(
            "En-tête Origin non ASCII invalide.",
        ));
    };
    let parsed_origin = NormalizedOrigin::parse(origin_str, true)
        .map_err(|_| HttpApiError::forbidden("En-tête Origin invalide ou nul."))?;

    let matches_expected = if let Some(expected) = public_origin {
        parsed_origin == *expected
    } else if allow_confined_proxy_origin {
        // AUD-P5-UNLEASH-008 : jamais de wildcard `https://*` en mode persistent_confined_ui ;
        // en l'absence de `public_origin`, l'origine doit correspondre strictement à l'hôte
        // (`X-Forwarded-Host` ou `Host`) et être HTTPS (ou loopback en dev local).
        let scheme_ok = parsed_origin.is_https() || is_loopback_host(&parsed_origin.host);
        let expected_host_header = headers
            .get("x-forwarded-host")
            .or_else(|| headers.get(HOST))
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| raw.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let host_ok = expected_host_header
            .and_then(split_host_and_port)
            .is_some_and(|(h, p)| {
                let norm_host = h.to_ascii_lowercase();
                let default_port = if parsed_origin.is_https() { 443 } else { 80 };
                let expected_port = p.unwrap_or(default_port);
                norm_host == parsed_origin.host && expected_port == parsed_origin.port
            });
        scheme_ok && host_ok
    } else {
        let expected_scheme = if is_secure { "https" } else { "http" };
        parsed_origin.scheme == expected_scheme
            && is_loopback_host(&parsed_origin.host)
            && parsed_origin.port == bound_addr.port()
    };

    if !matches_expected {
        return Err(HttpApiError::forbidden(
            "Origine non autorisée (protection anti-CSRF).",
        ));
    }
    Ok(())
}

/// Applique les en-têtes de sécurité obligatoires à chaque réponse HTTP d'`unleash-web`.
pub fn apply_security_headers(headers: &mut HeaderMap, is_secure: bool, clear_site_data: bool) {
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(STRICT_CSP),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), geolocation=(), microphone=()"),
    );
    headers.insert(
        VARY,
        HeaderValue::from_static("Sec-Fetch-Dest, Sec-Fetch-Mode, Sec-Fetch-Site"),
    );
    if is_secure {
        headers.insert(
            STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
        if clear_site_data {
            headers.insert(
                HeaderName::from_static("clear-site-data"),
                HeaderValue::from_static("\"cookies\", \"storage\", \"cache\""),
            );
        }
    }
}

/// Retourne le nom canonique du cookie de session selon le transport sécurisé.
#[must_use]
pub const fn session_cookie_name(is_secure: bool) -> &'static str {
    if is_secure {
        SECURE_SESSION_COOKIE_NAME
    } else {
        LOCAL_SESSION_COOKIE_NAME
    }
}

/// Retourne le nom canonique du cookie CSRF pré-authentification selon le transport sécurisé.
#[must_use]
pub const fn preauth_csrf_cookie_name(is_secure: bool) -> &'static str {
    if is_secure {
        SECURE_PREAUTH_CSRF_COOKIE_NAME
    } else {
        LOCAL_PREAUTH_CSRF_COOKIE_NAME
    }
}

/// Retourne le nom canonique du cookie de liaison de transaction OIDC selon le transport sécurisé.
#[must_use]
pub const fn oidc_tx_cookie_name(is_secure: bool) -> &'static str {
    if is_secure {
        SECURE_OIDC_TX_COOKIE_NAME
    } else {
        LOCAL_OIDC_TX_COOKIE_NAME
    }
}

/// Construit la valeur d'en-tête `Set-Cookie` pour le cookie de session.
#[must_use]
pub fn format_session_set_cookie(token: &str, is_secure: bool, max_age_secs: u64) -> String {
    let name = session_cookie_name(is_secure);
    if is_secure {
        format!("{name}={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={max_age_secs}")
    } else {
        format!("{name}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age_secs}")
    }
}

/// Construit la valeur `Set-Cookie` d'effacement du cookie de session.
#[must_use]
pub fn format_clear_session_cookie(is_secure: bool) -> String {
    let name = session_cookie_name(is_secure);
    if is_secure {
        format!("{name}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0")
    } else {
        format!("{name}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
    }
}

/// Construit la valeur `Set-Cookie` pour le jeton CSRF pré-authentification.
#[must_use]
pub fn format_preauth_csrf_cookie(token: &str, is_secure: bool) -> String {
    let name = preauth_csrf_cookie_name(is_secure);
    if is_secure {
        format!("{name}={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=900")
    } else {
        format!("{name}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=900")
    }
}

/// Construit la valeur `Set-Cookie` d'effacement du cookie CSRF pré-authentification.
#[must_use]
pub fn format_clear_preauth_csrf_cookie(is_secure: bool) -> String {
    let name = preauth_csrf_cookie_name(is_secure);
    if is_secure {
        format!("{name}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0")
    } else {
        format!("{name}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
    }
}

/// Construit la valeur `Set-Cookie` de liaison de transaction OIDC (`SameSite=Lax`, `__Host-` + `Path=/` sous HTTPS contre la fixation inter-origines, `OPUS-188`).
#[must_use]
pub fn format_oidc_tx_cookie(binding_token: &str, is_secure: bool, max_age_secs: u64) -> String {
    let name = oidc_tx_cookie_name(is_secure);
    if is_secure {
        format!(
            "{name}={binding_token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={max_age_secs}"
        )
    } else {
        format!(
            "{name}={binding_token}; HttpOnly; SameSite=Lax; Path=/api/v1/auth/oidc/callback; Max-Age={max_age_secs}"
        )
    }
}

/// Construit la valeur `Set-Cookie` d'effacement du cookie de transaction OIDC.
#[must_use]
pub fn format_clear_oidc_tx_cookie(is_secure: bool) -> String {
    let name = oidc_tx_cookie_name(is_secure);
    if is_secure {
        format!("{name}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0")
    } else {
        format!("{name}=; HttpOnly; SameSite=Lax; Path=/api/v1/auth/oidc/callback; Max-Age=0")
    }
}

/// Extrait la valeur d'un cookie nommé depuis les en-têtes `Cookie` d'une requête.
///
/// Fail-closed contre le cookie-tossing : si plusieurs paires portent le même nom `name` avec des
/// valeurs divergentes (ou une valeur vide), retourne `None`.
#[must_use]
pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut matched: Option<&str> = None;
    for hdr in headers.get_all(http::header::COOKIE) {
        let Ok(raw) = hdr.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let trimmed = pair.trim();
            if let Some((k, v)) = trimmed.split_once('=')
                && k.trim() == name
            {
                let val = v.trim();
                if val.is_empty() {
                    return None;
                }
                if let Some(prev) = matched {
                    if prev != val {
                        return None;
                    }
                } else {
                    matched = Some(val);
                }
            }
        }
    }
    matched.map(str::to_owned)
}

/// Extrait la valeur unique de l'en-tête `X-Unleash-CSRF`.
#[must_use]
pub fn extract_csrf_header(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all(CSRF_HEADER_NAME).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[derive(Debug, Clone)]
struct RateLimitBucket {
    failures: u32,
    window_start: Instant,
    locked_until: Option<Instant>,
}

/// Limiteur borné anti brute-force par IP client et par condensat de clé de compte sur
/// `/api/v1/auth/login`.
#[derive(Debug)]
pub struct AuthRateLimiter {
    max_failures: u32,
    base_lockout_secs: u64,
    ip_buckets: Mutex<HashMap<IpAddr, RateLimitBucket>>,
    account_buckets: Mutex<HashMap<[u8; 32], RateLimitBucket>>,
}

impl Default for AuthRateLimiter {
    fn default() -> Self {
        Self::new(5, 10)
    }
}

impl AuthRateLimiter {
    /// Crée un limiteur anti brute-force configurable.
    #[must_use]
    pub fn new(max_failures: u32, base_lockout_secs: u64) -> Self {
        Self {
            max_failures: max_failures.max(1),
            base_lockout_secs: base_lockout_secs.max(1),
            ip_buckets: Mutex::new(HashMap::new()),
            account_buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Vérifie si `(client_ip, account_key)` est actuellement bloqué (`Err(retry_after_secs)`).
    ///
    /// # Errors
    /// Retourne le nombre de secondes restantes avant déblocage (`Retry-After`).
    pub fn check(&self, client_ip: IpAddr, account_key: &str) -> Result<(), u64> {
        let now = Instant::now();
        let canonical_ip = client_ip.to_canonical();
        let account_hash = sha256_digest(account_key.as_bytes());
        let ip_wait = check_bucket_map(&self.ip_buckets, &canonical_ip, now);
        let acct_wait = check_bucket_map(&self.account_buckets, &account_hash, now);
        let wait = ip_wait.max(acct_wait);
        if wait > 0 {
            return Err(wait);
        }
        Ok(())
    }

    /// Enregistre un échec d'authentification et applique le backoff progressif en cas de dépassement.
    pub fn record_failure(&self, client_ip: IpAddr, account_key: &str) -> Option<u64> {
        let now = Instant::now();
        let canonical_ip = client_ip.to_canonical();
        let account_hash = sha256_digest(account_key.as_bytes());
        let w1 = record_failure_in_map(
            &self.ip_buckets,
            canonical_ip,
            now,
            self.max_failures,
            self.base_lockout_secs,
        );
        let w2 = record_failure_in_map(
            &self.account_buckets,
            account_hash,
            now,
            self.max_failures,
            self.base_lockout_secs,
        );
        match (w1, w2) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    /// Réinitialise le compteur d'échecs après authentification réussie.
    pub fn record_success(&self, client_ip: IpAddr, account_key: &str) {
        let canonical_ip = client_ip.to_canonical();
        let account_hash = sha256_digest(account_key.as_bytes());
        if let Ok(mut guard) = self.ip_buckets.lock() {
            guard.remove(&canonical_ip);
        }
        if let Ok(mut guard) = self.account_buckets.lock() {
            guard.remove(&account_hash);
        }
    }
}

#[derive(Debug, Clone)]
struct IpWindowCounter {
    count: u32,
    window_start: Instant,
}

/// Limiteur borné par IP client à fenêtre fixe (anti-DoS `/oidc/login` et anti-churn auto-sessions).
#[derive(Debug)]
pub(crate) struct IpWindowRateLimiter {
    max_requests: u32,
    window: Duration,
    buckets: Mutex<HashMap<IpAddr, IpWindowCounter>>,
}

impl IpWindowRateLimiter {
    #[must_use]
    pub(crate) fn new(max_requests: u32, window: Duration) -> Self {
        Self {
            max_requests: max_requests.max(1),
            window: window.max(Duration::from_secs(1)),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn check_and_record(&self, client_ip: IpAddr) -> Result<(), u64> {
        let now = Instant::now();
        let canonical_ip = client_ip.to_canonical();
        let mut guard = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if guard.len() >= MAX_RATE_LIMIT_ENTRIES && !guard.contains_key(&canonical_ip) {
            guard.retain(|_, c| now.saturating_duration_since(c.window_start) < self.window);
            if guard.len() >= MAX_RATE_LIMIT_ENTRIES {
                let victim = guard
                    .iter()
                    .filter(|(_, c)| c.count < self.max_requests)
                    .min_by_key(|(_, c)| c.window_start)
                    .or_else(|| guard.iter().min_by_key(|(_, c)| c.window_start))
                    .map(|(k, _)| *k);
                if let Some(k) = victim {
                    guard.remove(&k);
                }
            }
        }

        let entry = guard.entry(canonical_ip).or_insert(IpWindowCounter {
            count: 0,
            window_start: now,
        });
        if now.saturating_duration_since(entry.window_start) >= self.window {
            entry.count = 0;
            entry.window_start = now;
        }
        if entry.count >= self.max_requests {
            let elapsed = now.saturating_duration_since(entry.window_start);
            let remaining = self.window.saturating_sub(elapsed).as_secs().max(1);
            return Err(remaining);
        }
        entry.count = entry.count.saturating_add(1);
        Ok(())
    }
}

fn check_bucket_map<K, Q>(map: &Mutex<HashMap<K, RateLimitBucket>>, key: &Q, now: Instant) -> u64
where
    K: std::borrow::Borrow<Q> + Eq + std::hash::Hash,
    Q: Eq + std::hash::Hash + ?Sized,
{
    let guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(bucket) = guard.get(key) else {
        return 0;
    };
    if let Some(until) = bucket.locked_until
        && until > now
    {
        return until.saturating_duration_since(now).as_secs().max(1);
    }
    0
}

fn record_failure_in_map<K>(
    map: &Mutex<HashMap<K, RateLimitBucket>>,
    key: K,
    now: Instant,
    max_failures: u32,
    base_lockout_secs: u64,
) -> Option<u64>
where
    K: Eq + std::hash::Hash + Clone,
{
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.len() >= MAX_RATE_LIMIT_ENTRIES && !guard.contains_key(&key) {
        guard.retain(|_, b| {
            now.saturating_duration_since(b.window_start) < RATE_LIMIT_WINDOW
                || b.locked_until.is_some_and(|u| u > now)
        });
        if guard.len() >= MAX_RATE_LIMIT_ENTRIES {
            // Évincer d'abord l'entrée non verrouillée la plus ancienne, et seulement en dernier
            // recours une entrée verrouillée la plus proche d'expirer.
            let victim = guard
                .iter()
                .filter(|(_, b)| b.locked_until.is_none_or(|u| u <= now))
                .min_by_key(|(_, b)| b.window_start)
                .or_else(|| guard.iter().min_by_key(|(_, b)| b.locked_until))
                .map(|(k, _)| k.clone());
            if let Some(oldest) = victim {
                guard.remove(&oldest);
            }
        }
    }

    let entry = guard.entry(key).or_insert(RateLimitBucket {
        failures: 0,
        window_start: now,
        locked_until: None,
    });

    if now.saturating_duration_since(entry.window_start) >= RATE_LIMIT_WINDOW
        && entry.locked_until.is_none_or(|u| u <= now)
    {
        entry.failures = 0;
        entry.window_start = now;
        entry.locked_until = None;
    }

    entry.failures = entry.failures.saturating_add(1);
    if entry.failures >= max_failures {
        let exponent = entry.failures.saturating_sub(max_failures).min(5);
        let factor = 1u64.checked_shl(exponent).unwrap_or(32);
        let lock_secs = base_lockout_secs.saturating_mul(factor).min(300);
        entry.locked_until = Some(now + Duration::from_secs(lock_secs));
        return Some(lock_secs);
    }
    None
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    #[test]
    fn peer_context_ignores_forwarded_headers_from_untrusted_source() {
        let untrusted_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)), 4444);
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        headers.insert("x-forwarded-for", HeaderValue::from_static("198.51.100.7"));
        headers.insert("x-forwarded-user", HeaderValue::from_static("root"));
        headers.insert(
            "x-forwarded-groups",
            HeaderValue::from_static("unleash-operator"),
        );

        let trusted = vec!["127.0.0.1/32".parse::<IpNet>().expect("cidr")];
        let tp_cfg = TrustedProxyConfig::default();
        let ctx = resolve_peer_context(untrusted_peer, &headers, false, &trusted, Some(&tp_cfg));

        assert!(!ctx.from_trusted_proxy);
        assert!(!ctx.is_secure);
        assert_eq!(ctx.client_ip, untrusted_peer.ip());
        assert!(ctx.trusted_proxy_user.is_none());
        assert!(ctx.trusted_proxy_groups.is_empty());
    }

    #[test]
    fn peer_context_parses_xff_right_to_left_and_proto_from_trusted_proxy() {
        let proxy_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 244, 0, 5)), 5555);
        let mut headers = HeaderMap::new();
        // Un client malveillant a tenté d'injecter 1.2.3.4 à gauche ; le proxy ajoute la vraie IP à droite.
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 198.51.100.42, 10.244.0.9"),
        );
        headers.insert("x-forwarded-proto", HeaderValue::from_static("http, https"));
        headers.insert("x-forwarded-user", HeaderValue::from_static("alice"));
        headers.insert(
            "x-forwarded-groups",
            HeaderValue::from_static("ops, unleash-operator"),
        );

        let trusted = vec!["10.244.0.0/16".parse::<IpNet>().expect("cidr")];
        let tp_cfg = TrustedProxyConfig::default();
        let ctx = resolve_peer_context(proxy_peer, &headers, false, &trusted, Some(&tp_cfg));

        assert!(ctx.from_trusted_proxy);
        assert!(ctx.is_secure);
        assert_eq!(ctx.client_ip, IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42)));
        assert_eq!(ctx.trusted_proxy_user.as_deref(), Some("alice"));
        assert_eq!(ctx.trusted_proxy_groups, vec!["ops", "unleash-operator"]);
    }

    #[test]
    fn peer_context_normalizes_dual_stack_ipv4_mapped_ipv6() {
        let mapped_proxy = SocketAddr::new(IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()), 4321);
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("::ffff:198.51.100.77, ::ffff:127.0.0.1"),
        );

        let trusted = vec!["127.0.0.1/32".parse::<IpNet>().expect("cidr")];
        let ctx = resolve_peer_context(mapped_proxy, &headers, false, &trusted, None);
        assert!(ctx.from_trusted_proxy);
        assert!(ctx.is_secure);
        assert_eq!(ctx.client_ip, IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)));
        let _ = Ipv6Addr::LOCALHOST;
    }

    #[test]
    fn validate_host_header_rejects_bare_localhost_when_public_origin_configured() {
        let origin = NormalizedOrigin::parse("https://unleash.example.com", false).expect("origin");
        let bound: SocketAddr = "127.0.0.1:7432".parse().expect("bound");

        let check = |host_val: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(HOST, HeaderValue::from_static(host_val));
            validate_host_header(&h, Some(&origin), bound)
        };

        assert!(check("unleash.example.com").is_ok());
        assert!(check("unleash.example.com:443").is_ok());
        assert!(check("127.0.0.1:7432").is_ok());
        assert!(check("localhost").is_err());
        assert!(check("localhost:7432").is_err());
        assert!(check("127.0.0.1").is_err());
        assert!(check("[::1]:7432").is_err());
    }

    #[test]
    fn auth_rate_limiter_preserves_active_lockout_under_random_account_flood() {
        let limiter = AuthRateLimiter::new(3, 60);
        let attacker_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));
        let other_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2));

        // Verrouiller le compte cible `password:admin`.
        assert!(
            limiter
                .record_failure(attacker_ip, "password:admin")
                .is_none()
        );
        assert!(
            limiter
                .record_failure(attacker_ip, "password:admin")
                .is_none()
        );
        assert!(
            limiter
                .record_failure(attacker_ip, "password:admin")
                .is_some()
        );
        assert!(limiter.check(other_ip, "password:admin").is_err());

        // Inonder plus de MAX_RATE_LIMIT_ENTRIES comptes aléatoires (1 échec chacun, non verrouillés).
        for idx in 0..(MAX_RATE_LIMIT_ENTRIES + 512) {
            let fake_acct = format!("password:random-flood-{idx}");
            let _ = limiter.record_failure(other_ip, &fake_acct);
        }

        // Le verrouillage actif de `password:admin` ne doit PAS avoir été évincé.
        assert!(
            limiter.check(other_ip, "password:admin").is_err(),
            "le verrouillage actif ne doit jamais être évincé par un flood de noms aléatoires"
        );
    }

    #[test]
    fn ip_window_rate_limiter_isolates_per_ip_flood() {
        let limiter = IpWindowRateLimiter::new(3, Duration::from_secs(60));
        let ip_a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
        let ip_a_mapped = IpAddr::V6(Ipv4Addr::new(198, 51, 100, 10).to_ipv6_mapped());
        let ip_b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 20));

        assert!(limiter.check_and_record(ip_a).is_ok());
        assert!(limiter.check_and_record(ip_a).is_ok());
        assert!(limiter.check_and_record(ip_a_mapped).is_ok());
        assert!(limiter.check_and_record(ip_a).is_err());
        assert!(limiter.check_and_record(ip_b).is_ok());
    }

    #[test]
    fn rt_sec_05_extract_cookie_rejects_conflicting_duplicate_cookies() {
        let mut headers = HeaderMap::new();
        headers.append(
            http::header::COOKIE,
            HeaderValue::from_static(
                "__Host-unleash_session=attacker; __Host-unleash_session=victim",
            ),
        );
        assert_eq!(
            extract_cookie(&headers, "__Host-unleash_session"),
            None,
            "RT-SEC-05: cookies dupliqués conflictuels doivent être rejetés fail-closed"
        );

        let mut split_headers = HeaderMap::new();
        split_headers.append(
            http::header::COOKIE,
            HeaderValue::from_static("__Host-unleash_session=first"),
        );
        split_headers.append(
            http::header::COOKIE,
            HeaderValue::from_static("__Host-unleash_session=second"),
        );
        assert_eq!(
            extract_cookie(&split_headers, "__Host-unleash_session"),
            None,
            "RT-SEC-05: en-têtes Cookie multiples conflictuels doivent être rejetés"
        );

        let mut identical = HeaderMap::new();
        identical.append(
            http::header::COOKIE,
            HeaderValue::from_static("__Host-unleash_session=same; other=1"),
        );
        assert_eq!(
            extract_cookie(&identical, "__Host-unleash_session").as_deref(),
            Some("same")
        );
    }

    #[test]
    fn opus_188_oidc_tx_cookie_uses_host_prefix_and_root_path() {
        assert_eq!(SECURE_OIDC_TX_COOKIE_NAME, "__Host-unleash_oidc_tx");
        let set = format_oidc_tx_cookie("t1.abc.def", true, 300);
        assert!(
            set.starts_with("__Host-unleash_oidc_tx=t1.abc.def;"),
            "set={set}"
        );
        assert!(set.contains("HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=300"));
        assert!(!set.contains("Domain="));

        let clear = format_clear_oidc_tx_cookie(true);
        assert!(clear.starts_with("__Host-unleash_oidc_tx=;"));
        assert!(clear.contains("HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0"));
    }

    #[test]
    fn aud_p5_unleash_008_confined_proxy_rejects_arbitrary_https_origin() {
        let bound: SocketAddr = "127.0.0.1:7432".parse().expect("bound");
        let mut evil = HeaderMap::new();
        evil.insert(
            HOST,
            HeaderValue::from_static("ws-ai-guard.dev.k8s.home.arpa"),
        );
        evil.insert(
            ORIGIN,
            HeaderValue::from_static("https://evil-cross-site.example"),
        );
        assert!(
            validate_origin_and_fetch_site_for_mode(&evil, None, bound, true, true, true).is_err(),
            "AUD-P5-UNLEASH-008: arbitrary https:// Origin MUST be rejected in confined proxy mode"
        );

        let mut same = HeaderMap::new();
        same.insert(
            "x-forwarded-host",
            HeaderValue::from_static("ws-ai-guard.dev.k8s.home.arpa"),
        );
        same.insert(
            ORIGIN,
            HeaderValue::from_static("https://ws-ai-guard.dev.k8s.home.arpa"),
        );
        assert!(
            validate_origin_and_fetch_site_for_mode(&same, None, bound, true, true, true).is_ok(),
            "same-host proxy Origin MUST be accepted"
        );
    }
}

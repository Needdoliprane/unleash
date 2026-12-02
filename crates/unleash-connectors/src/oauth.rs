// SPDX-License-Identifier: Apache-2.0
//! Flux `OAuth` 2.0 `PKCE` `S256`, boucle locale `RFC 8252`, échange/rafraîchissement bornés
//! et validation cryptographique `OIDC` (`id_token` + `JWKS` + `ProviderPrincipalBinding`).

use core::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::header::CONTENT_TYPE;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED, ED25519, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents,
    UnparsedPublicKey,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use unleash_domain::TimestampMs;
use url::{Host, Url};
use zeroize::Zeroize;

use crate::http::{MAX_METADATA_RESPONSE_BYTES, RequestMode, build_client, execute_validated};
use crate::policy::{EndpointSecurityPolicy, HttpTimeouts, has_authority_at_sign};
use crate::types::{
    ClientProfile, ConnectorError, ConnectorProvider, ConnectorSecret, PrincipalSubjectType,
    ProviderPrincipalBinding,
};

/// Durée de validité par défaut d'une session d'autorisation loopback (`10 minutes`, `F013`).
pub const DEFAULT_AUTH_SESSION_TTL_MS: i64 = 600_000;

const STATIC_CALLBACK_HTML: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>OVPT Unleash</title></head><body><h1>Authorization complete</h1><p>You may close this window and return to Unleash.</p></body></html>";
const STATIC_ERROR_HTML: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>OVPT Unleash</title></head><body><h1>Authorization failed</h1><p>Authorization was denied or cancelled. You may close this window.</p></body></html>";
const MAX_OIDC_TOKEN_BYTES: usize = 65_536;
const DEFAULT_LOOPBACK_CONN_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Session `PKCE` à usage unique avec `state` et `nonce` anti-CSRF générés par `getrandom`.
pub struct PkceAuthorizationSession {
    provider: ConnectorProvider,
    code_verifier: ConnectorSecret,
    code_challenge: String,
    state: String,
    nonce: String,
    redirect_uri: Url,
    expires_at_ms: TimestampMs,
    consumed: bool,
    exchanged: bool,
}

impl PkceAuthorizationSession {
    /// Fournisseur ciblé par la session.
    #[must_use]
    pub const fn provider(&self) -> ConnectorProvider {
        self.provider
    }

    /// Référence protégée vers le `code_verifier`.
    #[must_use]
    pub const fn code_verifier(&self) -> &ConnectorSecret {
        &self.code_verifier
    }

    /// `code_challenge` `S256` (`BASE64URL_NOPAD(SHA-256(code_verifier))`).
    #[must_use]
    pub fn code_challenge(&self) -> &str {
        &self.code_challenge
    }

    /// Méthode `PKCE` imposée (`"S256"`).
    #[must_use]
    pub const fn code_challenge_method(&self) -> &'static str {
        "S256"
    }

    /// Jeton anti-CSRF `state`.
    #[must_use]
    pub fn state(&self) -> &str {
        &self.state
    }

    /// Valeur `nonce` `OIDC`.
    #[must_use]
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// URI de redirection loopback validée.
    #[must_use]
    pub const fn redirect_uri(&self) -> &Url {
        &self.redirect_uri
    }

    /// Horodatage UTC d'expiration en millisecondes.
    #[must_use]
    pub const fn expires_at_ms(&self) -> TimestampMs {
        self.expires_at_ms
    }

    /// Indique si le callback a déjà consommé cette session.
    #[must_use]
    pub const fn is_consumed(&self) -> bool {
        self.consumed
    }

    /// Indique si l'échange de jeton a déjà consommé cette session.
    #[must_use]
    pub const fn is_exchanged(&self) -> bool {
        self.exchanged
    }

    /// Efface cryptographiquement le vérificateur PKCE et les jetons anti-CSRF en mémoire.
    pub fn zeroize_secrets(&mut self) {
        self.code_verifier.zeroize();
        self.state.zeroize();
        self.nonce.zeroize();
    }
}

impl Zeroize for PkceAuthorizationSession {
    fn zeroize(&mut self) {
        self.zeroize_secrets();
    }
}

impl Drop for PkceAuthorizationSession {
    fn drop(&mut self) {
        self.zeroize_secrets();
    }
}

impl fmt::Debug for PkceAuthorizationSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PkceAuthorizationSession")
            .field("provider", &self.provider)
            .field("code_verifier", &self.code_verifier)
            .field("code_challenge", &self.code_challenge)
            .field("state", &"[REDACTED]")
            .field("nonce", &"[REDACTED]")
            .field("redirect_uri", &self.redirect_uri.as_str())
            .field("expires_at_ms", &self.expires_at_ms)
            .field("consumed", &self.consumed)
            .field("exchanged", &self.exchanged)
            .finish()
    }
}

/// Configuration `OAuth` 2.0 native (`RFC 8252`) pour échange et rafraîchissement.
#[derive(Clone)]
pub struct OAuthAuthorizationConfig {
    /// Fournisseur ciblé.
    pub provider: ConnectorProvider,
    /// Profil client (`OvptOfficial` ou `BringYourOwn`).
    pub client_profile: ClientProfile,
    /// Identifiant client public.
    pub client_id: String,
    /// Identifiant public additionnel éventuel (`Google Desktop` `public_client_credential`).
    pub public_client_credential: Option<ConnectorSecret>,
    /// URL d'autorisation.
    pub authorization_endpoint: String,
    /// URL d'échange/rafraîchissement de jetons.
    pub token_endpoint: String,
    /// URI de redirection loopback.
    pub redirect_uri: String,
    /// Scopes demandés.
    pub scopes: Vec<String>,
    /// Politique de sécurité réseau des endpoints.
    pub security_policy: EndpointSecurityPolicy,
    /// Délais bornés.
    pub timeouts: HttpTimeouts,
}

impl fmt::Debug for OAuthAuthorizationConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthAuthorizationConfig")
            .field("provider", &self.provider)
            .field("client_profile", &self.client_profile)
            .field("client_id", &self.client_id)
            .field("public_client_credential", &self.public_client_credential)
            .field("authorization_endpoint", &self.authorization_endpoint)
            .field("token_endpoint", &self.token_endpoint)
            .field("redirect_uri", &self.redirect_uri)
            .field("scopes", &self.scopes)
            .field("security_policy", &self.security_policy)
            .field("timeouts", &self.timeouts)
            .finish()
    }
}

/// Résout le profil client effectif avec repli explicite `OvptOfficial` -> `BringYourOwn`
/// lorsque le profil officiel signé est absent (`Q-08`, `T-F013-007`).
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si aucun `client_id` valide n'est disponible.
pub fn resolve_effective_client_profile(
    requested: &ClientProfile,
    official_client_id: Option<&str>,
    byo_client_id: Option<&str>,
    byo_profile_ref: &str,
) -> Result<(ClientProfile, String), ConnectorError> {
    match requested {
        ClientProfile::OvptOfficial => {
            if let Some(official) = official_client_id.map(str::trim).filter(|s| !s.is_empty()) {
                return Ok((ClientProfile::OvptOfficial, official.to_owned()));
            }
            let byo = byo_client_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ConnectorError::InvalidConfiguration {
                    reason: "profil officiel absent et aucun client_id bring_your_own configuré"
                        .to_owned(),
                })?;
            let profile_ref = if byo_profile_ref.trim().is_empty() {
                "bring_your_own_fallback".to_owned()
            } else {
                byo_profile_ref.to_owned()
            };
            Ok((ClientProfile::BringYourOwn { profile_ref }, byo.to_owned()))
        }
        ClientProfile::BringYourOwn { profile_ref } => {
            if profile_ref.trim().is_empty() {
                return Err(ConnectorError::InvalidConfiguration {
                    reason: "profile_ref bring_your_own ne peut pas être vide".to_owned(),
                });
            }
            let byo = byo_client_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ConnectorError::InvalidConfiguration {
                    reason: "client_id bring_your_own obligatoire".to_owned(),
                })?;
            Ok((requested.clone(), byo.to_owned()))
        }
    }
}

/// Code d'autorisation `OAuth` protégé en mémoire.
#[derive(Clone)]
pub struct OAuthAuthorizationCode(ConnectorSecret);

impl OAuthAuthorizationCode {
    /// Encapsule un code d'autorisation `OAuth`.
    #[must_use]
    pub fn new(code: impl Into<String>) -> Self {
        Self(ConnectorSecret::new(code))
    }

    /// Expose le code d'autorisation au seul échange réseau.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

impl fmt::Debug for OAuthAuthorizationCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthAuthorizationCode([REDACTED])")
    }
}

impl fmt::Display for OAuthAuthorizationCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Jeu de jetons retourné par l'endpoint `OAuth` avec masquage strict de tous les secrets.
#[derive(Clone)]
pub struct OAuthTokenSet {
    /// Jeton d'accès `Bearer` en mémoire.
    pub access_token: ConnectorSecret,
    /// Jeton de rafraîchissement éventuel.
    pub refresh_token: Option<ConnectorSecret>,
    /// Jeton d'identité `OIDC` éventuel.
    pub id_token: Option<ConnectorSecret>,
    /// Type de jeton (`Bearer`).
    pub token_type: String,
    /// Durée de vie déclarée en secondes.
    pub expires_in_secs: Option<u64>,
    /// Scopes retournés.
    pub scope: Option<String>,
}

impl fmt::Debug for OAuthTokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokenSet")
            .field("access_token", &self.access_token)
            .field("refresh_token", &self.refresh_token)
            .field("id_token", &self.id_token)
            .field("token_type", &self.token_type)
            .field("expires_in_secs", &self.expires_in_secs)
            .field("scope", &self.scope)
            .finish()
    }
}

/// Adresse littérale loopback admise par `RFC 8252` §7.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackHost {
    /// IPv4 `127.0.0.1`.
    Ipv4Localhost,
    /// IPv6 `[::1]`.
    Ipv6Localhost,
}

/// Écouteur loopback éphémère à usage unique pour la réception du callback `OAuth`.
#[derive(Debug)]
pub struct LoopbackCallbackListener {
    listener: TcpListener,
    port: u16,
    base_origin: String,
    expected_path: String,
    redirect_uri: String,
    conn_read_timeout: Duration,
}

fn validate_callback_path(path: &str) -> Result<(), ConnectorError> {
    let lower = path.to_ascii_lowercase();
    if !path.starts_with('/')
        || path.trim() != path
        || path.contains('?')
        || path.contains('#')
        || path.contains('\\')
        || path.contains('%')
        || path.contains("..")
        || path == "/."
        || path.contains("/./")
        || path.ends_with("/.")
        || lower.contains("%2e")
        || path.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "chemin de callback loopback invalide".to_owned(),
        });
    }
    Ok(())
}

impl LoopbackCallbackListener {
    /// Lie un port éphémère sur l'adresse loopback littérale demandée.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::TransportUnavailable`]
    /// si le chemin est invalide ou si l'écoute TCP échoue.
    pub async fn bind(host: LoopbackHost, path: &str) -> Result<Self, ConnectorError> {
        validate_callback_path(path)?;
        let bind_addr = match host {
            LoopbackHost::Ipv4Localhost => "127.0.0.1:0",
            LoopbackHost::Ipv6Localhost => "[::1]:0",
        };
        let listener = TcpListener::bind(bind_addr).await.map_err(|err| {
            ConnectorError::TransportUnavailable {
                reason: format!("impossible de lier l'écouteur loopback : {err}"),
            }
        })?;
        let port = listener
            .local_addr()
            .map_err(|err| ConnectorError::TransportUnavailable {
                reason: format!("adresse locale loopback indisponible : {err}"),
            })?
            .port();
        let host_str = match host {
            LoopbackHost::Ipv4Localhost => "127.0.0.1",
            LoopbackHost::Ipv6Localhost => "[::1]",
        };
        let base_origin = format!("http://{host_str}:{port}");
        let redirect_uri = format!("{base_origin}{path}");
        let _ = validate_loopback_redirect_uri(&redirect_uri)?;
        Ok(Self {
            listener,
            port,
            base_origin,
            expected_path: path.to_owned(),
            redirect_uri,
            conn_read_timeout: DEFAULT_LOOPBACK_CONN_READ_TIMEOUT,
        })
    }

    #[cfg(test)]
    const fn with_connection_read_timeout_for_test(mut self, timeout: Duration) -> Self {
        self.conn_read_timeout = timeout;
        self
    }

    /// Retourne le port TCP éphémère effectivement lié (`> 0`).
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Retourne l'URI de redirection construite sur le port éphémère lié.
    #[must_use]
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Attend une requête HTTP callback unique sur `expected_path` sous une échéance globale unique
    /// (`timeout`), en ignorant les requêtes parasites (`/favicon.ico`) avec `404 Not Found`.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::Unauthorized`] ou [`ConnectorError::TransportUnavailable`] si le
    /// délai global expire avant réception d'un callback conforme.
    ///
    /// # Sûreté à l'annulation
    /// Opération purement locale sur socket loopback éphémère ; l'annulation ferme l'écouteur
    /// sans laisser d'effet externe ni de tâche orpheline.
    pub async fn await_callback(self, timeout: Duration) -> Result<String, ConnectorError> {
        self.await_callback_inner(None, timeout).await
    }

    /// Attend le callback `OAuth` en ignorant les requêtes parasites (`404`) ainsi que les
    /// requêtes dont le paramètre `state` ne correspond pas à `expected_state` (`400 Bad Request`
    /// sans consommer la session légitime, dans la limite de `32` tentatives invalides).
    ///
    /// # Errors
    /// Retourne [`ConnectorError::Unauthorized`] ou [`ConnectorError::TransportUnavailable`] si le
    /// délai expire ou si le plafond de tentatives invalides est atteint.
    ///
    /// # Sûreté à l'annulation
    /// Ferme immédiatement l'écouteur TCP loopback à la chute du future sans fuite de socket.
    pub async fn await_verified_callback(
        self,
        expected_state: &str,
        timeout: Duration,
    ) -> Result<String, ConnectorError> {
        self.await_callback_inner(Some(expected_state), timeout)
            .await
    }

    async fn await_callback_inner(
        self,
        expected_state: Option<&str>,
        timeout: Duration,
    ) -> Result<String, ConnectorError> {
        const MAX_INVALID_STATE_ATTEMPTS: usize = 32;
        let bounded = timeout.clamp(Duration::from_millis(1), Duration::from_secs(86_400));
        let deadline = tokio::time::Instant::now() + bounded;
        let query_prefix = format!("{}?", self.expected_path);
        let mut invalid_attempts = 0_usize;

        loop {
            let (mut stream, _) = tokio::time::timeout_at(deadline, self.listener.accept())
                .await
                .map_err(|_| ConnectorError::Unauthorized {
                    reason: "délai expiré en attente du callback OAuth loopback".to_owned(),
                })?
                .map_err(|err| ConnectorError::TransportUnavailable {
                    reason: format!("échec d'acceptation loopback : {err}"),
                })?;

            let conn_deadline = deadline.min(tokio::time::Instant::now() + self.conn_read_timeout);
            let Some(request_line) =
                read_request_line_until(&mut stream, conn_deadline, deadline).await?
            else {
                continue;
            };
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or_default();
            let target = parts.next().unwrap_or_default();

            let path_matches = target == self.expected_path || target.starts_with(&query_prefix);
            if method != "GET" || !path_matches {
                let _ = tokio::time::timeout_at(
                    conn_deadline,
                    stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    ),
                )
                .await;
                let _ = stream.shutdown().await;
                continue;
            }

            let callback_url = format!("{}{target}", self.base_origin);
            if let Some(expected) = expected_state
                && !callback_state_matches(&callback_url, expected)
            {
                send_loopback_html(
                    &mut stream,
                    conn_deadline,
                    "400 Bad Request",
                    STATIC_ERROR_HTML,
                )
                .await;
                invalid_attempts = invalid_attempts.saturating_add(1);
                if invalid_attempts >= MAX_INVALID_STATE_ATTEMPTS {
                    return Err(ConnectorError::Unauthorized {
                        reason: "trop de requêtes callback OAuth avec state invalide".to_owned(),
                    });
                }
                continue;
            }

            let has_oauth_error = Url::parse(&callback_url)
                .ok()
                .is_some_and(|parsed| parsed.query_pairs().any(|(k, _)| k == "error"));

            let (status_line, body) = if has_oauth_error {
                ("400 Bad Request", STATIC_ERROR_HTML)
            } else {
                ("200 OK", STATIC_CALLBACK_HTML)
            };

            send_loopback_html(&mut stream, conn_deadline, status_line, body).await;
            return Ok(callback_url);
        }
    }
}

async fn send_loopback_html(
    stream: &mut tokio::net::TcpStream,
    deadline: tokio::time::Instant,
    status_line: &str,
    body: &str,
) {
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = tokio::time::timeout_at(deadline, stream.write_all(response.as_bytes())).await;
    let _ = stream.shutdown().await;
}

fn callback_state_matches(callback_url: &str, expected_state: &str) -> bool {
    let Ok(parsed) = Url::parse(callback_url) else {
        return false;
    };
    let mut matched: Option<String> = None;
    for (k, v) in parsed.query_pairs() {
        if k == "state" {
            if matched.is_some() {
                return false;
            }
            matched = Some(v.into_owned());
        }
    }
    matched.is_some_and(|observed| ct_eq_str(&observed, expected_state))
}

async fn read_request_line_until(
    stream: &mut tokio::net::TcpStream,
    conn_deadline: tokio::time::Instant,
    global_deadline: tokio::time::Instant,
) -> Result<Option<String>, ConnectorError> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 2048];
    let header_end = loop {
        let Ok(inner) = tokio::time::timeout_at(conn_deadline, stream.read(&mut chunk)).await
        else {
            if tokio::time::Instant::now() >= global_deadline {
                return Err(ConnectorError::Unauthorized {
                    reason: "délai global dépassé pendant la lecture du callback loopback"
                        .to_owned(),
                });
            }
            let _ = stream.shutdown().await;
            return Ok(None);
        };
        let n = inner.map_err(|err| ConnectorError::TransportUnavailable {
            reason: format!("lecture callback loopback impossible : {err}"),
        })?;
        if n == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
        if buffer.len() > 16_384 {
            let _ = tokio::time::timeout_at(
                conn_deadline,
                stream.write_all(
                    b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                ),
            )
            .await;
            let _ = stream.shutdown().await;
            return Ok(None);
        }
    };
    let head = String::from_utf8_lossy(buffer.get(..header_end).unwrap_or(&[]));
    Ok(head.lines().next().map(str::to_owned))
}

fn has_raw_path_traversal(raw: &str) -> bool {
    let Some((_, rest)) = raw.split_once("://") else {
        return true;
    };
    let before_query = rest.split(['?', '#']).next().unwrap_or(rest);
    let raw_path = before_query
        .find('/')
        .and_then(|idx| before_query.get(idx..))
        .unwrap_or("/");
    let lower = raw_path.to_ascii_lowercase();
    raw_path.contains("..")
        || raw_path.contains('\\')
        || raw_path == "/."
        || raw_path.contains("/./")
        || raw_path.ends_with("/.")
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
}

/// Valide strictement une URI de redirection loopback `RFC 8252` (`127.0.0.1` ou `[::1]`).
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si l'URI n'est pas `http://127.0.0.1:<port>/...`
/// ou `http://[::1]:<port>/...`, ou si elle contient identifiants, traversées ou fragment.
pub fn validate_loopback_redirect_uri(raw: &str) -> Result<Url, ConnectorError> {
    if has_authority_at_sign(raw) {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "caractère '@' interdit dans l'autorité de redirect_uri".to_owned(),
        });
    }
    if has_raw_path_traversal(raw) {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "traversée ou encodage de chemin interdit dans redirect_uri".to_owned(),
        });
    }
    let url = Url::parse(raw).map_err(|_| ConnectorError::InvalidConfiguration {
        reason: "URI de redirection OAuth invalide".to_owned(),
    })?;
    if url.scheme() != "http" {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "RFC 8252 exige le schéma http:// sur boucle locale littérale".to_owned(),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "les identifiants dans redirect_uri sont interdits".to_owned(),
        });
    }
    if url.fragment().is_some() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "les fragments dans redirect_uri sont interdits".to_owned(),
        });
    }
    let Some(port) = url.port() else {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "un port explicite est requis pour redirect_uri loopback".to_owned(),
        });
    };
    if port == 0 {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "le port 0 est invalide pour redirect_uri".to_owned(),
        });
    }
    match url.host() {
        Some(Host::Ipv4(ip)) if ip == Ipv4Addr::LOCALHOST => {}
        Some(Host::Ipv6(ip)) if ip == Ipv6Addr::LOCALHOST => {}
        _ => {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "redirect_uri doit utiliser l'IP littérale 127.0.0.1 ou [::1]".to_owned(),
            });
        }
    }
    let path = url.path();
    if path.contains("..") || path.chars().any(char::is_control) {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "chemin de redirect_uri invalide".to_owned(),
        });
    }
    Ok(url)
}

fn random_base64url(byte_len: usize) -> Result<String, ConnectorError> {
    let mut bytes = vec![0_u8; byte_len];
    getrandom::fill(&mut bytes).map_err(|_| ConnectorError::InvalidConfiguration {
        reason: "source d'entropie OS getrandom indisponible".to_owned(),
    })?;
    let encoded = URL_SAFE_NO_PAD.encode(&bytes);
    bytes.zeroize();
    Ok(encoded)
}

/// Génère une session `PKCE` `S256` et un `state`/`nonce` aléatoires via l'entropie OS `getrandom`
/// avec la durée de validité par défaut (`DEFAULT_AUTH_SESSION_TTL_MS`).
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si `redirect_uri` est invalide ou si
/// la source d'entropie OS échoue.
pub fn generate_pkce_session(
    provider: ConnectorProvider,
    redirect_uri: &str,
    now_ms: TimestampMs,
) -> Result<PkceAuthorizationSession, ConnectorError> {
    generate_pkce_session_with_ttl(provider, redirect_uri, now_ms, DEFAULT_AUTH_SESSION_TTL_MS)
}

/// Génère une session `PKCE` `S256` avec un délai d'expiration explicite `ttl_ms` borné dans
/// `1..=DEFAULT_AUTH_SESSION_TTL_MS`.
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si `redirect_uri` ou `ttl_ms` est invalide,
/// ou si la source d'entropie OS échoue.
pub fn generate_pkce_session_with_ttl(
    provider: ConnectorProvider,
    redirect_uri: &str,
    now_ms: TimestampMs,
    ttl_ms: i64,
) -> Result<PkceAuthorizationSession, ConnectorError> {
    if ttl_ms <= 0 || ttl_ms > DEFAULT_AUTH_SESSION_TTL_MS {
        return Err(ConnectorError::InvalidConfiguration {
            reason: format!(
                "ttl_ms OAuth ({ttl_ms}) hors bornes 1..={DEFAULT_AUTH_SESSION_TTL_MS}"
            ),
        });
    }
    let parsed_redirect = validate_loopback_redirect_uri(redirect_uri)?;
    // 48 octets -> exactement 64 caractères base64url sans padding (RFC 7636 / specs/connectors.md).
    let mut verifier_raw = random_base64url(48)?;
    let challenge_bytes: [u8; 32] = Sha256::digest(verifier_raw.as_bytes()).into();
    let code_challenge = URL_SAFE_NO_PAD.encode(challenge_bytes);
    let code_verifier = ConnectorSecret::new(verifier_raw.as_str());
    verifier_raw.zeroize();

    let state = random_base64url(32)?;
    let nonce = random_base64url(32)?;
    let expires_at_ms = TimestampMs::new(now_ms.as_i64().saturating_add(ttl_ms));

    Ok(PkceAuthorizationSession {
        provider,
        code_verifier,
        code_challenge,
        state,
        nonce,
        redirect_uri: parsed_redirect,
        expires_at_ms,
        consumed: false,
        exchanged: false,
    })
}

/// Construit l'URL d'autorisation `OAuth` 2.0 `PKCE` `S256` sans jamais exposer `code_verifier`.
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si la configuration ou les endpoints sont invalides.
pub fn build_authorization_url(
    config: &OAuthAuthorizationConfig,
    session: &PkceAuthorizationSession,
) -> Result<Url, ConnectorError> {
    if config.provider != session.provider {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "fournisseur OAuth incohérent entre configuration et session PKCE".to_owned(),
        });
    }
    if config.client_id.trim().is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "client_id OAuth obligatoire".to_owned(),
        });
    }
    if config.scopes.is_empty() || config.scopes.iter().any(|s| s.trim().is_empty()) {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "au moins un scope OAuth non vide est requis".to_owned(),
        });
    }
    let redirect = validate_loopback_redirect_uri(&config.redirect_uri)?;
    if redirect.as_str() != session.redirect_uri.as_str() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "redirect_uri différent de celui de la session PKCE".to_owned(),
        });
    }

    let mut auth_url = config
        .security_policy
        .validate_url(&config.authorization_endpoint)?;
    let scope_str = config.scopes.join(" ");
    {
        let mut pairs = auth_url.query_pairs_mut();
        pairs
            .append_pair("response_type", "code")
            .append_pair("client_id", &config.client_id)
            .append_pair("redirect_uri", redirect.as_str())
            .append_pair("scope", &scope_str)
            .append_pair("state", &session.state)
            .append_pair("nonce", &session.nonce)
            .append_pair("code_challenge", &session.code_challenge)
            .append_pair("code_challenge_method", session.code_challenge_method());
        if config.provider == ConnectorProvider::GoogleDrive {
            pairs.append_pair("access_type", "offline");
        }
    }

    Ok(auth_url)
}

/// Extrait le paramètre `error` éventuel d'une URL de callback OAuth sous forme de code normalisé
/// ASCII sans révéler de description arbitraire du fournisseur.
#[must_use]
pub fn oauth_error_from_callback_url(callback_url: &str) -> Option<String> {
    let parsed = Url::parse(callback_url).ok()?;
    let raw = parsed
        .query_pairs()
        .find_map(|(k, v)| (k == "error").then(|| v.into_owned()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Some("oauth_callback_error".to_owned());
    }
    Some(trimmed.to_ascii_lowercase())
}

fn ct_eq_str(left: &str, right: &str) -> bool {
    let a = left.as_bytes();
    let b = right.as_bytes();
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// Vérifie le callback `OAuth` (expiration unifiée `>=`, non-rejeu, concordance de `redirect_uri`,
/// rejet des paramètres dupliqués, erreur `OAuth`, `state` anti-CSRF en temps constant, `code`).
///
/// # Errors
/// Retourne [`ConnectorError::Unauthorized`] ou [`ConnectorError::InvalidConfiguration`] en cas de rejet.
pub fn verify_oauth_callback(
    session: &mut PkceAuthorizationSession,
    callback_url: &str,
    now_ms: TimestampMs,
) -> Result<OAuthAuthorizationCode, ConnectorError> {
    if session.consumed {
        return Err(ConnectorError::Unauthorized {
            reason: "session OAuth déjà consommée (rejeu refusé)".to_owned(),
        });
    }
    if now_ms.as_i64() >= session.expires_at_ms.as_i64() {
        return Err(ConnectorError::Unauthorized {
            reason: "tentative OAuth expirée".to_owned(),
        });
    }

    let parsed = validate_loopback_redirect_uri(callback_url)?;
    if parsed.scheme() != session.redirect_uri.scheme()
        || parsed.host() != session.redirect_uri.host()
        || parsed.port() != session.redirect_uri.port()
        || parsed.path() != session.redirect_uri.path()
    {
        return Err(ConnectorError::Unauthorized {
            reason: "URI de retour OAuth hors redirect_uri attendu".to_owned(),
        });
    }

    let mut state: Option<String> = None;
    let mut code: Option<String> = None;
    let mut oauth_error: Option<String> = None;

    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "state" => {
                if state.is_some() {
                    return Err(ConnectorError::Unauthorized {
                        reason: "paramètre OAuth 'state' dupliqué dans le callback".to_owned(),
                    });
                }
                state = Some(value.into_owned());
            }
            "code" => {
                if code.is_some() {
                    return Err(ConnectorError::Unauthorized {
                        reason: "paramètre OAuth 'code' dupliqué dans le callback".to_owned(),
                    });
                }
                code = Some(value.into_owned());
            }
            "error" => {
                if oauth_error.is_some() {
                    return Err(ConnectorError::Unauthorized {
                        reason: "paramètre OAuth 'error' dupliqué dans le callback".to_owned(),
                    });
                }
                oauth_error = Some(value.into_owned());
            }
            _ => {}
        }
    }

    let Some(observed_state) = state else {
        return Err(ConnectorError::Unauthorized {
            reason: "paramètre anti-CSRF state absent du callback".to_owned(),
        });
    };
    if !ct_eq_str(&observed_state, &session.state) {
        return Err(ConnectorError::Unauthorized {
            reason: "paramètre anti-CSRF state divergent".to_owned(),
        });
    }

    if let Some(err_code) = oauth_error {
        session.consumed = true;
        return Err(ConnectorError::Unauthorized {
            reason: format!("autorisation OAuth refusée par le fournisseur ({err_code})"),
        });
    }

    let Some(auth_code) =
        code.filter(|val| !val.trim().is_empty() && !val.chars().any(char::is_control))
    else {
        return Err(ConnectorError::Unauthorized {
            reason: "code d'autorisation absent ou invalide dans le callback".to_owned(),
        });
    };

    session.consumed = true;
    Ok(OAuthAuthorizationCode::new(auth_code))
}

#[derive(Deserialize)]
struct RawOAuthTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

impl Zeroize for RawOAuthTokenResponse {
    fn zeroize(&mut self) {
        self.access_token.zeroize();
        if let Some(tok) = &mut self.refresh_token {
            tok.zeroize();
        }
        if let Some(tok) = &mut self.id_token {
            tok.zeroize();
        }
        self.token_type.zeroize();
        if let Some(scope) = &mut self.scope {
            scope.zeroize();
        }
    }
}

impl Drop for RawOAuthTokenResponse {
    fn drop(&mut self) {
        self.zeroize();
    }
}

/// Échange le code d'autorisation contre un jeu de jetons sur `token_endpoint` (sans redirection),
/// en vérifiant l'expiration de la session `PKCE` et son unicité d'échange.
///
/// # Errors
/// Retourne [`ConnectorError`] selon la classification `OAuth`/HTTP.
///
/// # Sûreté à l'annulation
/// Un seul `POST` au point d'accès token sans retry automatique ; en cas d'annulation, la session
/// reste marquée échangée pour éviter tout rejeu implicite du code d'autorisation.
pub async fn exchange_authorization_code(
    config: &OAuthAuthorizationConfig,
    session: &mut PkceAuthorizationSession,
    code: &OAuthAuthorizationCode,
    now_ms: TimestampMs,
) -> Result<OAuthTokenSet, ConnectorError> {
    if config.client_id.trim().is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "client_id OAuth obligatoire".to_owned(),
        });
    }
    if !session.consumed {
        return Err(ConnectorError::Unauthorized {
            reason: "session PKCE non validée par verify_oauth_callback".to_owned(),
        });
    }
    if session.exchanged {
        return Err(ConnectorError::Unauthorized {
            reason: "session PKCE déjà échangée (rejeu d'échange refusé)".to_owned(),
        });
    }
    if now_ms.as_i64() >= session.expires_at_ms.as_i64() {
        return Err(ConnectorError::Unauthorized {
            reason: "session PKCE expirée avant l'échange de code".to_owned(),
        });
    }

    let token_url = config
        .security_policy
        .validate_url(&config.token_endpoint)?;
    let redirect = validate_loopback_redirect_uri(&config.redirect_uri)?;
    session.exchanged = true;

    let mut form_body = {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        serializer
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", code.expose_secret())
            .append_pair("redirect_uri", redirect.as_str())
            .append_pair("client_id", &config.client_id)
            .append_pair("code_verifier", session.code_verifier().expose_secret());
        if let Some(cred) = &config.public_client_credential {
            serializer.append_pair("client_secret", cred.expose_secret());
        }
        serializer.finish()
    };

    post_token_form(config, token_url, &mut form_body, now_ms).await
}

/// Rafraîchit un jeton d'accès à l'aide d'un `refresh_token` sans redirection ni retry caché.
///
/// # Errors
/// Retourne [`ConnectorError`] selon la classification `OAuth`/HTTP.
///
/// # Sûreté à l'annulation
/// Envoie au plus une requête `POST` ; sans persistance locale, l'ancien `refresh_token` demeure
/// inchangé jusqu'à remplacement atomique par l'appelant dans le coffre OS.
pub async fn refresh_access_token(
    config: &OAuthAuthorizationConfig,
    refresh_token: &ConnectorSecret,
    scope_override: Option<&str>,
    now_ms: TimestampMs,
) -> Result<OAuthTokenSet, ConnectorError> {
    if config.client_id.trim().is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "client_id OAuth obligatoire".to_owned(),
        });
    }
    if refresh_token.is_empty() {
        return Err(ConnectorError::Unauthorized {
            reason: "refresh_token absent ou vide".to_owned(),
        });
    }
    let token_url = config
        .security_policy
        .validate_url(&config.token_endpoint)?;

    let mut form_body = {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        serializer
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", refresh_token.expose_secret())
            .append_pair("client_id", &config.client_id);
        if let Some(cred) = &config.public_client_credential {
            serializer.append_pair("client_secret", cred.expose_secret());
        }
        if let Some(scope) = scope_override.filter(|val| !val.trim().is_empty()) {
            serializer.append_pair("scope", scope);
        }
        serializer.finish()
    };

    post_token_form(config, token_url, &mut form_body, now_ms).await
}

async fn post_token_form(
    config: &OAuthAuthorizationConfig,
    token_url: Url,
    form_body: &mut String,
    now_ms: TimestampMs,
) -> Result<OAuthTokenSet, ConnectorError> {
    let client = build_client(config.security_policy, config.timeouts)?;
    let built = client
        .post(token_url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form_body.as_bytes().to_vec())
        .build();
    form_body.zeroize();

    let request = built.map_err(|_| ConnectorError::InvalidConfiguration {
        reason: "impossible de construire la requête token OAuth".to_owned(),
    })?;

    let (mut response_bytes, _, _) = execute_validated(
        &client,
        request,
        RequestMode::Read {
            allow_cursor_400: false,
        },
        config.provider,
        "oauth_token",
        None,
        MAX_METADATA_RESPONSE_BYTES,
        now_ms,
    )
    .await
    .map_err(|err| match err {
        ConnectorError::ContractViolation { reason } if !reason.contains("redirection") => {
            ConnectorError::Unauthorized {
                reason: format!("échange OAuth rejeté : {reason}"),
            }
        }
        other => other,
    })?;

    let parsed = serde_json::from_slice::<RawOAuthTokenResponse>(&response_bytes);
    response_bytes.zeroize();
    let mut raw = parsed.map_err(|_| ConnectorError::ContractViolation {
        reason: "réponse token OAuth JSON invalide".to_owned(),
    })?;

    if raw.access_token.trim().is_empty() {
        return Err(ConnectorError::ContractViolation {
            reason: "réponse OAuth sans access_token".to_owned(),
        });
    }

    let access_token = ConnectorSecret::new(std::mem::take(&mut raw.access_token));
    let refresh_token = raw
        .refresh_token
        .take()
        .filter(|val| !val.trim().is_empty())
        .map(ConnectorSecret::new);
    let id_token = raw
        .id_token
        .take()
        .filter(|val| !val.trim().is_empty())
        .map(ConnectorSecret::new);
    let token_type = if raw.token_type.as_deref().is_some_and(|t| !t.is_empty()) {
        std::mem::take(&mut raw.token_type).unwrap_or_else(|| "Bearer".to_owned())
    } else {
        "Bearer".to_owned()
    };
    let expires_in_secs = raw.expires_in;
    let scope = raw.scope.take();

    Ok(OAuthTokenSet {
        access_token,
        refresh_token,
        id_token,
        token_type,
        expires_in_secs,
        scope,
    })
}

/// Clé publique `JWK` prise en charge pour la validation cryptographique d'un `id_token` `OIDC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OidcPublicKey {
    /// Clé RSA `RS256` (`n` et `e` bruts big-endian).
    Rsa {
        /// Identifiant de clé (`kid`).
        kid: String,
        /// Module RSA brut.
        n: Vec<u8>,
        /// Exposant public RSA brut.
        e: Vec<u8>,
    },
    /// Clé elliptique P-256 `ES256` (`x` et `y` 32 octets chacun).
    EcP256 {
        /// Identifiant de clé (`kid`).
        kid: String,
        /// Coordonnée X (32 octets).
        x: Vec<u8>,
        /// Coordonnée Y (32 octets).
        y: Vec<u8>,
    },
    /// Clé `Ed25519` `EdDSA` (`x` 32 octets).
    Ed25519 {
        /// Identifiant de clé (`kid`).
        kid: String,
        /// Clé publique brute (32 octets).
        x: Vec<u8>,
    },
}

/// Ensemble de clés `JWKS` locales validées pour la vérification de signature `OIDC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcJwkSet {
    keys: Vec<OidcPublicKey>,
}

#[derive(Deserialize)]
struct RawJwksDocument {
    keys: Vec<RawJwkEntry>,
}

#[derive(Deserialize)]
struct RawJwkEntry {
    kty: String,
    kid: Option<String>,
    n: Option<String>,
    e: Option<String>,
    crv: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

impl OidcJwkSet {
    /// Construit un ensemble `JWKS` à partir de clés déjà typées.
    #[must_use]
    pub const fn from_keys(keys: Vec<OidcPublicKey>) -> Self {
        Self { keys }
    }

    /// Analyse un document JSON `JWKS` (`{ "keys": [...] }`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError::ContractViolation`] si le JSON ou les coordonnées `base64url`
    /// sont invalides ou qu'aucune clé supportée n'est présente.
    pub fn from_jwks_json(json_str: &str) -> Result<Self, ConnectorError> {
        let doc: RawJwksDocument =
            serde_json::from_str(json_str).map_err(|_| ConnectorError::ContractViolation {
                reason: "document JWKS JSON invalide".to_owned(),
            })?;
        let mut keys = Vec::new();
        for entry in doc.keys {
            let Some(kid) = entry.kid.filter(|k| !k.trim().is_empty()) else {
                continue;
            };
            match entry.kty.as_str() {
                "RSA" => {
                    if let (Some(n_b64), Some(e_b64)) = (entry.n, entry.e) {
                        let n = URL_SAFE_NO_PAD.decode(n_b64).map_err(|_| {
                            ConnectorError::ContractViolation {
                                reason: "paramètre JWK RSA 'n' invalide".to_owned(),
                            }
                        })?;
                        let e = URL_SAFE_NO_PAD.decode(e_b64).map_err(|_| {
                            ConnectorError::ContractViolation {
                                reason: "paramètre JWK RSA 'e' invalide".to_owned(),
                            }
                        })?;
                        keys.push(OidcPublicKey::Rsa { kid, n, e });
                    }
                }
                "EC" if entry.crv.as_deref() == Some("P-256") => {
                    if let (Some(x_b64), Some(y_b64)) = (entry.x, entry.y) {
                        let x = URL_SAFE_NO_PAD.decode(x_b64).map_err(|_| {
                            ConnectorError::ContractViolation {
                                reason: "paramètre JWK EC 'x' invalide".to_owned(),
                            }
                        })?;
                        let y = URL_SAFE_NO_PAD.decode(y_b64).map_err(|_| {
                            ConnectorError::ContractViolation {
                                reason: "paramètre JWK EC 'y' invalide".to_owned(),
                            }
                        })?;
                        keys.push(OidcPublicKey::EcP256 { kid, x, y });
                    }
                }
                "OKP" if entry.crv.as_deref() == Some("Ed25519") => {
                    if let Some(x_b64) = entry.x {
                        let x = URL_SAFE_NO_PAD.decode(x_b64).map_err(|_| {
                            ConnectorError::ContractViolation {
                                reason: "paramètre JWK OKP 'x' invalide".to_owned(),
                            }
                        })?;
                        keys.push(OidcPublicKey::Ed25519 { kid, x });
                    }
                }
                _ => {}
            }
        }
        if keys.is_empty() {
            return Err(ConnectorError::ContractViolation {
                reason: "aucune clé JWKS exploitable (RSA/P-256/Ed25519)".to_owned(),
            });
        }
        Ok(Self { keys })
    }
}

/// Paramètres de validation cryptographique et sémantique d'un `id_token` `OIDC` (`REQ-DOC-007`, `R6`).
#[derive(Debug, Clone)]
pub struct OidcValidationConfig {
    /// Fournisseur ciblé (`GoogleDrive` ou `OneDrive`).
    pub provider: ConnectorProvider,
    /// Client ID attendu dans `aud`.
    pub expected_audience: String,
    /// `nonce` attendu de la session `PKCE` (comparé en temps constant).
    pub expected_nonce: String,
    /// Émetteur explicite optionnel ; par défaut : Google (`accounts.google.com`) ou Microsoft
    /// multilocataire (`https://login.microsoftonline.com/{tid}/v2.0`).
    pub expected_issuer: Option<String>,
    /// Tolérance d'horloge maximale en secondes.
    pub clock_skew_secs: u64,
    /// Horodatage courant injecté en millisecondes UTC.
    pub now_ms: TimestampMs,
}

/// Résultat validé d'un `id_token` `OIDC`, incluant la liaison immuable [`ProviderPrincipalBinding`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedOidcIdentity {
    /// Liaison immuable prête à être vérifiée/persistée sous le `connector_account_id`.
    pub binding: ProviderPrincipalBinding,
    /// Sujet brut (`sub` Google ou `oid` Microsoft).
    pub subject: String,
    /// Identifiant de tenant éventuel (`tid` Microsoft).
    pub tenant_id: Option<String>,
    /// Émetteur vérifié (`iss`).
    pub issuer: String,
    /// Expiration du jeton en secondes Epoch UTC.
    pub expires_at_secs: u64,
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JwtAudience {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Deserialize)]
struct OidcClaims {
    iss: Option<String>,
    sub: Option<String>,
    aud: Option<JwtAudience>,
    azp: Option<String>,
    nonce: Option<String>,
    exp: Option<u64>,
    nbf: Option<u64>,
    tid: Option<String>,
    oid: Option<String>,
}

struct OidcValidationParams<'a> {
    provider: ConnectorProvider,
    expected_audience: &'a str,
    expected_nonce: Option<&'a str>,
    expected_issuer: Option<&'a str>,
    clock_skew_secs: u64,
    now_ms: TimestampMs,
}

/// Récupère et valide un ensemble de clés publiques `JWKS` auprès d'un endpoint `OIDC`.
///
/// # Errors
/// Retourne [`ConnectorError`] si l'URL viole la politique réseau, si l'appel échoue ou si
/// le JSON `JWKS` ne contient aucune clé supportée.
///
/// # Sûreté à l'annulation
/// Lecture HTTP `GET` idempotente sans effet externe.
pub async fn fetch_oidc_jwks(
    provider: ConnectorProvider,
    jwks_url: &str,
    security_policy: EndpointSecurityPolicy,
    timeouts: HttpTimeouts,
    now_ms: TimestampMs,
) -> Result<OidcJwkSet, ConnectorError> {
    if provider == ConnectorProvider::Notion {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "Notion n'expose pas de JWKS OIDC en V1".to_owned(),
        });
    }
    let validated = security_policy.validate_url(jwks_url)?;
    let client = build_client(security_policy, timeouts)?;
    let request =
        client
            .get(validated)
            .build()
            .map_err(|_| ConnectorError::InvalidConfiguration {
                reason: "impossible de construire la requête JWKS OIDC".to_owned(),
            })?;
    let (body, _, _) = execute_validated(
        &client,
        request,
        RequestMode::Read {
            allow_cursor_400: false,
        },
        provider,
        "oidc_jwks",
        None,
        MAX_METADATA_RESPONSE_BYTES,
        now_ms,
    )
    .await?;
    let body_str = std::str::from_utf8(&body).map_err(|_| ConnectorError::ContractViolation {
        reason: "réponse JWKS OIDC non UTF-8".to_owned(),
    })?;
    OidcJwkSet::from_jwks_json(body_str)
}

/// Découpe une chaîne de scopes séparés par espaces ou virgules en liste ordonnée et dédupliquée.
#[must_use]
pub fn parse_scope_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in raw.split(|ch: char| ch.is_ascii_whitespace() || ch == ',') {
        let trimmed = token.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Vérifie que les scopes observés couvrent intégralement les scopes requis par le mandat,
/// en appliquant uniquement les équivalences canoniques documentées par fournisseur (`FUN-006`/`SEC-004`).
///
/// # Errors
/// Retourne [`ConnectorError::ScopeDenied`] si aucun scope n'est observé ou si un scope requis manque.
pub fn check_required_scopes(
    provider: ConnectorProvider,
    required: &[String],
    granted: &[String],
) -> Result<Vec<String>, ConnectorError> {
    let mut normalized_granted = Vec::new();
    for item in granted {
        for part in parse_scope_list(item) {
            if !normalized_granted.iter().any(|existing| existing == &part) {
                normalized_granted.push(part);
            }
        }
    }
    if normalized_granted.is_empty() {
        return Err(ConnectorError::ScopeDenied {
            reason: format!("aucun scope accordé observé auprès de {provider}"),
        });
    }
    let non_empty_req: Vec<&str> = required
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty_req.is_empty() {
        return Err(ConnectorError::ScopeDenied {
            reason: format!("au moins un scope requis est nécessaire pour {provider}"),
        });
    }
    for req in non_empty_req {
        if !normalized_granted
            .iter()
            .any(|g| scope_covers(provider, g, req))
        {
            return Err(ConnectorError::ScopeDenied {
                reason: format!(
                    "scope requis '{req}' absent des permissions observées chez {provider}"
                ),
            });
        }
    }
    Ok(normalized_granted)
}

fn canonical_scope(provider: ConnectorProvider, scope: &str) -> String {
    let trimmed = scope.trim();
    match provider {
        ConnectorProvider::GoogleDrive => match trimmed {
            "https://www.googleapis.com/auth/drive.readonly" => "drive.readonly".to_owned(),
            "https://www.googleapis.com/auth/drive" => "drive".to_owned(),
            "https://www.googleapis.com/auth/drive.file" => "drive.file".to_owned(),
            "https://www.googleapis.com/auth/drive.metadata.readonly" => {
                "drive.metadata.readonly".to_owned()
            }
            other => other.to_owned(),
        },
        ConnectorProvider::OneDrive => {
            let suffix = trimmed
                .strip_prefix("https://graph.microsoft.com/")
                .unwrap_or(trimmed);
            suffix.to_ascii_lowercase()
        }
        ConnectorProvider::Notion => match trimmed {
            "read" => "read_content".to_owned(),
            "write" => "write_content".to_owned(),
            other => other.to_owned(),
        },
    }
}

fn scope_covers(provider: ConnectorProvider, granted: &str, required: &str) -> bool {
    let g = canonical_scope(provider, granted);
    let r = canonical_scope(provider, required);
    if g == r {
        return true;
    }
    match provider {
        ConnectorProvider::GoogleDrive => matches!(
            (g.as_str(), r.as_str()),
            (
                "drive",
                "drive.readonly" | "drive.metadata.readonly" | "drive.file"
            ) | ("drive.readonly", "drive.metadata.readonly")
        ),
        ConnectorProvider::OneDrive => matches!(
            (g.as_str(), r.as_str()),
            ("files.read.all" | "files.readwrite", "files.read")
                | (
                    "files.readwrite.all",
                    "files.read" | "files.read.all" | "files.readwrite"
                )
        ),
        ConnectorProvider::Notion => matches!(
            (g.as_str(), r.as_str()),
            (
                "update_content" | "insert_content" | "write_content",
                "read_content"
            )
        ),
    }
}

/// Valide la signature (`RS256`, `ES256`, `EdDSA` via `ring`) et tous les claims critiques
/// (`iss`, `sub`, `aud`, `nonce`, `exp`, `nbf`, `tid`/`oid` Microsoft) d'un `id_token` `OIDC`,
/// puis construit [`ProviderPrincipalBinding`] (`REQ-DOC-007`, `R6`).
///
/// # Errors
/// Retourne [`ConnectorError::Unauthorized`] si la signature, l'expiration, le `nonce`,
/// l'audience, l'émetteur ou les claims d'identité divergent ; [`ConnectorError::InvalidConfiguration`]
/// si le fournisseur n'est pas un fournisseur OIDC (`Notion`).
pub fn validate_oidc_id_token(
    id_token: &ConnectorSecret,
    jwks: &OidcJwkSet,
    config: &OidcValidationConfig,
) -> Result<ValidatedOidcIdentity, ConnectorError> {
    if config.expected_nonce.trim().is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "expected_audience et expected_nonce sont obligatoires".to_owned(),
        });
    }
    validate_oidc_id_token_impl(
        id_token,
        jwks,
        &OidcValidationParams {
            provider: config.provider,
            expected_audience: &config.expected_audience,
            expected_nonce: Some(&config.expected_nonce),
            expected_issuer: config.expected_issuer.as_deref(),
            clock_skew_secs: config.clock_skew_secs,
            now_ms: config.now_ms,
        },
    )
}

/// Valide cryptographiquement un `id_token` `OIDC` renvoyé lors d'un rafraîchissement de jeton (`R6`),
/// où le claim `nonce` peut être omis par le fournisseur.
///
/// # Errors
/// Retourne [`ConnectorError::Unauthorized`] si signature, `exp`, `nbf`, `aud`, `iss` ou claims
/// d'identité échouent, ou [`ConnectorError::InvalidConfiguration`] si la configuration est invalide.
pub fn validate_oidc_refresh_id_token(
    id_token: &ConnectorSecret,
    jwks: &OidcJwkSet,
    provider: ConnectorProvider,
    expected_audience: &str,
    expected_issuer: Option<&str>,
    clock_skew_secs: u64,
    now_ms: TimestampMs,
) -> Result<ValidatedOidcIdentity, ConnectorError> {
    validate_oidc_id_token_impl(
        id_token,
        jwks,
        &OidcValidationParams {
            provider,
            expected_audience,
            expected_nonce: None,
            expected_issuer,
            clock_skew_secs,
            now_ms,
        },
    )
}

fn validate_oidc_id_token_impl(
    id_token: &ConnectorSecret,
    jwks: &OidcJwkSet,
    params: &OidcValidationParams<'_>,
) -> Result<ValidatedOidcIdentity, ConnectorError> {
    if params.provider == ConnectorProvider::Notion {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "Notion n'utilise pas de jeton OIDC id_token en V1".to_owned(),
        });
    }
    if params.expected_audience.trim().is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "expected_audience et expected_nonce sont obligatoires".to_owned(),
        });
    }
    let raw = id_token.expose_secret();
    if raw.len() > MAX_OIDC_TOKEN_BYTES {
        return Err(ConnectorError::Unauthorized {
            reason: "id_token OIDC dépasse la taille maximale autorisée".to_owned(),
        });
    }

    let mut parts = raw.split('.');
    let (Some(header_b64), Some(claims_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ConnectorError::Unauthorized {
            reason: "format JWT id_token invalide (3 segments attendus)".to_owned(),
        });
    };

    let header_bytes =
        URL_SAFE_NO_PAD
            .decode(header_b64)
            .map_err(|_| ConnectorError::Unauthorized {
                reason: "en-tête JWT id_token illisible".to_owned(),
            })?;
    let header: JwtHeader =
        serde_json::from_slice(&header_bytes).map_err(|_| ConnectorError::Unauthorized {
            reason: "en-tête JSON id_token invalide".to_owned(),
        })?;

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| ConnectorError::Unauthorized {
            reason: "signature JWT base64url invalide".to_owned(),
        })?;
    let signed_input = format!("{header_b64}.{claims_b64}");

    verify_jwt_signature(
        &header.alg,
        header.kid.as_deref(),
        signed_input.as_bytes(),
        &sig_bytes,
        jwks,
    )?;

    let claims_bytes =
        URL_SAFE_NO_PAD
            .decode(claims_b64)
            .map_err(|_| ConnectorError::Unauthorized {
                reason: "claims JWT base64url invalides".to_owned(),
            })?;
    let claims: OidcClaims =
        serde_json::from_slice(&claims_bytes).map_err(|_| ConnectorError::Unauthorized {
            reason: "claims JSON id_token invalides".to_owned(),
        })?;

    validate_oidc_claims(claims, params)
}

fn verify_jwt_signature(
    alg: &str,
    kid: Option<&str>,
    signed_input: &[u8],
    sig_bytes: &[u8],
    jwks: &OidcJwkSet,
) -> Result<(), ConnectorError> {
    if alg.eq_ignore_ascii_case("none") {
        return Err(ConnectorError::Unauthorized {
            reason: "algorithme JWT 'none' strictement interdit".to_owned(),
        });
    }

    let candidates: Vec<&OidcPublicKey> = match kid {
        Some(expected_kid) => jwks
            .keys
            .iter()
            .filter(|key| jwk_kid(key) == expected_kid)
            .collect(),
        None if jwks.keys.len() == 1 => jwks.keys.iter().collect(),
        None => Vec::new(),
    };

    if candidates.is_empty() {
        return Err(ConnectorError::Unauthorized {
            reason: "aucune clé JWKS correspondante pour le kid du jeton".to_owned(),
        });
    }

    for key in candidates {
        let verified = match (alg, key) {
            ("RS256", OidcPublicKey::Rsa { n, e, .. }) => RsaPublicKeyComponents { n, e }
                .verify(&RSA_PKCS1_2048_8192_SHA256, signed_input, sig_bytes)
                .is_ok(),
            ("ES256", OidcPublicKey::EcP256 { x, y, .. }) => {
                if x.len() != 32 || y.len() != 32 {
                    false
                } else {
                    let mut uncompressed = Vec::with_capacity(65);
                    uncompressed.push(0x04);
                    uncompressed.extend_from_slice(x);
                    uncompressed.extend_from_slice(y);
                    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &uncompressed)
                        .verify(signed_input, sig_bytes)
                        .is_ok()
                }
            }
            ("EdDSA", OidcPublicKey::Ed25519 { x, .. }) => UnparsedPublicKey::new(&ED25519, x)
                .verify(signed_input, sig_bytes)
                .is_ok(),
            _ => false,
        };
        if verified {
            return Ok(());
        }
    }

    Err(ConnectorError::Unauthorized {
        reason: "échec de vérification cryptographique de la signature id_token".to_owned(),
    })
}

fn jwk_kid(key: &OidcPublicKey) -> &str {
    match key {
        OidcPublicKey::Rsa { kid, .. }
        | OidcPublicKey::EcP256 { kid, .. }
        | OidcPublicKey::Ed25519 { kid, .. } => kid,
    }
}

fn validate_oidc_claims(
    claims: OidcClaims,
    config: &OidcValidationParams<'_>,
) -> Result<ValidatedOidcIdentity, ConnectorError> {
    let now_secs = u64::try_from(config.now_ms.as_i64().max(0)).unwrap_or(0) / 1_000;
    let exp = claims.exp.ok_or_else(|| ConnectorError::Unauthorized {
        reason: "claim OIDC 'exp' absent".to_owned(),
    })?;
    if now_secs >= exp.saturating_add(config.clock_skew_secs) {
        return Err(ConnectorError::Unauthorized {
            reason: "id_token OIDC expiré".to_owned(),
        });
    }
    if let Some(nbf) = claims.nbf
        && now_secs.saturating_add(config.clock_skew_secs) < nbf
    {
        return Err(ConnectorError::Unauthorized {
            reason: "id_token OIDC pas encore valide (nbf)".to_owned(),
        });
    }

    if let Some(expected_nonce) = config.expected_nonce {
        let nonce = claims.nonce.ok_or_else(|| ConnectorError::Unauthorized {
            reason: "claim OIDC 'nonce' absent".to_owned(),
        })?;
        if !ct_eq_str(&nonce, expected_nonce) {
            return Err(ConnectorError::Unauthorized {
                reason: "claim OIDC 'nonce' divergent".to_owned(),
            });
        }
    }

    validate_oidc_audience(
        claims.aud.as_ref(),
        claims.azp.as_deref(),
        config.expected_audience,
    )?;

    let issuer = require_claim(claims.iss, "claim OIDC 'iss' absent")?;

    match config.provider {
        ConnectorProvider::GoogleDrive => {
            validate_google_oidc_claims(claims.sub, issuer, exp, config)
        }
        ConnectorProvider::OneDrive => {
            validate_onedrive_oidc_claims(claims.tid, claims.oid, issuer, exp, config)
        }
        ConnectorProvider::Notion => Err(ConnectorError::InvalidConfiguration {
            reason: "Notion n'utilise pas de jeton OIDC".to_owned(),
        }),
    }
}

fn require_claim(raw: Option<String>, error_reason: &str) -> Result<String, ConnectorError> {
    raw.filter(|val| !val.trim().is_empty())
        .ok_or_else(|| ConnectorError::Unauthorized {
            reason: error_reason.to_owned(),
        })
}

fn validate_google_oidc_claims(
    subject_claim: Option<String>,
    issuer: String,
    exp: u64,
    config: &OidcValidationParams<'_>,
) -> Result<ValidatedOidcIdentity, ConnectorError> {
    let iss_ok = match config.expected_issuer {
        Some(expected) => issuer == expected,
        None => issuer == "https://accounts.google.com" || issuer == "accounts.google.com",
    };
    if !iss_ok {
        return Err(ConnectorError::Unauthorized {
            reason: format!("émetteur Google OIDC invalide : {issuer}"),
        });
    }
    let sub = require_claim(subject_claim, "claim Google OIDC 'sub' absent")?;
    let binding = ProviderPrincipalBinding::new(
        ConnectorProvider::GoogleDrive,
        issuer.clone(),
        PrincipalSubjectType::User,
        sub.clone(),
        None,
    )?;
    Ok(ValidatedOidcIdentity {
        binding,
        subject: sub,
        tenant_id: None,
        issuer,
        expires_at_secs: exp,
    })
}

fn validate_onedrive_oidc_claims(
    tenant_claim: Option<String>,
    object_id_claim: Option<String>,
    issuer: String,
    exp: u64,
    config: &OidcValidationParams<'_>,
) -> Result<ValidatedOidcIdentity, ConnectorError> {
    let tenant_id = require_claim(tenant_claim, "claim Microsoft OIDC 'tid' absent")?;
    let object_id = require_claim(object_id_claim, "claim Microsoft OIDC 'oid' absent")?;
    let expected_issuer = config.expected_issuer.map_or_else(
        || format!("https://login.microsoftonline.com/{tenant_id}/v2.0"),
        str::to_owned,
    );
    if issuer != expected_issuer {
        return Err(ConnectorError::Unauthorized {
            reason: format!(
                "émetteur Microsoft OIDC incohérent avec tid (attendu={expected_issuer}, observé={issuer})"
            ),
        });
    }
    let binding = ProviderPrincipalBinding::new(
        ConnectorProvider::OneDrive,
        issuer.clone(),
        PrincipalSubjectType::User,
        object_id.clone(),
        Some(tenant_id.clone()),
    )?;
    Ok(ValidatedOidcIdentity {
        binding,
        subject: object_id,
        tenant_id: Some(tenant_id),
        issuer,
        expires_at_secs: exp,
    })
}

fn validate_oidc_audience(
    aud: Option<&JwtAudience>,
    azp: Option<&str>,
    expected_aud: &str,
) -> Result<(), ConnectorError> {
    let Some(audience) = aud else {
        return Err(ConnectorError::Unauthorized {
            reason: "claim OIDC 'aud' absent".to_owned(),
        });
    };
    match audience {
        JwtAudience::Single(val) if val == expected_aud => Ok(()),
        JwtAudience::Multiple(vals) if vals.iter().any(|v| v == expected_aud) => {
            if vals.len() > 1 && azp != Some(expected_aud) {
                return Err(ConnectorError::Unauthorized {
                    reason: "claim OIDC 'azp' requis et concordant pour audience multiple"
                        .to_owned(),
                });
            }
            Ok(())
        }
        _ => Err(ConnectorError::Unauthorized {
            reason: "claim OIDC 'aud' non concordant".to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn send_raw_get(port: u16, target: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let req =
            format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn loopback_verified_callback_survives_noise_and_bad_state() {
        let listener = LoopbackCallbackListener::bind(LoopbackHost::Ipv4Localhost, "/callback")
            .await
            .unwrap();
        let port = listener.port();
        assert!(port > 0);
        let session = generate_pkce_session_with_ttl(
            ConnectorProvider::GoogleDrive,
            listener.redirect_uri(),
            TimestampMs::new(1_760_000_000_000),
            60_000,
        )
        .unwrap();
        let expected_state = session.state().to_owned();

        let wait_task = tokio::spawn(async move {
            listener
                .await_verified_callback(&expected_state, Duration::from_secs(5))
                .await
        });

        let r_favicon = send_raw_get(port, "/favicon.ico").await;
        assert!(r_favicon.starts_with("HTTP/1.1 404 "));
        let r_wrong_state = send_raw_get(port, "/callback?code=evil&state=wrong-csrf").await;
        assert!(r_wrong_state.starts_with("HTTP/1.1 400 "));
        let r_ok = send_raw_get(
            port,
            &format!("/callback?code=good-code&state={}", session.state()),
        )
        .await;
        assert!(r_ok.starts_with("HTTP/1.1 200 "));
        assert!(!r_ok.contains("<script"));

        let callback_url = wait_task.await.unwrap().unwrap();
        let mut session = session;
        let code = verify_oauth_callback(
            &mut session,
            &callback_url,
            TimestampMs::new(1_760_000_001_000),
        )
        .unwrap();
        assert_eq!(code.expose_secret(), "good-code");
    }

    #[tokio::test]
    async fn loopback_slow_loris_stalled_connection_does_not_abort_session() {
        let listener = LoopbackCallbackListener::bind(LoopbackHost::Ipv4Localhost, "/callback")
            .await
            .unwrap()
            .with_connection_read_timeout_for_test(Duration::from_millis(80));
        let port = listener.port();
        let session = generate_pkce_session_with_ttl(
            ConnectorProvider::GoogleDrive,
            listener.redirect_uri(),
            TimestampMs::new(1_760_000_000_000),
            60_000,
        )
        .unwrap();
        let expected_state = session.state().to_owned();

        let wait_task = tokio::spawn(async move {
            listener
                .await_verified_callback(&expected_state, Duration::from_secs(5))
                .await
        });

        // Ouvre une connexion lente muette ("slow-loris") sans envoyer \r\n\r\n.
        let _stalled = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(140)).await;

        let r_ok = send_raw_get(
            port,
            &format!("/callback?code=ok-after-stall&state={}", session.state()),
        )
        .await;
        assert!(r_ok.starts_with("HTTP/1.1 200 "));

        let callback_url = wait_task.await.unwrap().unwrap();
        let mut session = session;
        let code = verify_oauth_callback(
            &mut session,
            &callback_url,
            TimestampMs::new(1_760_000_001_000),
        )
        .unwrap();
        assert_eq!(code.expose_secret(), "ok-after-stall");
    }

    #[test]
    fn scope_check_canonicalizes_aliases_and_rejects_downgrade() {
        let google_ok = check_required_scopes(
            ConnectorProvider::GoogleDrive,
            &["drive.readonly".to_owned()],
            &[
                "openid".to_owned(),
                "https://www.googleapis.com/auth/drive.readonly".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(google_ok.len(), 2);

        let google_err = check_required_scopes(
            ConnectorProvider::GoogleDrive,
            &["drive.readonly".to_owned()],
            &["https://www.googleapis.com/auth/drive.metadata.readonly".to_owned()],
        )
        .unwrap_err();
        assert!(matches!(google_err, ConnectorError::ScopeDenied { .. }));

        let ms_ok = check_required_scopes(
            ConnectorProvider::OneDrive,
            &["Files.Read".to_owned()],
            &["https://graph.microsoft.com/Files.Read.All".to_owned()],
        )
        .unwrap();
        assert_eq!(ms_ok, vec!["https://graph.microsoft.com/Files.Read.All"]);

        let notion_err = check_required_scopes(
            ConnectorProvider::Notion,
            &["write_content".to_owned()],
            &["read_content".to_owned()],
        )
        .unwrap_err();
        assert!(matches!(notion_err, ConnectorError::ScopeDenied { .. }));
    }

    #[test]
    fn refresh_id_token_validation_and_session_bounds() {
        assert!(matches!(
            generate_pkce_session_with_ttl(
                ConnectorProvider::GoogleDrive,
                "http://127.0.0.1:43210/callback",
                TimestampMs::new(1_760_000_000_000),
                0
            ),
            Err(ConnectorError::InvalidConfiguration { .. })
        ));
        assert!(matches!(
            generate_pkce_session_with_ttl(
                ConnectorProvider::GoogleDrive,
                "http://127.0.0.1:43210/callback",
                TimestampMs::new(1_760_000_000_000),
                DEFAULT_AUTH_SESSION_TTL_MS + 1
            ),
            Err(ConnectorError::InvalidConfiguration { .. })
        ));

        let mut session = generate_pkce_session(
            ConnectorProvider::GoogleDrive,
            "http://127.0.0.1:43210/callback",
            TimestampMs::new(1_760_000_000_000),
        )
        .unwrap();
        session.zeroize_secrets();
        assert!(
            session
                .code_verifier()
                .expose_secret()
                .bytes()
                .all(|b| b == 0)
        );
        assert!(session.code_verifier().is_empty());
        assert!(session.state().is_empty());
        assert!(session.nonce().is_empty());

        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let jwks = OidcJwkSet::from_keys(vec![OidcPublicKey::Ed25519 {
            kid: "k1".to_owned(),
            x: kp.public_key().as_ref().to_vec(),
        }]);
        let h = URL_SAFE_NO_PAD.encode(json!({"alg": "EdDSA", "kid": "k1"}).to_string());
        let p = URL_SAFE_NO_PAD.encode(
            json!({
                "iss": "https://accounts.google.com",
                "sub": "sub-refresh-1",
                "aud": "client-1",
                "exp": 1_760_003_600_u64
            })
            .to_string(),
        );
        let signing_input = format!("{h}.{p}");
        let sig = URL_SAFE_NO_PAD.encode(kp.sign(signing_input.as_bytes()).as_ref());
        let token = ConnectorSecret::new(format!("{signing_input}.{sig}"));
        let validated = validate_oidc_refresh_id_token(
            &token,
            &jwks,
            ConnectorProvider::GoogleDrive,
            "client-1",
            None,
            60,
            TimestampMs::new(1_760_000_000_000),
        )
        .unwrap();
        assert_eq!(validated.subject, "sub-refresh-1");
    }
}

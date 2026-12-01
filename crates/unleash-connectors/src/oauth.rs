// SPDX-License-Identifier: Apache-2.0
//! Flux `OAuth` 2.0 `PKCE` `S256`, boucle locale `RFC 8252` et échange/rafraîchissement bornés.

use core::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use unleash_domain::TimestampMs;
use url::{Host, Url};
use zeroize::Zeroize;

use crate::http::{MAX_METADATA_RESPONSE_BYTES, RequestMode, build_client, execute_validated};
use crate::policy::{EndpointSecurityPolicy, HttpTimeouts};
use crate::types::{ClientProfile, ConnectorError, ConnectorProvider, ConnectorSecret};

/// Durée de validité par défaut d'une session d'autorisation loopback (`10 minutes`, `F013`).
pub const DEFAULT_AUTH_SESSION_TTL_MS: i64 = 600_000;

const STATIC_CALLBACK_HTML: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>OVPT Unleash</title></head><body><h1>Authorization complete</h1><p>You may close this window and return to Unleash.</p></body></html>";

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
    base_origin: String,
    expected_path: String,
    redirect_uri: String,
}

impl LoopbackCallbackListener {
    /// Lie un port éphémère sur l'adresse loopback littérale demandée.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::TransportUnavailable`]
    /// si le chemin est invalide ou si l'écoute TCP échoue.
    pub async fn bind(host: LoopbackHost, path: &str) -> Result<Self, ConnectorError> {
        if !path.starts_with('/')
            || path.contains('?')
            || path.contains('#')
            || path.contains("..")
            || path.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "chemin de callback loopback invalide".to_owned(),
            });
        }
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
            base_origin,
            expected_path: path.to_owned(),
            redirect_uri,
        })
    }

    /// Retourne l'URI de redirection construite sur le port éphémère lié.
    #[must_use]
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Attend une requête HTTP callback unique dans le délai borné et retourne l'URL reçue.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::Unauthorized`] / [`ConnectorError::TransportUnavailable`] si le
    /// délai expire ou si la requête est malformée.
    pub async fn await_callback(self, timeout: Duration) -> Result<String, ConnectorError> {
        let (mut stream, _) = tokio::time::timeout(timeout, self.listener.accept())
            .await
            .map_err(|_| ConnectorError::Unauthorized {
                reason: "délai expiré en attente du callback OAuth loopback".to_owned(),
            })?
            .map_err(|err| ConnectorError::TransportUnavailable {
                reason: format!("échec d'acceptation loopback : {err}"),
            })?;

        let mut buffer = Vec::new();
        let mut chunk = [0_u8; 2048];
        let header_end = loop {
            let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut chunk))
                .await
                .map_err(|_| ConnectorError::Unauthorized {
                    reason: "délai de lecture du callback loopback dépassé".to_owned(),
                })?
                .map_err(|err| ConnectorError::TransportUnavailable {
                    reason: format!("lecture callback loopback impossible : {err}"),
                })?;
            if n == 0 {
                return Err(ConnectorError::ContractViolation {
                    reason: "connexion callback fermée avant la ligne de requête HTTP".to_owned(),
                });
            }
            buffer.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
            if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break pos;
            }
            if buffer.len() > 16_384 {
                return Err(ConnectorError::ContractViolation {
                    reason: "requête callback loopback trop volumineuse".to_owned(),
                });
            }
        };

        let head = String::from_utf8_lossy(buffer.get(..header_end).unwrap_or(&[]));
        let request_line = head.lines().next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default();
        let target = parts.next().unwrap_or_default();
        if method != "GET" || !target.starts_with(&self.expected_path) {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            return Err(ConnectorError::ContractViolation {
                reason: "requête callback loopback invalide".to_owned(),
            });
        }

        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{STATIC_CALLBACK_HTML}",
            STATIC_CALLBACK_HTML.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;

        Ok(format!("{}{}", self.base_origin, target))
    }
}

/// Valide strictement une URI de redirection loopback `RFC 8252` (`127.0.0.1` ou `[::1]`).
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si l'URI n'est pas `http://127.0.0.1:<port>/...`
/// ou `http://[::1]:<port>/...`, ou si elle contient identifiants ou fragment.
pub fn validate_loopback_redirect_uri(raw: &str) -> Result<Url, ConnectorError> {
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

/// Génère une session `PKCE` `S256` et un `state`/`nonce` aléatoires via l'entropie OS `getrandom`.
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si `redirect_uri` est invalide ou si
/// la source d'entropie OS échoue.
pub fn generate_pkce_session(
    provider: ConnectorProvider,
    redirect_uri: &str,
    now_ms: TimestampMs,
) -> Result<PkceAuthorizationSession, ConnectorError> {
    let parsed_redirect = validate_loopback_redirect_uri(redirect_uri)?;
    // 48 octets -> exactement 64 caractères base64url sans padding (RFC 7636 / specs/connectors.md).
    let mut verifier_raw = random_base64url(48)?;
    let challenge_bytes: [u8; 32] = Sha256::digest(verifier_raw.as_bytes()).into();
    let code_challenge = URL_SAFE_NO_PAD.encode(challenge_bytes);
    let code_verifier = ConnectorSecret::new(verifier_raw.as_str());
    verifier_raw.zeroize();

    let state = random_base64url(32)?;
    let nonce = random_base64url(32)?;
    let expires_at_ms =
        TimestampMs::new(now_ms.as_i64().saturating_add(DEFAULT_AUTH_SESSION_TTL_MS));

    Ok(PkceAuthorizationSession {
        provider,
        code_verifier,
        code_challenge,
        state,
        nonce,
        redirect_uri: parsed_redirect,
        expires_at_ms,
        consumed: false,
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
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &config.client_id)
        .append_pair("redirect_uri", redirect.as_str())
        .append_pair("scope", &scope_str)
        .append_pair("state", &session.state)
        .append_pair("nonce", &session.nonce)
        .append_pair("code_challenge", &session.code_challenge)
        .append_pair("code_challenge_method", session.code_challenge_method());

    Ok(auth_url)
}

fn ct_eq_str(left: &str, right: &str) -> bool {
    let a = left.as_bytes();
    let b = right.as_bytes();
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// Vérifie le callback `OAuth` (expiration, non-rejeu, concordance de `redirect_uri`, erreur `OAuth`,
/// `state` anti-CSRF en temps constant, présence de `code`).
///
/// # Errors
/// Retourne [`ConnectorError::Unauthorized`] ou [`ConnectorError::ContractViolation`] en cas de rejet.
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
    if now_ms.as_i64() > session.expires_at_ms.as_i64() {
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
            "state" => state = Some(value.into_owned()),
            "code" => code = Some(value.into_owned()),
            "error" => oauth_error = Some(value.into_owned()),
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

/// Échange le code d'autorisation contre un jeu de jetons sur `token_endpoint` (sans redirection).
///
/// # Errors
/// Retourne [`ConnectorError`] selon la classification `OAuth`/HTTP.
pub async fn exchange_authorization_code(
    config: &OAuthAuthorizationConfig,
    session: &PkceAuthorizationSession,
    code: &OAuthAuthorizationCode,
) -> Result<OAuthTokenSet, ConnectorError> {
    if config.client_id.trim().is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "client_id OAuth obligatoire".to_owned(),
        });
    }
    let token_url = config
        .security_policy
        .validate_url(&config.token_endpoint)?;
    let redirect = validate_loopback_redirect_uri(&config.redirect_uri)?;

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

    post_token_form(config, token_url, &mut form_body).await
}

/// Rafraîchit un jeton d'accès à l'aide d'un `refresh_token` sans redirection ni retry caché.
///
/// # Errors
/// Retourne [`ConnectorError`] selon la classification `OAuth`/HTTP.
pub async fn refresh_access_token(
    config: &OAuthAuthorizationConfig,
    refresh_token: &ConnectorSecret,
    scope_override: Option<&str>,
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

    post_token_form(config, token_url, &mut form_body).await
}

async fn post_token_form(
    config: &OAuthAuthorizationConfig,
    token_url: Url,
    form_body: &mut String,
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
        RequestMode::Read,
        config.provider,
        "oauth_token",
        None,
        MAX_METADATA_RESPONSE_BYTES,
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
    let raw = parsed.map_err(|_| ConnectorError::ContractViolation {
        reason: "réponse token OAuth JSON invalide".to_owned(),
    })?;

    if raw.access_token.trim().is_empty() {
        return Err(ConnectorError::ContractViolation {
            reason: "réponse OAuth sans access_token".to_owned(),
        });
    }

    Ok(OAuthTokenSet {
        access_token: ConnectorSecret::new(raw.access_token),
        refresh_token: raw
            .refresh_token
            .filter(|val| !val.trim().is_empty())
            .map(ConnectorSecret::new),
        id_token: raw
            .id_token
            .filter(|val| !val.trim().is_empty())
            .map(ConnectorSecret::new),
        token_type: raw.token_type.unwrap_or_else(|| "Bearer".to_owned()),
        expires_in_secs: raw.expires_in,
        scope: raw.scope,
    })
}

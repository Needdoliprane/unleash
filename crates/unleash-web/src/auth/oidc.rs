// SPDX-License-Identifier: Apache-2.0
//! Profil SSO OIDC Authorization Code + PKCE S256 (mode BFF, compatible Keycloak, `ADR-27`).
//!
//! - Découverte `.well-known/openid-configuration` via `reqwest` (`rustls`, HTTPS strict,
//!   `redirect::Policy::none()`, CA personnalisée PEM optionnelle).
//! - Transactions PKCE S256 bornées en mémoire (`state`, `nonce`, `code_verifier`, liaison cookie
//!   `HttpOnly; SameSite=Lax`, TTL 5 min, consommation atomique à usage unique).
//! - Vérification cryptographique complète de la signature JWT via `ring` (`RS256`/`RS384`/`RS512`,
//!   `PS256`/`PS384`/`PS512`, `ES256`/`ES384`, `EdDSA`), rejet absolu de `alg: none`, `HS*` et
//!   extensions critiques `crit`.
//! - Validation stricte de `iss`, `aud`, `azp`, `exp`, `iat`, `nbf`, `nonce`, `sub`, extraction des
//!   rôles depuis `id_token` vérifié et `access_token` JWT vérifié (`realm_access.roles`,
//!   `resource_access.<client_id>.roles`, `roles`, `groups`), filtrage fail-closed `allowed_roles`
//!   et `allowed_subjects` (`email_verified == Some(true)`).
//! - Les jetons OIDC (`id_token`, `access_token`, `client_secret`) restent exclusivement côté
//!   serveur dans `Zeroizing<String>` et ne sont jamais exposés au navigateur ni conservés en session.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED, ECDSA_P384_SHA384_FIXED, ED25519, RSA_PKCS1_2048_8192_SHA256,
    RSA_PKCS1_2048_8192_SHA384, RSA_PKCS1_2048_8192_SHA512, RSA_PSS_2048_8192_SHA256,
    RSA_PSS_2048_8192_SHA384, RSA_PSS_2048_8192_SHA512, RsaPublicKeyComponents, UnparsedPublicKey,
};
use serde::Deserialize;
use serde_json::Value;
use subtle::ConstantTimeEq as _;
use tokio::sync::RwLock;
use url::Url;
use zeroize::Zeroizing;

use crate::config::OidcAuthConfig;
use crate::error::{HttpApiError, WebError};
use crate::session::{constant_time_eq_str, generate_random_token_256, sha256_digest};

const MAX_PENDING_OIDC_TRANSACTIONS: usize = 512;
const MAX_PENDING_OIDC_TX_PER_IP: usize = 16;
const OIDC_TX_TTL: Duration = Duration::from_secs(300);
const OIDC_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(3_600);
const OIDC_JWKS_CACHE_TTL: Duration = Duration::from_secs(3_600);
const JWKS_MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const MAX_OIDC_HTTP_BODY_BYTES: usize = 512 * 1024;
const MAX_JWKS_HTTP_BODY_BYTES: usize = 1024 * 1024;
const MAX_CLOCK_SKEW_SECS: i64 = 30;

#[derive(Debug, Clone, Deserialize)]
struct OidcDiscovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    end_session_endpoint: Option<String>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwksDocument {
    keys: Vec<JwkKey>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwkKey {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(rename = "use", default)]
    use_: Option<String>,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
    #[serde(default)]
    crv: Option<String>,
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    crit: Option<Vec<String>>,
}

struct CachedDiscovery {
    doc: OidcDiscovery,
    fetched_at: Instant,
}

struct CachedJwks {
    doc: JwksDocument,
    fetched_at: Instant,
}

struct OidcTransaction {
    client_ip: IpAddr,
    binding_token_hash: [u8; 32],
    nonce: Zeroizing<String>,
    code_verifier: Zeroizing<String>,
    redirect_uri: String,
    created_at: Instant,
}

#[derive(Deserialize)]
struct TokenExchangeResponse {
    id_token: String,
    #[serde(default)]
    access_token: Option<String>,
}

/// Redirection d'amorçage OIDC retournée par `GET /api/v1/auth/oidc/login`.
pub struct OidcLoginRedirect {
    /// URL d'autorisation complète vers l'`IdP` (avec `state`, `nonce`, `code_challenge` S256).
    pub authorization_url: String,
    /// Valeur du cookie de liaison `HttpOnly; SameSite=Lax` (non journalisée).
    pub binding_cookie_value: Zeroizing<String>,
    /// Durée de validité maximale en secondes.
    pub max_age_secs: u64,
}

impl fmt::Debug for OidcLoginRedirect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcLoginRedirect")
            .field("authorization_url", &"[REDACTED_OIDC_URL]")
            .field("binding_cookie_value", &"[REDACTED]")
            .field("max_age_secs", &self.max_age_secs)
            .finish()
    }
}

/// Identité OIDC vérifiée cryptographiquement après échange `code` + PKCE S256 + JWKS.
pub struct OidcAuthenticatedUser {
    /// Étiquette d'acteur auditée (`oidc:<sub>`).
    pub actor_label: String,
    /// Nom d'affichage humain extrait des claims vérifiés (`name` -> `preferred_username` -> `email`).
    pub display_name: Option<String>,
    /// `true` lorsque l'identité n'est admise que via un rôle en lecture seule (`viewer`, `CDX-UNL-008`).
    pub read_only: bool,
    /// Endpoint `end_session_endpoint` découvert (si présent et strictement HTTPS).
    pub end_session_endpoint: Option<String>,
    /// Slugs canoniques de workspaces métier résolus depuis `workspace_claim_paths`
    /// (`["groups", "affectation"]` par défaut, `ovpt.workspaces.v1`, Mandat 55).
    pub authorized_workspaces: Vec<String>,
}

impl fmt::Debug for OidcAuthenticatedUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcAuthenticatedUser")
            .field("actor_label", &self.actor_label)
            .field("display_name", &self.display_name)
            .field("read_only", &self.read_only)
            .field("authorized_workspaces", &self.authorized_workspaces)
            .field("end_session_endpoint", &self.end_session_endpoint)
            .finish()
    }
}

fn is_viewer_role_name(role: &str, cfg: &OidcAuthConfig) -> bool {
    if cfg.read_only_roles.iter().any(|ro| ro == role) {
        return true;
    }
    matches!(
        role.trim().to_ascii_lowercase().as_str(),
        "viewer" | "unleash-viewer" | "readonly" | "read_only" | "read-only" | "unleash-readonly"
    )
}

/// Détermine si les rôles OIDC vérifiés cantonnent la session en lecture seule (`CDX-UNL-008`).
///
/// Un groupe de connexion ou un rôle de realm courant ne confère pas de droit
/// d’écriture à un lecteur. Seuls les rôles Unleash de gestion admis le permettent.
fn is_oidc_session_read_only(roles: &BTreeSet<String>, cfg: &OidcAuthConfig) -> bool {
    if roles.is_empty() {
        return true;
    }
    let operator = roles.iter().any(|role| {
        matches!(role.as_str(), "unleash-operator" | "unleash-admin")
            && (cfg.allowed_roles.is_empty() || cfg.allowed_roles.contains(role))
            && !is_viewer_role_name(role, cfg)
    });
    !operator && roles.iter().any(|role| is_viewer_role_name(role, cfg))
}

/// Client OIDC BFF complet avec cache discovery/JWKS et magasin borné de transactions PKCE.
pub struct OidcAuthenticator {
    config: OidcAuthConfig,
    client_secret: Option<Zeroizing<String>>,
    http: reqwest::Client,
    discovery: RwLock<Option<CachedDiscovery>>,
    jwks: RwLock<Option<CachedJwks>>,
    transactions: Mutex<HashMap<String, OidcTransaction>>,
}

impl fmt::Debug for OidcAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcAuthenticator")
            .field("issuer_url", &self.config.issuer_url)
            .field("client_id", &self.config.client_id)
            .field("has_client_secret", &self.client_secret.is_some())
            .finish_non_exhaustive()
    }
}

impl OidcAuthenticator {
    /// Construit l'authentificateur OIDC avec client `reqwest` durci (`rustls`, HTTPS strict,
    /// sans proxy ni redirections, CA personnalisée optionnelle).
    ///
    /// # Errors
    /// Retourne [`WebError::Tls`] si la configuration TLS/CA échoue.
    pub fn new(
        config: OidcAuthConfig,
        client_secret: Option<Zeroizing<String>>,
        ca_cert_pem: Option<&[u8]>,
    ) -> Result<Self, WebError> {
        let allowed_issuer_link_local_ip = Url::parse(&config.issuer_url)
            .ok()
            .and_then(|u| extract_url_ip(&u))
            .filter(|ip| is_link_local_ip(*ip))
            .map(|ip| ip.to_canonical());
        let mut builder = reqwest::Client::builder()
            .tls_backend_rustls()
            .https_only(true)
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .dns_resolver(Arc::new(OidcDnsResolver {
                allowed_issuer_link_local_ip,
            }))
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10));

        if let Some(ca_pem) = ca_cert_pem {
            let certs = reqwest::Certificate::from_pem_bundle(ca_pem)
                .map_err(|err| WebError::Tls(format!("bundle CA OIDC PEM invalide : {err}")))?;
            if certs.is_empty() {
                return Err(WebError::Tls(String::from(
                    "aucun certificat CA trouvé dans auth.oidc.ca_cert_file",
                )));
            }
            builder = builder.tls_certs_only(certs);
        }

        let http = builder.build().map_err(|err| {
            WebError::Tls(format!(
                "construction du client HTTPS OIDC impossible : {err}"
            ))
        })?;

        Ok(Self {
            config,
            client_secret,
            http,
            discovery: RwLock::new(None),
            jwks: RwLock::new(None),
            transactions: Mutex::new(HashMap::new()),
        })
    }

    /// Amorce le flux OIDC Authorization Code + PKCE S256 (`GET /api/v1/auth/oidc/login`).
    ///
    /// Applique un plafond de transactions en attente par IP (`16`, avec éviction de la plus
    /// ancienne de cette IP) et un plafond global (`512`, avec éviction de la plus ancienne)
    /// afin qu'aucune IP ne puisse bloquer globalement les opérateurs légitimes.
    ///
    /// # Errors
    /// Retourne [`HttpApiError`] si la découverte OIDC échoue.
    pub(crate) async fn begin_login(
        &self,
        callback_origin: &str,
        client_ip: IpAddr,
    ) -> Result<OidcLoginRedirect, HttpApiError> {
        let discovery = self.get_discovery().await?;

        let state = generate_random_token_256()
            .map_err(|_| HttpApiError::internal("Échec génération state OIDC."))?;
        let nonce = generate_random_token_256()
            .map_err(|_| HttpApiError::internal("Échec génération nonce OIDC."))?;
        let code_verifier = generate_random_token_256()
            .map_err(|_| HttpApiError::internal("Échec génération PKCE verifier."))?;
        let binding_cookie_value = generate_random_token_256()
            .map_err(|_| HttpApiError::internal("Échec génération cookie de liaison OIDC."))?;

        let code_challenge = URL_SAFE_NO_PAD.encode(sha256_digest(code_verifier.as_bytes()));
        let binding_token_hash = sha256_digest(binding_cookie_value.as_bytes());
        let redirect_uri = format!(
            "{}/api/v1/auth/oidc/callback",
            callback_origin.trim_end_matches('/')
        );

        let mut auth_url = Url::parse(&discovery.authorization_endpoint)
            .map_err(|_| HttpApiError::internal("authorization_endpoint OIDC invalide."))?;
        let scope_joined = self.config.scopes.join(" ");
        {
            let mut pairs = auth_url.query_pairs_mut();
            pairs.append_pair("response_type", "code");
            pairs.append_pair("client_id", &self.config.client_id);
            pairs.append_pair("redirect_uri", &redirect_uri);
            pairs.append_pair("scope", &scope_joined);
            pairs.append_pair("state", state.as_str());
            pairs.append_pair("nonce", nonce.as_str());
            pairs.append_pair("code_challenge", &code_challenge);
            pairs.append_pair("code_challenge_method", "S256");
        }

        let canonical_ip = client_ip.to_canonical();
        let now = Instant::now();
        {
            let mut guard = self
                .transactions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            insert_bounded_oidc_transaction(
                &mut guard,
                state.as_str().to_owned(),
                OidcTransaction {
                    client_ip: canonical_ip,
                    binding_token_hash,
                    nonce,
                    code_verifier,
                    redirect_uri,
                    created_at: now,
                },
                now,
            );
        }

        Ok(OidcLoginRedirect {
            authorization_url: auth_url.into(),
            binding_cookie_value,
            max_age_secs: OIDC_TX_TTL.as_secs(),
        })
    }

    /// Finalise le callback OIDC (`GET /api/v1/auth/oidc/callback`), vérifie `state` + cookie de
    /// liaison + PKCE + signature JWKS + claims + `allowed_roles` / `allowed_subjects`.
    ///
    /// # Errors
    /// Retourne `401 Unauthorized` sur erreur protocole/signature/claims ou `403 Forbidden` sur
    /// refus `allowed_roles` / `allowed_subjects`.
    pub(crate) async fn complete_callback(
        &self,
        query_str: Option<&str>,
        binding_cookie: Option<&str>,
    ) -> Result<OidcAuthenticatedUser, HttpApiError> {
        let params = parse_query_params(query_str.unwrap_or(""))?;
        if let Some(idp_err) = params.get("error") {
            let safe_code: String = idp_err
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .take(64)
                .collect();
            tracing::warn!(oidc_error = %safe_code, "Callback OIDC refusé par l'IdP");
            return Err(HttpApiError::unauthorized(
                "Authentification SSO refusée par le fournisseur d'identité.",
            ));
        }

        let Some(state) = params.get("state").filter(|s| !s.is_empty()) else {
            return Err(HttpApiError::unauthorized("Paramètre state OIDC manquant."));
        };
        let Some(code) = params.get("code").filter(|c| !c.is_empty()) else {
            return Err(HttpApiError::unauthorized("Paramètre code OIDC manquant."));
        };
        let Some(cookie_val) = binding_cookie.filter(|c| !c.is_empty()) else {
            return Err(HttpApiError::unauthorized(
                "Cookie de liaison OIDC manquant.",
            ));
        };

        // Consommation atomique à usage unique : un rejeu échoue immédiatement.
        let tx = {
            let mut guard = self
                .transactions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(state.as_str())
        }
        .ok_or_else(|| {
            HttpApiError::unauthorized("Transaction OIDC inconnue, expirée ou déjà utilisée.")
        })?;

        if Instant::now().saturating_duration_since(tx.created_at) >= OIDC_TX_TTL {
            return Err(HttpApiError::unauthorized("Transaction OIDC expirée."));
        }

        let presented_hash = sha256_digest(cookie_val.as_bytes());
        if !bool::from(presented_hash.ct_eq(&tx.binding_token_hash)) {
            return Err(HttpApiError::unauthorized(
                "Liaison cookie/state OIDC invalide.",
            ));
        }

        let discovery = self.get_discovery().await?;

        // RFC 9207 : valider le paramètre `iss` de la réponse d'autorisation AVANT tout appel à
        // `token_endpoint` (empêche la fuite du code/client_secret lors d'une attaque mix-up).
        if let Some(callback_iss) = params.get("iss") {
            if callback_iss != &discovery.issuer {
                tracing::warn!("Callback OIDC rejeté : paramètre iss discordant (RFC 9207)");
                return Err(HttpApiError::unauthorized("Paramètre iss OIDC discordant."));
            }
        } else if discovery.authorization_response_iss_parameter_supported == Some(true) {
            tracing::warn!(
                "Callback OIDC rejeté : paramètre iss manquant alors que l'IdP le déclare supporté (RFC 9207)"
            );
            return Err(HttpApiError::unauthorized("Paramètre iss OIDC manquant."));
        }

        let token_resp = self
            .exchange_code_for_tokens(&discovery, code, &tx.code_verifier, &tx.redirect_uri)
            .await?;

        let id_token = Zeroizing::new(token_resp.id_token);
        let access_token = token_resp.access_token.map(Zeroizing::new);

        let now_unix = current_unix_secs();
        let id_claims = self.verify_jwt_with_jwks(id_token.as_str()).await?;
        let (sub, email_for_allowlist) = validate_id_token_claims(
            &id_claims,
            &discovery.issuer,
            &self.config.client_id,
            tx.nonce.as_str(),
            now_unix,
        )?;
        let mut display_name = extract_human_display_name(&id_claims);

        let mut roles = extract_roles_from_claims(&id_claims, &self.config.client_id);
        let mut workspaces = extract_workspaces_from_claims(&id_claims, &self.config);
        self.merge_verified_access_token_claims(
            access_token.as_deref().map(String::as_str),
            &discovery.issuer,
            &sub,
            now_unix,
            &mut roles,
            &mut workspaces,
            &mut display_name,
        )
        .await;
        drop(id_token);
        drop(access_token);
        self.enforce_allowlists(&sub, email_for_allowlist.as_deref(), &roles)?;
        let read_only = is_oidc_session_read_only(&roles, &self.config);

        Ok(OidcAuthenticatedUser {
            actor_label: format!("oidc:{sub}"),
            display_name,
            read_only,
            end_session_endpoint: discovery.end_session_endpoint,
            authorized_workspaces: workspaces,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Fusion des claims vérifiés de l'access_token (rôles, workspaces, display_name)"
    )]
    async fn merge_verified_access_token_claims(
        &self,
        access_token: Option<&str>,
        expected_issuer: &str,
        expected_sub: &str,
        now_unix: i64,
        roles: &mut BTreeSet<String>,
        workspaces: &mut Vec<String>,
        display_name: &mut Option<String>,
    ) {
        let Some(at) = access_token else {
            return;
        };
        if at.split('.').count() != 3 {
            return;
        }
        match self.verify_jwt_with_jwks(at).await {
            Ok(at_claims)
                if validate_access_token_claims(
                    &at_claims,
                    expected_issuer,
                    &self.config.client_id,
                    expected_sub,
                    now_unix,
                ) =>
            {
                roles.extend(extract_roles_from_claims(
                    &at_claims,
                    &self.config.client_id,
                ));
                for ws in extract_workspaces_from_claims(&at_claims, &self.config) {
                    if !workspaces.contains(&ws) {
                        workspaces.push(ws);
                    }
                }
                if display_name.is_none() {
                    *display_name = extract_human_display_name(&at_claims);
                }
            }
            _ => {
                tracing::debug!(
                    "access_token OIDC non vérifiable en JWT JWKS ; seuls les claims id_token sont utilisés"
                );
            }
        }
    }

    fn enforce_allowlists(
        &self,
        sub: &str,
        email_for_allowlist: Option<&str>,
        roles: &BTreeSet<String>,
    ) -> Result<(), HttpApiError> {
        if !self.config.allowed_roles.is_empty()
            && !self
                .config
                .allowed_roles
                .iter()
                .any(|allowed| roles.contains(allowed))
        {
            tracing::warn!(subject = %sub, "Accès OIDC refusé : aucun rôle autorisé présent");
            return Err(HttpApiError::forbidden(
                "Accès refusé : rôle requis absent du jeton OIDC.",
            ));
        }

        if !self.config.allowed_subjects.is_empty() {
            let sub_allowed = self.config.allowed_subjects.iter().any(|s| s == sub);
            let email_allowed = email_for_allowlist
                .is_some_and(|em| self.config.allowed_subjects.iter().any(|s| s == em));
            if !sub_allowed && !email_allowed {
                tracing::warn!(subject = %sub, "Accès OIDC refusé : sujet absent de allowed_subjects");
                return Err(HttpApiError::forbidden(
                    "Accès refusé : identité absente de la liste blanche OIDC.",
                ));
            }
        }
        Ok(())
    }

    /// Construit l'URL HTTPS de fin de session OIDC (`end_session_url`) lors de la déconnexion
    /// (standard `client_id` + `post_logout_redirect_uri`, sans jamais exposer `id_token_hint`).
    #[must_use]
    pub fn build_end_session_url(
        &self,
        end_session_endpoint: Option<&str>,
        post_logout_redirect_uri: &str,
    ) -> Option<String> {
        let endpoint = end_session_endpoint?;
        if validate_strict_https_url(endpoint, Some(&self.config.issuer_url)).is_err() {
            return None;
        }
        let mut url = Url::parse(endpoint).ok()?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("client_id", &self.config.client_id);
            pairs.append_pair("post_logout_redirect_uri", post_logout_redirect_uri);
        }
        Some(url.into())
    }

    async fn get_discovery(&self) -> Result<OidcDiscovery, HttpApiError> {
        {
            let cached = self.discovery.read().await;
            if let Some(ref entry) = *cached
                && entry.fetched_at.elapsed() < OIDC_DISCOVERY_CACHE_TTL
            {
                return Ok(entry.doc.clone());
            }
        }

        let well_known = format!(
            "{}/.well-known/openid-configuration",
            self.config.issuer_url.trim_end_matches('/')
        );
        let bytes = self
            .fetch_bounded_get(&well_known, MAX_OIDC_HTTP_BODY_BYTES)
            .await
            .map_err(|_| {
                HttpApiError::internal(
                    "Découverte OIDC (.well-known/openid-configuration) échouée.",
                )
            })?;
        let doc: OidcDiscovery = serde_json::from_slice(&bytes)
            .map_err(|_| HttpApiError::internal("Document de découverte OIDC JSON malformé."))?;

        if doc.issuer != self.config.issuer_url {
            return Err(HttpApiError::unauthorized(
                "Issuer découvert divergent de auth.oidc.issuer_url.",
            ));
        }
        let issuer_opt = Some(self.config.issuer_url.as_str());
        validate_strict_https_url(&doc.authorization_endpoint, issuer_opt)
            .map_err(|_| HttpApiError::internal("authorization_endpoint OIDC non HTTPS."))?;
        validate_strict_https_url(&doc.token_endpoint, issuer_opt)
            .map_err(|_| HttpApiError::internal("token_endpoint OIDC non HTTPS."))?;
        validate_strict_https_url(&doc.jwks_uri, issuer_opt)
            .map_err(|_| HttpApiError::internal("jwks_uri OIDC non HTTPS."))?;
        if let Some(ref end_ep) = doc.end_session_endpoint {
            validate_strict_https_url(end_ep, issuer_opt)
                .map_err(|_| HttpApiError::internal("end_session_endpoint OIDC non HTTPS."))?;
        }

        let mut guard = self.discovery.write().await;
        *guard = Some(CachedDiscovery {
            doc: doc.clone(),
            fetched_at: Instant::now(),
        });
        Ok(doc)
    }

    async fn exchange_code_for_tokens(
        &self,
        discovery: &OidcDiscovery,
        code: &str,
        code_verifier: &Zeroizing<String>,
        redirect_uri: &str,
    ) -> Result<TokenExchangeResponse, HttpApiError> {
        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", self.config.client_id.as_str()),
            ("code_verifier", code_verifier.as_str()),
        ];
        if let Some(ref secret) = self.client_secret {
            form.push(("client_secret", secret.as_str()));
        }

        let encoded_body = Zeroizing::new(encode_form_urlencoded(&form));
        let mut response = self
            .http
            .post(&discovery.token_endpoint)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(reqwest::header::ACCEPT, "application/json")
            .body(encoded_body.as_str().to_owned())
            .send()
            .await
            .map_err(|_| {
                HttpApiError::unauthorized("Échange du code OIDC auprès de token_endpoint échoué.")
            })?;

        if !response.status().is_success() {
            return Err(HttpApiError::unauthorized(
                "Le fournisseur OIDC a refusé l'échange du code d'autorisation.",
            ));
        }

        let bytes = Zeroizing::new(
            read_reqwest_bounded(&mut response, MAX_OIDC_HTTP_BODY_BYTES)
                .await
                .map_err(|_| HttpApiError::unauthorized("Réponse token_endpoint OIDC invalide."))?,
        );
        serde_json::from_slice::<TokenExchangeResponse>(&bytes)
            .map_err(|_| HttpApiError::unauthorized("Réponse JSON token_endpoint OIDC malformée."))
    }

    async fn get_jwks(&self, force_refresh: bool) -> Result<JwksDocument, HttpApiError> {
        if force_refresh {
            let cached = self.jwks.read().await;
            if let Some(ref entry) = *cached
                && entry.fetched_at.elapsed() < JWKS_MIN_REFRESH_INTERVAL
            {
                return Ok(entry.doc.clone());
            }
        } else {
            let cached = self.jwks.read().await;
            if let Some(ref entry) = *cached
                && entry.fetched_at.elapsed() < OIDC_JWKS_CACHE_TTL
            {
                return Ok(entry.doc.clone());
            }
        }

        let discovery = self.get_discovery().await?;
        let bytes = self
            .fetch_bounded_get(&discovery.jwks_uri, MAX_JWKS_HTTP_BODY_BYTES)
            .await
            .map_err(|_| HttpApiError::unauthorized("Récupération JWKS OIDC impossible."))?;
        let doc: JwksDocument = serde_json::from_slice(&bytes)
            .map_err(|_| HttpApiError::unauthorized("Document JWKS OIDC JSON malformé."))?;

        let mut guard = self.jwks.write().await;
        *guard = Some(CachedJwks {
            doc: doc.clone(),
            fetched_at: Instant::now(),
        });
        Ok(doc)
    }

    async fn fetch_bounded_get(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, WebError> {
        let mut response = self
            .http
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|err| WebError::Auth(format!("requête HTTPS OIDC échouée : {err}")))?;
        if !response.status().is_success() {
            return Err(WebError::Auth(format!(
                "statut HTTP OIDC inattendu : {}",
                response.status().as_u16()
            )));
        }
        read_reqwest_bounded(&mut response, max_bytes).await
    }

    async fn verify_jwt_with_jwks(&self, jwt: &str) -> Result<Value, HttpApiError> {
        let (header_b64, payload_b64, sig_b64) = split_jwt_three_parts(jwt)?;
        let header_bytes = URL_SAFE_NO_PAD
            .decode(header_b64)
            .map_err(|_| HttpApiError::unauthorized("En-tête JWT base64url invalide."))?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|_| HttpApiError::unauthorized("En-tête JWT JSON invalide."))?;

        if header.crit.as_ref().is_some_and(|list| !list.is_empty()) {
            return Err(HttpApiError::unauthorized(
                "Extension critique JWT (crit) non supportée.",
            ));
        }

        let alg = SupportedJwsAlg::parse(&header.alg)?;
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| HttpApiError::unauthorized("Signature JWT base64url invalide."))?;
        let signing_input = format!("{header_b64}.{payload_b64}");

        let jwks = self.get_jwks(false).await?;
        let verified = verify_signature_against_jwks(
            &jwks,
            alg,
            header.kid.as_deref(),
            signing_input.as_bytes(),
            &sig_bytes,
        );

        let sig_valid = if verified {
            true
        } else if header.kid.is_some() {
            // Rafraîchissement borné des clés JWKS si rotation `kid` côté IdP.
            let refreshed = self.get_jwks(true).await?;
            verify_signature_against_jwks(
                &refreshed,
                alg,
                header.kid.as_deref(),
                signing_input.as_bytes(),
                &sig_bytes,
            )
        } else {
            false
        };

        if !sig_valid {
            return Err(HttpApiError::unauthorized(
                "Signature cryptographique du jeton OIDC invalide.",
            ));
        }

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| HttpApiError::unauthorized("Payload JWT base64url invalide."))?;
        serde_json::from_slice::<Value>(&payload_bytes)
            .map_err(|_| HttpApiError::unauthorized("Claims JWT JSON invalides."))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupportedJwsAlg {
    Rs256,
    Rs384,
    Rs512,
    Ps256,
    Ps384,
    Ps512,
    Es256,
    Es384,
    EdDsa,
}

impl SupportedJwsAlg {
    fn parse(raw: &str) -> Result<Self, HttpApiError> {
        match raw {
            "RS256" => Ok(Self::Rs256),
            "RS384" => Ok(Self::Rs384),
            "RS512" => Ok(Self::Rs512),
            "PS256" => Ok(Self::Ps256),
            "PS384" => Ok(Self::Ps384),
            "PS512" => Ok(Self::Ps512),
            "ES256" => Ok(Self::Es256),
            "ES384" => Ok(Self::Es384),
            "EdDSA" => Ok(Self::EdDsa),
            _ => Err(HttpApiError::unauthorized(
                "Algorithme JWT non autorisé ou refusé.",
            )),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Rs384 => "RS384",
            Self::Rs512 => "RS512",
            Self::Ps256 => "PS256",
            Self::Ps384 => "PS384",
            Self::Ps512 => "PS512",
            Self::Es256 => "ES256",
            Self::Es384 => "ES384",
            Self::EdDsa => "EdDSA",
        }
    }
}

fn split_jwt_three_parts(jwt: &str) -> Result<(&str, &str, &str), HttpApiError> {
    let mut parts = jwt.split('.');
    let h = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HttpApiError::unauthorized("Jeton JWT malformé."))?;
    let p = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HttpApiError::unauthorized("Jeton JWT malformé."))?;
    let s = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HttpApiError::unauthorized("Jeton JWT malformé."))?;
    if parts.next().is_some() {
        return Err(HttpApiError::unauthorized(
            "Jeton JWT malformé (segments surnuméraires).",
        ));
    }
    Ok((h, p, s))
}

fn verify_signature_against_jwks(
    jwks: &JwksDocument,
    alg: SupportedJwsAlg,
    kid: Option<&str>,
    signing_input: &[u8],
    sig_bytes: &[u8],
) -> bool {
    for key in &jwks.keys {
        if let Some(ref key_use) = key.use_
            && key_use != "sig"
        {
            continue;
        }
        if let Some(ref key_alg) = key.alg
            && key_alg != alg.as_str()
        {
            continue;
        }
        if let Some(expected_kid) = kid
            && key.kid.as_deref() != Some(expected_kid)
        {
            continue;
        }
        if verify_single_jwk(key, alg, signing_input, sig_bytes) {
            return true;
        }
    }
    false
}

fn verify_single_jwk(
    key: &JwkKey,
    alg: SupportedJwsAlg,
    signing_input: &[u8],
    sig_bytes: &[u8],
) -> bool {
    match alg {
        SupportedJwsAlg::Rs256
        | SupportedJwsAlg::Rs384
        | SupportedJwsAlg::Rs512
        | SupportedJwsAlg::Ps256
        | SupportedJwsAlg::Ps384
        | SupportedJwsAlg::Ps512 => {
            if key.kty != "RSA" {
                return false;
            }
            let (Some(n_b64), Some(e_b64)) = (key.n.as_deref(), key.e.as_deref()) else {
                return false;
            };
            let (Ok(n), Ok(e)) = (URL_SAFE_NO_PAD.decode(n_b64), URL_SAFE_NO_PAD.decode(e_b64))
            else {
                return false;
            };
            let params = match alg {
                SupportedJwsAlg::Rs256 => &RSA_PKCS1_2048_8192_SHA256,
                SupportedJwsAlg::Rs384 => &RSA_PKCS1_2048_8192_SHA384,
                SupportedJwsAlg::Rs512 => &RSA_PKCS1_2048_8192_SHA512,
                SupportedJwsAlg::Ps256 => &RSA_PSS_2048_8192_SHA256,
                SupportedJwsAlg::Ps384 => &RSA_PSS_2048_8192_SHA384,
                SupportedJwsAlg::Ps512 => &RSA_PSS_2048_8192_SHA512,
                _ => return false,
            };
            RsaPublicKeyComponents { n, e }
                .verify(params, signing_input, sig_bytes)
                .is_ok()
        }
        SupportedJwsAlg::Es256 => verify_ecdsa_jwk(
            key,
            "P-256",
            32,
            &ECDSA_P256_SHA256_FIXED,
            signing_input,
            sig_bytes,
        ),
        SupportedJwsAlg::Es384 => verify_ecdsa_jwk(
            key,
            "P-384",
            48,
            &ECDSA_P384_SHA384_FIXED,
            signing_input,
            sig_bytes,
        ),
        SupportedJwsAlg::EdDsa => {
            if key.kty != "OKP" || key.crv.as_deref() != Some("Ed25519") {
                return false;
            }
            let Some(x_b64) = key.x.as_deref() else {
                return false;
            };
            let Ok(x) = URL_SAFE_NO_PAD.decode(x_b64) else {
                return false;
            };
            if x.len() != 32 {
                return false;
            }
            UnparsedPublicKey::new(&ED25519, x)
                .verify(signing_input, sig_bytes)
                .is_ok()
        }
    }
}

fn verify_ecdsa_jwk(
    key: &JwkKey,
    expected_crv: &str,
    coord_len: usize,
    ring_alg: &'static ring::signature::EcdsaVerificationAlgorithm,
    signing_input: &[u8],
    sig_bytes: &[u8],
) -> bool {
    if key.kty != "EC" || key.crv.as_deref() != Some(expected_crv) {
        return false;
    }
    let (Some(x_b64), Some(y_b64)) = (key.x.as_deref(), key.y.as_deref()) else {
        return false;
    };
    let (Ok(x), Ok(y)) = (URL_SAFE_NO_PAD.decode(x_b64), URL_SAFE_NO_PAD.decode(y_b64)) else {
        return false;
    };
    if x.len() != coord_len || y.len() != coord_len || sig_bytes.len() != coord_len * 2 {
        return false;
    }
    let mut point = Vec::with_capacity(1 + coord_len * 2);
    point.push(0x04);
    point.extend_from_slice(&x);
    point.extend_from_slice(&y);
    UnparsedPublicKey::new(ring_alg, point)
        .verify(signing_input, sig_bytes)
        .is_ok()
}

fn validate_id_token_claims(
    claims: &Value,
    expected_issuer: &str,
    expected_client_id: &str,
    expected_nonce: &str,
    now_unix: i64,
) -> Result<(String, Option<String>), HttpApiError> {
    let iss = claims
        .get("iss")
        .and_then(Value::as_str)
        .ok_or_else(|| HttpApiError::unauthorized("Claim iss manquant dans id_token."))?;
    if iss != expected_issuer {
        return Err(HttpApiError::unauthorized(
            "Claim iss discordant dans id_token.",
        ));
    }

    let aud_val = claims
        .get("aud")
        .ok_or_else(|| HttpApiError::unauthorized("Claim aud manquant dans id_token."))?;
    let (aud_matches, multi_aud) = match aud_val {
        Value::String(s) => (s == expected_client_id, false),
        Value::Array(arr) => {
            let contains = arr.iter().any(|v| v.as_str() == Some(expected_client_id));
            (contains, arr.len() > 1)
        }
        _ => (false, false),
    };
    if !aud_matches {
        return Err(HttpApiError::unauthorized(
            "Claim aud discordant dans id_token.",
        ));
    }
    if let Some(azp_val) = claims.get("azp") {
        if azp_val.as_str() != Some(expected_client_id) {
            return Err(HttpApiError::unauthorized(
                "Claim azp discordant dans id_token.",
            ));
        }
    } else if multi_aud {
        return Err(HttpApiError::unauthorized(
            "Claim azp requis pour un id_token multi-audience.",
        ));
    }

    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| HttpApiError::unauthorized("Claim exp manquant dans id_token."))?;
    if now_unix > exp.saturating_add(MAX_CLOCK_SKEW_SECS) {
        return Err(HttpApiError::unauthorized("Jeton id_token expiré."));
    }

    let iat = claims.get("iat").and_then(Value::as_i64).ok_or_else(|| {
        HttpApiError::unauthorized("Claim iat manquant ou invalide dans id_token.")
    })?;
    if iat > now_unix.saturating_add(MAX_CLOCK_SKEW_SECS) {
        return Err(HttpApiError::unauthorized(
            "Claim iat dans le futur dans id_token.",
        ));
    }

    if let Some(nbf_val) = claims.get("nbf") {
        let nbf = nbf_val
            .as_i64()
            .ok_or_else(|| HttpApiError::unauthorized("Claim nbf invalide dans id_token."))?;
        if now_unix.saturating_add(MAX_CLOCK_SKEW_SECS) < nbf {
            return Err(HttpApiError::unauthorized(
                "Jeton id_token pas encore valide (nbf).",
            ));
        }
    }

    let nonce = claims
        .get("nonce")
        .and_then(Value::as_str)
        .ok_or_else(|| HttpApiError::unauthorized("Claim nonce manquant dans id_token."))?;
    if !constant_time_eq_str(nonce, expected_nonce) {
        return Err(HttpApiError::unauthorized(
            "Claim nonce discordant dans id_token.",
        ));
    }

    let sub = claims
        .get("sub")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or_else(|| {
            HttpApiError::unauthorized("Claim sub manquant ou invalide dans id_token.")
        })?;

    let email = if claims.get("email_verified").and_then(Value::as_bool) == Some(true) {
        claims
            .get("email")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|e| !e.is_empty() && e.len() <= 256 && !e.chars().any(char::is_control))
            .map(str::to_owned)
    } else {
        None
    };

    Ok((sub.to_owned(), email))
}

fn validate_access_token_claims(
    claims: &Value,
    expected_issuer: &str,
    expected_client_id: &str,
    expected_sub: &str,
    now_unix: i64,
) -> bool {
    if claims.get("iss").and_then(Value::as_str) != Some(expected_issuer) {
        return false;
    }
    if claims.get("sub").and_then(Value::as_str) != Some(expected_sub) {
        return false;
    }
    let Some(exp) = claims.get("exp").and_then(Value::as_i64) else {
        return false;
    };
    if now_unix > exp.saturating_add(MAX_CLOCK_SKEW_SECS) {
        return false;
    }
    if let Some(nbf_val) = claims.get("nbf") {
        let Some(nbf) = nbf_val.as_i64() else {
            return false;
        };
        if now_unix.saturating_add(MAX_CLOCK_SKEW_SECS) < nbf {
            return false;
        }
    }
    let azp_match = claims.get("azp").and_then(Value::as_str) == Some(expected_client_id);
    let aud_match = match claims.get("aud") {
        Some(Value::String(s)) => s == expected_client_id,
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(expected_client_id)),
        _ => false,
    };
    azp_match || aud_match
}

fn extract_roles_from_claims(claims: &Value, client_id: &str) -> BTreeSet<String> {
    let mut roles = BTreeSet::new();
    let mut collect_array = |val: Option<&Value>| {
        if let Some(Value::Array(items)) = val {
            for item in items {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        roles.insert(trimmed.to_owned());
                    }
                }
            }
        }
    };

    collect_array(claims.get("realm_access").and_then(|r| r.get("roles")));
    collect_array(
        claims
            .get("resource_access")
            .and_then(|r| r.get(client_id))
            .and_then(|c| c.get("roles")),
    );
    collect_array(claims.get("roles"));
    collect_array(claims.get("groups"));

    roles
}

/// Résout de façon déterministe la liste des slugs de workspaces autorisés depuis des claims OIDC
/// selon `ovpt.workspaces.v1` (§2.3, `workspace_claim_paths` = `["groups", "affectation"]` par défaut).
#[must_use]
pub fn extract_workspaces_from_claims(claims: &Value, cfg: &OidcAuthConfig) -> Vec<String> {
    let default_paths = crate::config::default_oidc_workspace_claim_paths();
    let paths: &[String] = if cfg.workspace_claim_paths.is_empty() {
        &default_paths
    } else {
        &cfg.workspace_claim_paths
    };

    let mut raw_entries: Vec<String> = Vec::new();
    for path in paths {
        let Some(val) = resolve_dotted_claim_path(claims, path) else {
            continue;
        };
        match val {
            Value::Array(items) => {
                for item in items {
                    if let Some(s) = item.as_str() {
                        push_split_workspace_tokens(
                            s,
                            cfg.workspace_value_delimiter.as_deref(),
                            &mut raw_entries,
                        );
                    }
                }
            }
            Value::String(s) => {
                push_split_workspace_tokens(
                    s,
                    cfg.workspace_value_delimiter.as_deref(),
                    &mut raw_entries,
                );
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in raw_entries {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if matches_any_pattern(trimmed, &cfg.workspace_deny_patterns) {
            continue;
        }
        let after_prefix = match cfg.workspace_prefix_filter.as_deref() {
            Some(prefix) if !prefix.is_empty() => {
                let Some(stripped) = trimmed.strip_prefix(prefix) else {
                    continue;
                };
                stripped
            }
            _ => trimmed,
        };
        let without_role = after_prefix.split(':').next().unwrap_or(after_prefix);
        let segment = without_role
            .rsplit('/')
            .find(|seg| !seg.trim().is_empty())
            .unwrap_or(without_role);
        let Some(slug) = normalize_workspace_slug(segment) else {
            continue;
        };
        if matches_any_pattern(&slug, &cfg.workspace_deny_patterns) {
            continue;
        }
        if !cfg.workspace_allow_patterns.is_empty()
            && !matches_any_pattern(&slug, &cfg.workspace_allow_patterns)
        {
            continue;
        }
        if seen.insert(slug.clone()) {
            out.push(slug);
        }
    }
    out
}

fn resolve_dotted_claim_path<'a>(claims: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = claims;
    for part in path.split('.').filter(|seg| !seg.is_empty()) {
        current = current.get(part)?;
    }
    Some(current)
}

fn push_split_workspace_tokens(raw: &str, delimiter: Option<&str>, out: &mut Vec<String>) {
    if let Some(delim) = delimiter.filter(|d| !d.is_empty()) {
        for piece in raw.split(delim) {
            let t = piece.trim();
            if !t.is_empty() {
                out.push(t.to_owned());
            }
        }
    } else {
        let t = raw.trim();
        if !t.is_empty() {
            out.push(t.to_owned());
        }
    }
}

fn matches_any_pattern(value: &str, patterns: &[String]) -> bool {
    let val_lower = value.to_ascii_lowercase();
    patterns.iter().any(|pat| {
        let p = pat.trim().to_ascii_lowercase();
        if p.is_empty() {
            return false;
        }
        if let Some(prefix) = p.strip_suffix('*') {
            val_lower.starts_with(prefix)
        } else {
            val_lower == p
        }
    })
}

fn normalize_workspace_slug(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(63));
    let mut prev_dash = true;
    for ch in raw.trim().chars() {
        let mapped = match ch {
            'A'..='Z' => ch.to_ascii_lowercase(),
            'a'..='z' | '0'..='9' => ch,
            'à' | 'â' | 'ä' | 'á' | 'À' | 'Â' | 'Ä' | 'Á' => 'a',
            'ç' | 'Ç' => 'c',
            'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
            'î' | 'ï' | 'í' | 'Î' | 'Ï' | 'Í' => 'i',
            'ô' | 'ö' | 'ó' | 'Ô' | 'Ö' | 'Ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' | 'Ù' | 'Û' | 'Ü' | 'Ú' => 'u',
            '-' | '_' | ' ' | '.' => '-',
            _ => continue,
        };
        if mapped == '-' {
            if !prev_dash && out.len() < 63 {
                out.push('-');
                prev_dash = true;
            }
        } else if out.len() < 63 {
            out.push(mapped);
            prev_dash = false;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty()
        || !out
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return None;
    }
    Some(out)
}

fn insert_bounded_oidc_transaction(
    map: &mut HashMap<String, OidcTransaction>,
    state: String,
    tx: OidcTransaction,
    now: Instant,
) {
    map.retain(|_, existing| now.saturating_duration_since(existing.created_at) < OIDC_TX_TTL);

    let ip = tx.client_ip;
    while map
        .values()
        .filter(|existing| existing.client_ip == ip)
        .count()
        >= MAX_PENDING_OIDC_TX_PER_IP
    {
        let Some(oldest_for_ip) = map
            .iter()
            .filter(|(_, existing)| existing.client_ip == ip)
            .min_by_key(|(_, existing)| existing.created_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest_for_ip);
    }

    while map.len() >= MAX_PENDING_OIDC_TRANSACTIONS {
        let Some(oldest_global) = map
            .iter()
            .min_by_key(|(_, existing)| existing.created_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest_global);
    }

    map.insert(state, tx);
}

#[derive(Debug, Clone, Copy)]
struct OidcDnsResolver {
    allowed_issuer_link_local_ip: Option<IpAddr>,
}

impl reqwest::dns::Resolve for OidcDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allowed_ll = self.allowed_issuer_link_local_ip;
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
                    if unleash_protocol::is_forbidden_remote_ip(ip) {
                        is_link_local_ip(ip) && allowed_ll == Some(ip)
                    } else {
                        true
                    }
                })
                .collect();
            if allowed.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "OIDC endpoint resolved to a forbidden IMDS/link-local/unspecified IP",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: reqwest::dns::Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

fn extract_human_display_name(claims: &Value) -> Option<String> {
    for key in ["name", "preferred_username", "email"] {
        if let Some(raw) = claims.get(key).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && trimmed.chars().count() <= 128
                && !trimmed.chars().any(char::is_control)
            {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn validate_strict_https_url(raw: &str, issuer_url: Option<&str>) -> Result<(), WebError> {
    let parsed =
        Url::parse(raw).map_err(|err| WebError::Auth(format!("URL OIDC invalide : {err}")))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none_or(str::is_empty)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(WebError::Auth(String::from(
            "endpoint OIDC non HTTPS, porteur d'identifiants ou contenant un fragment",
        )));
    }
    if let Some(ip) = extract_url_ip(&parsed)
        && unleash_protocol::is_forbidden_remote_ip(ip)
    {
        let issuer_same_link_local = is_link_local_ip(ip)
            && issuer_url
                .and_then(|iss| Url::parse(iss).ok())
                .and_then(|u| extract_url_ip(&u))
                .is_some_and(|iss_ip| iss_ip.to_canonical() == ip.to_canonical());
        if !issuer_same_link_local {
            return Err(WebError::Auth(String::from(
                "endpoint OIDC vers adresse IP link-local/IMDS, non spécifiée ou multicast refusé",
            )));
        }
    }
    Ok(())
}

fn extract_url_ip(url: &Url) -> Option<IpAddr> {
    match url.host()? {
        url::Host::Ipv4(v4) => Some(IpAddr::V4(v4)),
        url::Host::Ipv6(v6) => Some(IpAddr::V6(v6)),
        url::Host::Domain(_) => None,
    }
}

fn is_link_local_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

async fn read_reqwest_bounded(
    response: &mut reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, WebError> {
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| WebError::Auth(format!("lecture corps HTTP OIDC échouée : {err}")))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(WebError::Auth(format!(
                "corps HTTP OIDC supérieur au plafond de {max_bytes} octets"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn encode_form_urlencoded(pairs: &[(&str, &str)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

fn parse_query_params(query: &str) -> Result<HashMap<String, String>, HttpApiError> {
    let mut map = HashMap::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        let key = k.into_owned();
        let val = v.into_owned();
        if matches!(key.as_str(), "code" | "state" | "error" | "iss") && map.contains_key(&key) {
            return Err(HttpApiError::unauthorized(
                "Paramètre OIDC dupliqué dans la requête de callback.",
            ));
        }
        map.insert(key, val);
    }
    Ok(map)
}

fn current_unix_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    i64::try_from(secs).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn m37_viewer_keeps_read_only_access_with_incidental_roles_and_groups() {
        let mut cfg: OidcAuthConfig = serde_json::from_value(serde_json::json!({
            "issuer_url":"https://idp.example.com", "client_id":"web",
            "read_only_roles":["audit"]
        }))
        .unwrap();
        for reader in ["viewer", "unleash-viewer", "audit"] {
            let mut roles = extract_roles_from_claims(
                &serde_json::json!({
                    "resource_access":{"web":{"roles":[reader]}},
                    "realm_access":{"roles":["offline_access","default-roles"]},
                    "groups":["employees"]
                }),
                "web",
            );
            cfg.allowed_roles.clear();
            assert!(is_oidc_session_read_only(&roles, &cfg));
            cfg.allowed_roles = vec![reader.to_owned(), "employees".into()];
            assert!(is_oidc_session_read_only(&roles, &cfg));
            cfg.allowed_roles = vec!["employees".into()];
            assert!(is_oidc_session_read_only(&roles, &cfg));
            roles.insert("unleash-operator".to_owned());
            assert!(is_oidc_session_read_only(&roles, &cfg));
            cfg.allowed_roles.push("unleash-operator".into());
            assert!(!is_oidc_session_read_only(&roles, &cfg));
        }
        let admin = BTreeSet::from(["unleash-admin".into(), "viewer".into()]);
        cfg.allowed_roles = vec!["unleash-admin".into()];
        assert!(!is_oidc_session_read_only(&admin, &cfg));
        cfg.read_only_roles.push("unleash-admin".into());
        assert!(is_oidc_session_read_only(&admin, &cfg));
        // OPUS-102 : un jeton sans aucun rôle échoue fermé en lecture seule.
        assert!(is_oidc_session_read_only(&BTreeSet::new(), &cfg));
    }

    #[test]
    fn validate_strict_https_url_rejects_fragments_and_link_local_ips() {
        assert!(
            validate_strict_https_url(
                "https://idp.example.com/auth#frag",
                Some("https://idp.example.com")
            )
            .is_err()
        );
        assert!(
            validate_strict_https_url(
                "https://169.254.169.254/latest/meta-data",
                Some("https://idp.example.com")
            )
            .is_err()
        );
        assert!(
            validate_strict_https_url("https://[fe80::1]/jwks", Some("https://idp.example.com"))
                .is_err()
        );
        assert!(
            validate_strict_https_url(
                "https://[::ffff:169.254.169.254]/jwks",
                Some("https://idp.example.com")
            )
            .is_err()
        );
        assert!(
            validate_strict_https_url("https://0.0.0.0/jwks", Some("https://idp.example.com"))
                .is_err()
        );
        assert!(
            validate_strict_https_url("https://[::]/jwks", Some("https://idp.example.com"))
                .is_err()
        );
        assert!(
            validate_strict_https_url("https://224.0.0.1/jwks", Some("https://idp.example.com"))
                .is_err()
        );
        // Autorisé si l'issuer lui-même porte cette IP link-local explicite.
        assert!(
            validate_strict_https_url(
                "https://169.254.10.20/jwks",
                Some("https://169.254.10.20/realms/dev")
            )
            .is_ok()
        );
        assert!(
            validate_strict_https_url(
                "https://idp.example.com/protocol/openid-connect/certs",
                Some("https://idp.example.com/realms/prod")
            )
            .is_ok()
        );
    }

    #[test]
    fn parse_query_params_rejects_duplicate_code_state_or_error() {
        assert!(parse_query_params("code=a&code=b&state=s").is_err());
        assert!(parse_query_params("code=a&state=s1&state=s2").is_err());
        assert!(parse_query_params("error=denied&error=other").is_err());
        assert!(parse_query_params("code=a&state=s&iss=https://a&iss=https://b").is_err());
        let ok = parse_query_params("code=abc&state=xyz").expect("unique params");
        assert_eq!(ok.get("code").map(String::as_str), Some("abc"));
        assert_eq!(ok.get("state").map(String::as_str), Some("xyz"));
    }

    #[test]
    fn bounded_oidc_transactions_evict_per_ip_and_globally_without_blocking_other_ips() {
        let mut map = HashMap::new();
        let base = Instant::now();
        let ip_a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));
        let ip_b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2));

        let mk_tx = |ip: IpAddr, offset_ms: u64| OidcTransaction {
            client_ip: ip,
            binding_token_hash: [0u8; 32],
            nonce: Zeroizing::new(String::from("n")),
            code_verifier: Zeroizing::new(String::from("v")),
            redirect_uri: String::from("https://unleash.example.com/api/v1/auth/oidc/callback"),
            created_at: base + Duration::from_millis(offset_ms),
        };

        // 25 transactions depuis ip_a -> plafonné à MAX_PENDING_OIDC_TX_PER_IP (16), les plus anciennes évincées.
        for i in 0..25u64 {
            let t = base + Duration::from_millis(i);
            insert_bounded_oidc_transaction(&mut map, format!("a-{i}"), mk_tx(ip_a, i), t);
        }
        assert_eq!(map.len(), MAX_PENDING_OIDC_TX_PER_IP);
        assert!(!map.contains_key("a-0"));
        assert!(map.contains_key("a-24"));

        // Saturation globale à 512 sur de multiples IP -> éviction globale de la plus ancienne, ip_b passe toujours.
        for i in 0..600u64 {
            let oct3 = u8::try_from((i / 200) + 10).unwrap_or(10);
            let oct4 = u8::try_from((i % 200) + 1).unwrap_or(1);
            let ip = IpAddr::V4(Ipv4Addr::new(10, 0, oct3, oct4));
            let t = base + Duration::from_millis(100 + i);
            insert_bounded_oidc_transaction(&mut map, format!("g-{i}"), mk_tx(ip, 100 + i), t);
        }
        assert_eq!(map.len(), MAX_PENDING_OIDC_TRANSACTIONS);
        let t_legit = base + Duration::from_millis(900);
        insert_bounded_oidc_transaction(
            &mut map,
            String::from("legit-b"),
            mk_tx(ip_b, 900),
            t_legit,
        );
        assert_eq!(map.len(), MAX_PENDING_OIDC_TRANSACTIONS);
        assert!(map.contains_key("legit-b"));
    }
}

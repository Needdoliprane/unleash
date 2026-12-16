// SPDX-License-Identifier: Apache-2.0
//! Exécution réseau OAuth 2.0 `PKCE` `S256` + `OIDC` et vérification distante attribuée des
//! comptes de connecteurs documentaires F013 (`FUN-006`, `SEC-004`, `R6`, `REQ-DOC-007`).

use core::fmt;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex as StdMutex, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, Notify, watch};
use tokio::task::JoinHandle;
use unleash_action_broker::ResolvedSecret;
use unleash_connectors::{
    BoxFuture, ClientProfile, ConnectorConfig, ConnectorError, ConnectorGrant, ConnectorProvider,
    ConnectorSecret, DEFAULT_AUTH_SESSION_TTL_MS, EndpointSecurityPolicy, GoogleDriveConnector,
    HttpTimeouts, LoopbackCallbackListener, McpAccountProbeConfig, NotionConnector,
    OAuthAuthorizationConfig, OAuthTokenSet, OidcIdentityProbeInput, OidcJwkSet, OneDriveConnector,
    PkceAuthorizationSession, ProviderAccountObservation, SystemConnectorClock,
    ValidatedOidcIdentity, check_required_scopes, exchange_authorization_code, fetch_oidc_jwks,
    parse_scope_list, refresh_access_token, resolve_effective_client_profile,
    validate_oidc_id_token, validate_oidc_refresh_id_token, verify_mcp_account_probe,
    verify_oauth_callback,
};
use unleash_domain::{
    ActorId, AuthorityGeneration, ClockPort, CommandId, DaemonInstanceId, ProjectId, RequestId,
    Revision, SecretRef, Sha256Digest, TimestampMs,
};
use unleash_platform::{KeyringBackendKind, KeyringError, KeyringPort};
use unleash_store::connectors::{
    AttributedAccountVerification, CompleteOAuthConnectionRequest, ConnectionTerminationOutcome,
    ConnectorAccountRecord, ConnectorAccountState as StoreAccountState,
    ConnectorAccountTestOutcome, ConnectorClientProfile as StoreClientProfile,
    ConnectorCommandContext, ConnectorProviderKind as StoreProviderKind,
    PrincipalSubjectType as StoreSubjectType, ProviderPrincipalBinding as StorePrincipalBinding,
    RecordConnectionIdentityMismatchRequest, TerminateAccountConnectionRequest,
};
use unleash_store::{AlertSeverity, NewAlertSpec, StoreError, UnleashStore};
use zeroize::{Zeroize, Zeroizing};

use crate::broker_activity::BrokerActivityGuard;
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};

const TOKEN_REFRESH_SKEW_MS: i64 = 30_000;
const CANCEL_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Configuration `OAuth` 2.0 `PKCE` + `OIDC` et endpoint documentaire d'un client de connecteur
/// (`FUN-006`, `Q-08`).
#[derive(Clone)]
pub struct ConnectorOAuthClientConfig {
    /// Identifiant client public (`client_id` non vide).
    pub client_id: String,
    /// Identifiant additionnel non confidentiel (ex. Desktop `public_client_credential` Google).
    pub public_client_credential: Option<ConnectorSecret>,
    /// URL d'autorisation OAuth du fournisseur.
    pub authorization_endpoint: String,
    /// URL d'échange / rafraîchissement de jetons OAuth.
    pub token_endpoint: String,
    /// URL `JWKS` pour valider cryptographiquement `id_token`.
    pub jwks_endpoint: Option<String>,
    /// Ensemble `JWKS` statique optionnel (tests hors ligne déterministes).
    pub static_jwks: Option<OidcJwkSet>,
    /// URL optionnelle du point d'accès OIDC `userinfo` pour vérifier l'identité active.
    pub userinfo_endpoint: Option<String>,
    /// URL de base de l'API documentaire (`.../drive/v3` ou `.../v1.0`).
    pub api_base_url: String,
    /// Émetteur OIDC attendu explicite (par défaut : Google / Microsoft multilocataire `{tid}`).
    pub expected_issuer: Option<String>,
    /// Politique de sécurité réseau (`StrictHttps` en production, `LoopbackHttpForTest` en test).
    pub security_policy: EndpointSecurityPolicy,
    /// Délais HTTP bornés.
    pub timeouts: HttpTimeouts,
}

impl fmt::Debug for ConnectorOAuthClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectorOAuthClientConfig")
            .field("client_id", &self.client_id)
            .field("public_client_credential", &self.public_client_credential)
            .field("authorization_endpoint", &self.authorization_endpoint)
            .field("token_endpoint", &self.token_endpoint)
            .field("jwks_endpoint", &self.jwks_endpoint)
            .field("has_static_jwks", &self.static_jwks.is_some())
            .field("userinfo_endpoint", &self.userinfo_endpoint)
            .field("api_base_url", &self.api_base_url)
            .field("expected_issuer", &self.expected_issuer)
            .field("security_policy", &self.security_policy)
            .field("timeouts", &self.timeouts)
            .finish()
    }
}

/// Configuration d'accès HTTP à l'API REST Notion v1 pour `TestConnectorAccount` (`SEC-004`).
#[derive(Debug, Clone)]
pub struct NotionConnectorEndpointConfig {
    /// URL de base de l'API Notion REST v1 (défaut : `https://api.notion.com/v1`).
    pub api_base_url: String,
    /// En-tête `Notion-Version` épinglé.
    pub notion_version: String,
    /// Politique de sécurité réseau des endpoints.
    pub security_policy: EndpointSecurityPolicy,
    /// Délais HTTP bornés.
    pub timeouts: HttpTimeouts,
}

impl Default for NotionConnectorEndpointConfig {
    fn default() -> Self {
        Self {
            api_base_url: "https://api.notion.com/v1".to_owned(),
            notion_version: "2022-06-28".to_owned(),
            security_policy: EndpointSecurityPolicy::StrictHttps,
            timeouts: HttpTimeouts::default(),
        }
    }
}

/// Verdict attribué retourné par [`ConnectorVerificationPort::verify_account`] (`SEC-004`).
#[derive(Debug, Clone)]
pub struct AccountVerificationVerdict {
    /// Verdict normalisé pour enregistrement durable dans `connector_accounts`.
    pub outcome: ConnectorAccountTestOutcome,
    /// Preuve distante attribuée (obligatoire lorsque `outcome == Active`).
    pub verification: Option<AttributedAccountVerification>,
    /// Détail diagnostique non sensible éventuel.
    pub detail: Option<String>,
}

/// Contexte immuable transmis à [`ConnectorVerificationPort::verify_account`].
#[derive(Clone)]
pub struct VerificationAccountInput {
    /// Enregistrement durable courant du compte connecteur.
    pub account: ConnectorAccountRecord,
    /// Référence opaque dans `secret_references` (si présente).
    pub opaque_secret_ref: Option<String>,
    /// Statut durable dans `secret_references` (si présent).
    pub secret_status: Option<String>,
    /// Coffre OS configuré sur le daemon pour résoudre les secrets au dispatch.
    pub keyring: Arc<dyn KeyringPort>,
    /// Runtime connecteur du daemon (endpoints et cache mémoire d'`access_token`).
    pub(crate) runtime: Arc<ConnectorRuntimeRegistry>,
    /// Détail d'authentification demandé par l'appelant (ex. `auth_mode`).
    pub detail_hint: Option<String>,
}

impl fmt::Debug for VerificationAccountInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerificationAccountInput")
            .field("account_id", &self.account.connector_account_id)
            .field("provider_kind", &self.account.provider_kind)
            .field("state", &self.account.state)
            .field("secret_status", &self.secret_status)
            .field("detail_hint", &self.detail_hint)
            .finish_non_exhaustive()
    }
}

/// Port asynchrone de vérification distante attribuée d'un compte connecteur (`SEC-004`).
pub trait ConnectorVerificationPort: Send + Sync {
    /// Résout le secret depuis [`KeyringPort`] et interroge le fournisseur distant afin
    /// d'attribuer l'identité et les scopes avant toute activation.
    fn verify_account<'a>(
        &'a self,
        input: &'a VerificationAccountInput,
    ) -> BoxFuture<'a, AccountVerificationVerdict>;
}

/// Adaptateur nominal exécutant la vérification attribuée via `unleash-connectors` + `KeyringPort`.
#[derive(Debug, Default)]
pub struct DefaultConnectorVerificationPort;

impl ConnectorVerificationPort for DefaultConnectorVerificationPort {
    fn verify_account<'a>(
        &'a self,
        input: &'a VerificationAccountInput,
    ) -> BoxFuture<'a, AccountVerificationVerdict> {
        Box::pin(verify_account_with_runtime(input))
    }
}

/// Configuration runtime des adaptateurs de connecteurs OAuth / API du daemon (`FUN-006`, `SEC-004`).
///
/// En l'absence de profil officiel injecté à la compilation ou de configuration explicite,
/// `ovpt_official` échoue de manière fermée (`InvalidConfiguration`, jamais d'identifiant vide
/// ni de port `0`) et les sondes non configurées demeurent en `AccessUnverified`.
#[derive(Clone)]
pub struct ConnectorRuntimeConfig {
    /// Client officiel OVPT pour Google Drive (profil signé à la compilation ou double de test).
    pub official_google: Option<ConnectorOAuthClientConfig>,
    /// Client officiel OVPT pour Microsoft `OneDrive` / Graph.
    pub official_microsoft: Option<ConnectorOAuthClientConfig>,
    /// Clients `bring_your_own` indexés par `profile_ref` pour Google Drive.
    pub byo_google: BTreeMap<String, ConnectorOAuthClientConfig>,
    /// Clients `bring_your_own` indexés par `profile_ref` pour Microsoft `OneDrive`.
    pub byo_microsoft: BTreeMap<String, ConnectorOAuthClientConfig>,
    /// Référence BYO explicite de repli lorsque `ovpt_official` est absent (`T-F013-007`).
    pub default_byo_profile_ref: Option<String>,
    /// Configuration de l'endpoint Notion REST v1.
    pub notion: NotionConnectorEndpointConfig,
    /// Sonde HTTP d'attribution pour le fournisseur `Mcp` (`None` = non vérifiable -> `AccessUnverified`).
    pub mcp_probe: Option<McpAccountProbeConfig>,
    /// Durée de vie maximale d'une session PKCE loopback en attente (`<= 10 min`).
    pub oauth_session_ttl: Duration,
    /// Tolérance d'horloge `OIDC` en secondes pour `exp`/`nbf`.
    pub clock_skew_secs: u64,
    /// Port injectable de vérification distante des comptes (`TestConnectorAccount`).
    pub verification_port: Option<Arc<dyn ConnectorVerificationPort>>,
    /// Adaptateurs documentaires injectables par fournisseur (`ASTRA-141`, `ASTRA-142`).
    pub document_connectors:
        BTreeMap<ConnectorProvider, Arc<dyn unleash_connectors::DocumentConnector>>,
}

impl fmt::Debug for ConnectorRuntimeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectorRuntimeConfig")
            .field("has_official_google", &self.official_google.is_some())
            .field("has_official_microsoft", &self.official_microsoft.is_some())
            .field("byo_google_count", &self.byo_google.len())
            .field("byo_microsoft_count", &self.byo_microsoft.len())
            .field("default_byo_profile_ref", &self.default_byo_profile_ref)
            .field("notion", &self.notion)
            .field("has_mcp_probe", &self.mcp_probe.is_some())
            .field("oauth_session_ttl", &self.oauth_session_ttl)
            .field("clock_skew_secs", &self.clock_skew_secs)
            .field("document_connectors_count", &self.document_connectors.len())
            .finish_non_exhaustive()
    }
}

impl Default for ConnectorRuntimeConfig {
    fn default() -> Self {
        Self {
            official_google: compile_time_official_google_client(),
            official_microsoft: compile_time_official_microsoft_client(),
            byo_google: BTreeMap::new(),
            byo_microsoft: BTreeMap::new(),
            default_byo_profile_ref: None,
            notion: NotionConnectorEndpointConfig::default(),
            mcp_probe: None,
            oauth_session_ttl: Duration::from_millis(
                u64::try_from(DEFAULT_AUTH_SESSION_TTL_MS).unwrap_or(600_000),
            ),
            clock_skew_secs: 60,
            verification_port: None,
            document_connectors: BTreeMap::new(),
        }
    }
}

fn compile_time_official_google_client() -> Option<ConnectorOAuthClientConfig> {
    let client_id = option_env!("UNLEASH_OVPT_OFFICIAL_GOOGLE_CLIENT_ID")?
        .trim()
        .to_owned();
    if client_id.is_empty() {
        return None;
    }
    let public_client_credential = option_env!("UNLEASH_OVPT_OFFICIAL_GOOGLE_PUBLIC_CREDENTIAL")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ConnectorSecret::new);
    Some(ConnectorOAuthClientConfig {
        client_id,
        public_client_credential,
        authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
        token_endpoint: "https://oauth2.googleapis.com/token".to_owned(),
        jwks_endpoint: Some("https://www.googleapis.com/oauth2/v3/certs".to_owned()),
        static_jwks: None,
        userinfo_endpoint: Some("https://openidconnect.googleapis.com/v1/userinfo".to_owned()),
        api_base_url: "https://www.googleapis.com/drive/v3".to_owned(),
        expected_issuer: None,
        security_policy: EndpointSecurityPolicy::StrictHttps,
        timeouts: HttpTimeouts::default(),
    })
}

fn compile_time_official_microsoft_client() -> Option<ConnectorOAuthClientConfig> {
    let client_id = option_env!("UNLEASH_OVPT_OFFICIAL_MICROSOFT_CLIENT_ID")?
        .trim()
        .to_owned();
    if client_id.is_empty() {
        return None;
    }
    Some(ConnectorOAuthClientConfig {
        client_id,
        public_client_credential: None,
        authorization_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
            .to_owned(),
        token_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/token".to_owned(),
        jwks_endpoint: Some(
            "https://login.microsoftonline.com/common/discovery/v2.0/keys".to_owned(),
        ),
        static_jwks: None,
        userinfo_endpoint: Some("https://graph.microsoft.com/oidc/userinfo".to_owned()),
        api_base_url: "https://graph.microsoft.com/v1.0".to_owned(),
        expected_issuer: None,
        security_policy: EndpointSecurityPolicy::StrictHttps,
        timeouts: HttpTimeouts::default(),
    })
}

type RuntimeKey = (DaemonInstanceId, AuthorityGeneration);

static RUNTIME_REGISTRIES: LazyLock<StdMutex<HashMap<RuntimeKey, Arc<ConnectorRuntimeRegistry>>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

struct CachedAccessToken {
    access_token: ConnectorSecret,
    expires_at_ms: Option<TimestampMs>,
    observed_scopes: Vec<String>,
    verified_oidc_identity: Option<ValidatedOidcIdentity>,
}

impl Zeroize for CachedAccessToken {
    fn zeroize(&mut self) {
        self.access_token.zeroize();
        self.observed_scopes.clear();
    }
}

impl Drop for CachedAccessToken {
    fn drop(&mut self) {
        self.zeroize();
    }
}

struct InFlightPkceEntry {
    account_id: Option<String>,
    cancel_tx: watch::Sender<bool>,
    done_notify: Arc<Notify>,
    task: Option<JoinHandle<()>>,
}

/// État en mémoire strictement éphémère (zéro secret sur disque) des sessions PKCE actives
/// et des jetons `access_token` d'une instance daemon (`FUN-006`, `SEC-004`).
pub(crate) struct ConnectorRuntimeRegistry {
    pub(crate) config: ConnectorRuntimeConfig,
    in_flight_pkce: AsyncMutex<HashMap<String, InFlightPkceEntry>>,
    access_tokens: StdMutex<HashMap<(String, u64), CachedAccessToken>>,
    watch_locks: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    account_rate_limit_until_ms: StdMutex<HashMap<String, i64>>,
}

impl ConnectorRuntimeRegistry {
    fn new(config: ConnectorRuntimeConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            in_flight_pkce: AsyncMutex::new(HashMap::new()),
            access_tokens: StdMutex::new(HashMap::new()),
            watch_locks: StdMutex::new(HashMap::new()),
            account_rate_limit_until_ms: StdMutex::new(HashMap::new()),
        })
    }

    pub(crate) fn verification_port(&self) -> Arc<dyn ConnectorVerificationPort> {
        self.config
            .verification_port
            .clone()
            .unwrap_or_else(|| Arc::new(DefaultConnectorVerificationPort))
    }

    pub(crate) fn document_connector_for(
        &self,
        kind: StoreProviderKind,
    ) -> Option<Arc<dyn unleash_connectors::DocumentConnector>> {
        let provider = store_provider_to_connector_provider(kind)?;
        self.config.document_connectors.get(&provider).cloned()
    }

    fn watch_lock(&self, watch_id: &str) -> Arc<AsyncMutex<()>> {
        let mut guard = self
            .watch_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .entry(watch_id.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn is_account_rate_limited(&self, account_id: &str, now_ms: TimestampMs) -> bool {
        let guard = self
            .account_rate_limit_until_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .get(account_id)
            .is_some_and(|until| now_ms.as_i64() < *until)
    }

    fn set_account_rate_limit(&self, account_id: &str, until_ms: i64) {
        let mut guard = self
            .account_rate_limit_until_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .entry(account_id.to_owned())
            .and_modify(|cur| *cur = (*cur).max(until_ms))
            .or_insert(until_ms);
    }

    fn cache_access_token(
        &self,
        account_id: &str,
        auth_generation: u64,
        cached: CachedAccessToken,
    ) {
        let mut guard = self
            .access_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.insert((account_id.to_owned(), auth_generation), cached);
    }

    pub(crate) fn get_valid_cached_token(
        &self,
        account_id: &str,
        auth_generation: u64,
        now_ms: TimestampMs,
    ) -> Option<(ConnectorSecret, Vec<String>, Option<ValidatedOidcIdentity>)> {
        let guard = self
            .access_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = guard.get(&(account_id.to_owned(), auth_generation))?;
        if let Some(exp) = entry.expires_at_ms
            && now_ms.as_i64().saturating_add(TOKEN_REFRESH_SKEW_MS) >= exp.as_i64()
        {
            return None;
        }
        Some((
            entry.access_token.clone(),
            entry.observed_scopes.clone(),
            entry.verified_oidc_identity.clone(),
        ))
    }

    pub(crate) fn evict_account_tokens(&self, account_id: &str) {
        let mut guard = self
            .access_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.retain(|(acc, _), entry| {
            let keep = acc != account_id;
            if !keep {
                entry.access_token.zeroize();
            }
            keep
        });
    }

    fn clear_all_tokens(&self) {
        let mut guard = self
            .access_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (_, mut entry) in guard.drain() {
            entry.zeroize();
        }
    }

    pub(crate) async fn spawn_in_flight<F>(
        &self,
        connection_id: String,
        account_id: Option<String>,
        cancel_tx: watch::Sender<bool>,
        done_notify: Arc<Notify>,
        fut: F,
    ) where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let previous = {
            let mut guard = self.in_flight_pkce.lock().await;
            let task = tokio::spawn(fut);
            guard.insert(
                connection_id,
                InFlightPkceEntry {
                    account_id,
                    cancel_tx,
                    done_notify,
                    task: Some(task),
                },
            )
        };
        if let Some(prev) = previous {
            abort_in_flight_entry(prev).await;
        }
    }

    pub(crate) async fn finish_in_flight(
        &self,
        connection_id: &str,
        cancel_tx: &watch::Sender<bool>,
    ) {
        let mut guard = self.in_flight_pkce.lock().await;
        let should_remove = guard
            .get(connection_id)
            .is_some_and(|entry| entry.cancel_tx.same_channel(cancel_tx));
        if should_remove {
            guard.remove(connection_id);
        }
    }

    pub(crate) async fn cancel_connection(&self, connection_id: &str) {
        let removed = {
            let mut guard = self.in_flight_pkce.lock().await;
            guard.remove(connection_id)
        };
        if let Some(entry) = removed {
            abort_in_flight_entry(entry).await;
        }
    }

    pub(crate) async fn cancel_account_connections(&self, account_id: &str) {
        let matching: Vec<InFlightPkceEntry> = {
            let mut guard = self.in_flight_pkce.lock().await;
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, entry)| entry.account_id.as_deref() == Some(account_id))
                .map(|(cid, _)| cid.clone())
                .collect();
            let mut out = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some(entry) = guard.remove(&key) {
                    out.push(entry);
                }
            }
            out
        };
        for entry in matching {
            abort_in_flight_entry(entry).await;
        }
    }

    async fn shutdown_all(&self) {
        self.clear_all_tokens();
        let entries: Vec<InFlightPkceEntry> = {
            let mut guard = self.in_flight_pkce.lock().await;
            guard.drain().map(|(_, entry)| entry).collect()
        };
        for entry in entries {
            abort_in_flight_entry(entry).await;
        }
    }
}

async fn abort_in_flight_entry(mut entry: InFlightPkceEntry) {
    let notified = entry.done_notify.notified();
    let _ = entry.cancel_tx.send(true);
    let _ = tokio::time::timeout(CANCEL_WAIT_TIMEOUT, notified).await;
    if let Some(handle) = entry.task.take() {
        if handle.is_finished() {
            let _ = handle.await;
        } else {
            handle.abort();
            let _ = handle.await;
        }
    }
}

/// Enregistre la configuration runtime connecteurs pour l'instance daemon démarrée.
pub(crate) fn register_runtime(state: &DaemonRuntimeState, config: &ConnectorRuntimeConfig) {
    let reg = ConnectorRuntimeRegistry::new(config.clone());
    let mut guard = RUNTIME_REGISTRIES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard.insert((state.daemon_instance_id, state.authority_generation), reg);
}

/// Récupère le registre runtime connecteurs de `state`, ou un registre par défaut fail-closed.
pub(crate) fn runtime_for_state(state: &DaemonRuntimeState) -> Arc<ConnectorRuntimeRegistry> {
    let guard = RUNTIME_REGISTRIES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard
        .get(&(state.daemon_instance_id, state.authority_generation))
        .cloned()
        .unwrap_or_else(|| ConnectorRuntimeRegistry::new(ConnectorRuntimeConfig::default()))
}

/// Annule et nettoie toutes les sessions PKCE actives et jetons en mémoire lors de l'arrêt du daemon.
pub(crate) async fn shutdown_runtime(
    daemon_instance_id: DaemonInstanceId,
    authority_generation: AuthorityGeneration,
) {
    let removed = {
        let mut guard = RUNTIME_REGISTRIES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.remove(&(daemon_instance_id, authority_generation))
    };
    if let Some(reg) = removed {
        reg.shutdown_all().await;
    }
}

/// Résolution validée d'un client OAuth PKCE (`FUN-006`).
pub(crate) struct ResolvedOAuthSetup {
    pub(crate) connectors_provider: ConnectorProvider,
    pub(crate) effective_client_profile: StoreClientProfile,
    pub(crate) effective_profile_ref: Option<String>,
    pub(crate) client: ConnectorOAuthClientConfig,
    pub(crate) auth_scopes: Vec<String>,
    pub(crate) required_scopes: Vec<String>,
}

fn invalid_rule_err(message: impl Into<String>) -> StoreError {
    StoreError::InvalidArgument {
        reason: Some(unleash_protocol::ReasonCode::InvalidRuleParameters),
        message: message.into(),
    }
}

fn connector_err_to_config_store_err(err: &ConnectorError) -> StoreError {
    invalid_rule_err(err.to_string())
}

fn resolve_pkce_client_config(
    config: &ConnectorRuntimeConfig,
    official_opt: Option<&ConnectorOAuthClientConfig>,
    byo_map: &BTreeMap<String, ConnectorOAuthClientConfig>,
    requested_profile: StoreClientProfile,
    requested_profile_ref: Option<&str>,
) -> Result<
    (
        StoreClientProfile,
        Option<String>,
        ConnectorOAuthClientConfig,
    ),
    StoreError,
> {
    let fallback_ref = config.default_byo_profile_ref.as_deref().unwrap_or("");
    match requested_profile {
        StoreClientProfile::OvptOfficial => {
            let official_id = official_opt
                .map(|c| c.client_id.as_str())
                .filter(|s| !s.trim().is_empty());
            let fallback_byo_cfg = official_id.is_none().then(|| {
                let target_ref = requested_profile_ref
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!fallback_ref.trim().is_empty()).then_some(fallback_ref));
                target_ref.and_then(|r| byo_map.get(r).map(|c| (r, c)))
            });
            let (byo_ref_name, byo_id) = match fallback_byo_cfg.flatten() {
                Some((r, c)) => (r, Some(c.client_id.as_str())),
                None => ("", None),
            };
            let (effective, resolved_client_id) = resolve_effective_client_profile(
                &ClientProfile::OvptOfficial,
                official_id,
                byo_id,
                byo_ref_name,
            )
            .map_err(|err| connector_err_to_config_store_err(&err))?;
            match effective {
                ClientProfile::OvptOfficial => {
                    let mut cfg = official_opt
                        .cloned()
                        .ok_or_else(|| invalid_rule_err("profil client OAuth officiel absent"))?;
                    cfg.client_id = resolved_client_id;
                    Ok((StoreClientProfile::OvptOfficial, None, cfg))
                }
                ClientProfile::BringYourOwn { profile_ref } => {
                    let mut cfg = byo_map.get(&profile_ref).cloned().ok_or_else(|| {
                        invalid_rule_err("profil client bring_your_own introuvable")
                    })?;
                    cfg.client_id = resolved_client_id;
                    Ok((StoreClientProfile::BringYourOwn, Some(profile_ref), cfg))
                }
            }
        }
        StoreClientProfile::BringYourOwn => {
            let profile_ref = requested_profile_ref
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    invalid_rule_err("client_profile=bring_your_own exige un profile_ref non vide")
                })?;
            let byo_cfg = byo_map.get(profile_ref).cloned().ok_or_else(|| {
                invalid_rule_err("configuration client OAuth bring_your_own absente")
            })?;
            let (_, resolved_client_id) = resolve_effective_client_profile(
                &ClientProfile::BringYourOwn {
                    profile_ref: profile_ref.to_owned(),
                },
                None,
                Some(&byo_cfg.client_id),
                profile_ref,
            )
            .map_err(|err| connector_err_to_config_store_err(&err))?;
            let mut cfg = byo_cfg;
            cfg.client_id = resolved_client_id;
            Ok((
                StoreClientProfile::BringYourOwn,
                Some(profile_ref.to_owned()),
                cfg,
            ))
        }
        StoreClientProfile::InternalToken => Err(invalid_rule_err(
            "internal_token est incompatible avec OAuth PKCE",
        )),
    }
}

/// Résout et valide strictement la configuration OAuth PKCE (aucun repli fictif client vide/port 0).
pub(crate) fn resolve_pkce_oauth_setup(
    config: &ConnectorRuntimeConfig,
    provider: StoreProviderKind,
    requested_profile: StoreClientProfile,
    requested_profile_ref: Option<&str>,
    requested_scopes: &[String],
) -> Result<ResolvedOAuthSetup, StoreError> {
    let (connectors_provider, official_opt, byo_map) = match provider {
        StoreProviderKind::GoogleDrive => (
            ConnectorProvider::GoogleDrive,
            config.official_google.as_ref(),
            &config.byo_google,
        ),
        StoreProviderKind::MicrosoftGraph => (
            ConnectorProvider::OneDrive,
            config.official_microsoft.as_ref(),
            &config.byo_microsoft,
        ),
        StoreProviderKind::Notion | StoreProviderKind::Mcp => {
            return Err(invalid_rule_err(
                "ce fournisseur n'utilise pas OAuth PKCE (utiliser secret_ref_id)",
            ));
        }
    };

    if requested_scopes.is_empty() || requested_scopes.iter().any(|s| s.trim().is_empty()) {
        return Err(invalid_rule_err(
            "ConnectAccount PKCE exige au moins un scope non vide dans requested_scopes",
        ));
    }

    let (resolved_profile, effective_profile_ref, client_cfg) = resolve_pkce_client_config(
        config,
        official_opt,
        byo_map,
        requested_profile,
        requested_profile_ref,
    )?;

    validate_oauth_client_endpoints(&client_cfg)?;

    let mut auth_scopes: Vec<String> = requested_scopes
        .iter()
        .map(|s| s.trim().to_owned())
        .collect();
    if !auth_scopes.iter().any(|s| s == "openid") {
        auth_scopes.insert(0, "openid".to_owned());
    }
    if connectors_provider == ConnectorProvider::OneDrive
        && !auth_scopes.iter().any(|s| s == "offline_access")
    {
        auth_scopes.push("offline_access".to_owned());
    }

    Ok(ResolvedOAuthSetup {
        connectors_provider,
        effective_client_profile: resolved_profile,
        effective_profile_ref,
        client: client_cfg,
        auth_scopes,
        required_scopes: requested_scopes
            .iter()
            .map(|s| s.trim().to_owned())
            .collect(),
    })
}

fn validate_oauth_client_endpoints(client: &ConnectorOAuthClientConfig) -> Result<(), StoreError> {
    if client.client_id.trim().is_empty() {
        return Err(invalid_rule_err("client_id OAuth obligatoire"));
    }
    client
        .security_policy
        .validate_url(&client.authorization_endpoint)
        .map_err(|e| connector_err_to_config_store_err(&e))?;
    client
        .security_policy
        .validate_url(&client.token_endpoint)
        .map_err(|e| connector_err_to_config_store_err(&e))?;
    client
        .security_policy
        .validate_url(&client.api_base_url)
        .map_err(|e| connector_err_to_config_store_err(&e))?;
    if let Some(ref userinfo) = client.userinfo_endpoint {
        client
            .security_policy
            .validate_url(userinfo)
            .map_err(|e| connector_err_to_config_store_err(&e))?;
    }
    if let Some(ref jwks) = client.jwks_endpoint {
        client
            .security_policy
            .validate_url(jwks)
            .map_err(|e| connector_err_to_config_store_err(&e))?;
    } else if client.static_jwks.is_none() {
        return Err(invalid_rule_err(
            "jwks_endpoint ou static_jwks obligatoire pour valider l'id_token OIDC",
        ));
    }
    Ok(())
}

/// Convertit un [`OAuthAuthorizationConfig`] depuis une configuration client et un `redirect_uri`.
pub(crate) fn to_oauth_authorization_config(
    provider: ConnectorProvider,
    profile: StoreClientProfile,
    profile_ref: Option<&str>,
    client: &ConnectorOAuthClientConfig,
    redirect_uri: &str,
    scopes: Vec<String>,
) -> OAuthAuthorizationConfig {
    let client_profile = match profile {
        StoreClientProfile::OvptOfficial => ClientProfile::OvptOfficial,
        StoreClientProfile::BringYourOwn | StoreClientProfile::InternalToken => {
            ClientProfile::BringYourOwn {
                profile_ref: profile_ref.unwrap_or("byo").to_owned(),
            }
        }
    };
    OAuthAuthorizationConfig {
        provider,
        client_profile,
        client_id: client.client_id.clone(),
        public_client_credential: client.public_client_credential.clone(),
        authorization_endpoint: client.authorization_endpoint.clone(),
        token_endpoint: client.token_endpoint.clone(),
        redirect_uri: redirect_uri.to_owned(),
        scopes,
        security_policy: client.security_policy,
        timeouts: client.timeouts,
    }
}

/// Convertit une liaison `unleash-connectors` en liaison `unleash-store` canonique et calcule son
/// digest `RFC 8785` côté store (`provider_kind` + `principal_issuer`).
pub(crate) fn to_store_binding(
    binding: &unleash_connectors::ProviderPrincipalBinding,
) -> Result<(StoreProviderKind, StorePrincipalBinding, Sha256Digest), StoreError> {
    let store_provider = match binding.provider {
        ConnectorProvider::GoogleDrive => StoreProviderKind::GoogleDrive,
        ConnectorProvider::OneDrive => StoreProviderKind::MicrosoftGraph,
        ConnectorProvider::Notion => StoreProviderKind::Notion,
    };
    let subject_type = match binding.subject_type {
        unleash_connectors::PrincipalSubjectType::User => StoreSubjectType::User,
        unleash_connectors::PrincipalSubjectType::Integration => StoreSubjectType::Integration,
        unleash_connectors::PrincipalSubjectType::Service => StoreSubjectType::Service,
    };
    let store_binding = StorePrincipalBinding {
        principal_issuer: binding.issuer.clone(),
        principal_subject_type: subject_type,
        principal_subject_id: binding.subject_id.clone(),
        tenant_or_workspace_id: binding.tenant_or_workspace_id.clone(),
    };
    let digest = store_binding.compute_binding_digest(store_provider)?;
    Ok((store_provider, store_binding, digest))
}

/// Paramètres de la tâche d'attente et de finalisation d'une session PKCE en vol (`FUN-006`).
pub(crate) struct PkceCallbackTaskParams {
    pub(crate) state: Weak<DaemonRuntimeState>,
    pub(crate) registry: Arc<ConnectorRuntimeRegistry>,
    pub(crate) broker_guard: Option<BrokerActivityGuard>,
    pub(crate) connection_id: String,
    pub(crate) expected_conn_rev: Revision,
    pub(crate) target_account_id: String,
    pub(crate) is_reconnect: bool,
    pub(crate) oauth_cfg: OAuthAuthorizationConfig,
    pub(crate) client_cfg: ConnectorOAuthClientConfig,
    pub(crate) required_scopes: Vec<String>,
    pub(crate) listener: LoopbackCallbackListener,
    pub(crate) pkce_session: PkceAuthorizationSession,
    pub(crate) ttl_ms: i64,
    pub(crate) actor_id: ActorId,
    pub(crate) authority_generation: AuthorityGeneration,
    pub(crate) cancel_rx: watch::Receiver<bool>,
    pub(crate) cancel_tx: watch::Sender<bool>,
    pub(crate) drain_rx: watch::Receiver<bool>,
    pub(crate) done_notify: Arc<Notify>,
}

/// Exécute la boucle asynchrone d'attente callback loopback -> échange PKCE -> OIDC -> keyring -> `SQLite`.
pub(crate) async fn run_pkce_callback_task(params: PkceCallbackTaskParams) {
    enum WaitOutcome {
        Callback(Result<String, ConnectorError>),
        Cancelled,
        Draining,
    }

    let PkceCallbackTaskParams {
        state: weak_state,
        registry,
        broker_guard,
        connection_id,
        expected_conn_rev,
        target_account_id,
        is_reconnect,
        oauth_cfg,
        client_cfg,
        required_scopes,
        listener,
        mut pkce_session,
        ttl_ms,
        actor_id,
        authority_generation,
        mut cancel_rx,
        cancel_tx,
        mut drain_rx,
        done_notify,
    } = params;

    let wait_timeout = Duration::from_millis(u64::try_from(ttl_ms.max(1)).unwrap_or(600_000));
    let wait_outcome = tokio::select! {
        biased;
        _ = cancel_rx.wait_for(|&c| c) => WaitOutcome::Cancelled,
        _ = drain_rx.wait_for(|&d| d) => WaitOutcome::Draining,
        res = listener.await_verified_callback(pkce_session.state(), wait_timeout) => WaitOutcome::Callback(res),
    };

    match wait_outcome {
        WaitOutcome::Cancelled | WaitOutcome::Draining => {
            pkce_session.zeroize_secrets();
        }
        WaitOutcome::Callback(Err(err)) => {
            let now_ms = SystemConnectorClock.now_ms();
            let expired = now_ms.as_i64() >= pkce_session.expires_at_ms().as_i64();
            pkce_session.zeroize_secrets();
            let outcome = if expired {
                ConnectionTerminationOutcome::Expired
            } else {
                ConnectionTerminationOutcome::Failed
            };
            let reason_code = if expired {
                "oauth_session_expired".to_owned()
            } else {
                format!("oauth_callback_failed:{}", err.reason_code().as_str())
            };
            terminate_connection_async(
                &weak_state,
                &actor_id,
                authority_generation,
                &connection_id,
                expected_conn_rev,
                outcome,
                Some(reason_code),
            )
            .await;
        }
        WaitOutcome::Callback(Ok(callback_url)) => {
            if *cancel_rx.borrow() || *drain_rx.borrow() {
                pkce_session.zeroize_secrets();
            } else {
                process_verified_callback(
                    &weak_state,
                    &registry,
                    &connection_id,
                    expected_conn_rev,
                    &target_account_id,
                    is_reconnect,
                    &oauth_cfg,
                    &client_cfg,
                    &required_scopes,
                    &mut pkce_session,
                    &callback_url,
                    &actor_id,
                    authority_generation,
                    &mut cancel_rx,
                    &mut drain_rx,
                )
                .await;
                pkce_session.zeroize_secrets();
            }
        }
    }

    registry.finish_in_flight(&connection_id, &cancel_tx).await;
    drop(broker_guard);
    done_notify.notify_waiters();
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Orchestration séquentielle callback -> token exchange -> OIDC -> Keyring -> SQLite"
)]
async fn process_verified_callback(
    weak_state: &Weak<DaemonRuntimeState>,
    registry: &Arc<ConnectorRuntimeRegistry>,
    connection_id: &str,
    expected_conn_rev: Revision,
    target_account_id: &str,
    is_reconnect: bool,
    oauth_cfg: &OAuthAuthorizationConfig,
    client_cfg: &ConnectorOAuthClientConfig,
    required_scopes: &[String],
    pkce_session: &mut PkceAuthorizationSession,
    callback_url: &str,
    actor_id: &ActorId,
    authority_generation: AuthorityGeneration,
    cancel_rx: &mut watch::Receiver<bool>,
    drain_rx: &mut watch::Receiver<bool>,
) {
    let now_ms = SystemConnectorClock.now_ms();
    let Ok(code) = verify_oauth_callback(pkce_session, callback_url, now_ms) else {
        let reason = unleash_connectors::oauth_error_from_callback_url(callback_url)
            .unwrap_or_else(|| "oauth_callback_rejected".to_owned());
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some(reason),
        )
        .await;
        return;
    };

    let expected_nonce = Zeroizing::new(pkce_session.nonce().to_owned());
    let exchanged = tokio::select! {
        biased;
        _ = cancel_rx.wait_for(|&c| c) => return,
        _ = drain_rx.wait_for(|&d| d) => return,
        res = exchange_authorization_code(oauth_cfg, pkce_session, &code, now_ms) => res,
    };
    let Ok(mut token_set) = exchanged else {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("oauth_token_exchange_failed".to_owned()),
        )
        .await;
        return;
    };

    let mut granted_scopes = match token_set.scope.as_deref() {
        Some(raw) => {
            let Ok(scopes) =
                check_required_scopes(oauth_cfg.provider, required_scopes, &parse_scope_list(raw))
            else {
                terminate_connection_async(
                    weak_state,
                    actor_id,
                    authority_generation,
                    connection_id,
                    expected_conn_rev,
                    ConnectionTerminationOutcome::Failed,
                    Some("oauth_scope_insufficient".to_owned()),
                )
                .await;
                return;
            };
            scopes
        }
        None => Vec::new(),
    };

    if granted_scopes.is_empty() {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("oauth_scope_missing".to_owned()),
        )
        .await;
        return;
    }

    let Some(id_token) = token_set.id_token.take() else {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("oidc_id_token_missing".to_owned()),
        )
        .await;
        return;
    };

    let Ok(jwks) = resolve_jwks(oauth_cfg.provider, client_cfg, now_ms).await else {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("oidc_jwks_unavailable".to_owned()),
        )
        .await;
        return;
    };

    let oidc_cfg = unleash_connectors::OidcValidationConfig {
        provider: oauth_cfg.provider,
        expected_audience: oauth_cfg.client_id.clone(),
        expected_nonce: expected_nonce.as_str().to_owned(),
        expected_issuer: client_cfg.expected_issuer.clone(),
        clock_skew_secs: registry.config.clock_skew_secs,
        now_ms,
    };
    let Ok(validated_identity) = validate_oidc_id_token(&id_token, &jwks, &oidc_cfg) else {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("oidc_validation_failed".to_owned()),
        )
        .await;
        return;
    };

    let Some(refresh_token) = token_set.refresh_token.take().filter(|s| !s.is_empty()) else {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("oauth_refresh_token_missing".to_owned()),
        )
        .await;
        return;
    };

    if *cancel_rx.borrow() || *drain_rx.borrow() {
        return;
    }

    let Some(state) = weak_state.upgrade() else {
        return;
    };
    let Ok((store_provider, store_binding, binding_digest)) =
        to_store_binding(&validated_identity.binding)
    else {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("binding_canonicalization_failed".to_owned()),
        )
        .await;
        return;
    };

    // Inspecte le compte existant AVANT toute écriture au coffre OS (`R6`, `specs/connectors.md:69`).
    let existing_opt = {
        let store = Arc::clone(&state.store);
        let acc_id = target_account_id.to_owned();
        let res = tokio::task::spawn_blocking(move || match store.get_connector_account(&acc_id) {
            Ok(acc) => Ok(Some(acc)),
            Err(StoreError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        })
        .await;
        match res {
            Ok(Ok(opt)) => opt,
            _ => return,
        }
    };

    if is_reconnect && existing_opt.is_none() {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("connector_account_not_found".to_owned()),
        )
        .await;
        return;
    }

    if let Some(ref existing) = existing_opt {
        let expected_digest = existing.binding_digest.as_str();
        let observed_digest = binding_digest.as_prefixed_str();
        if existing.provider_kind != store_provider
            || existing.principal_binding != store_binding
            || expected_digest != observed_digest
        {
            record_identity_mismatch_async(
                &state,
                actor_id,
                authority_generation,
                connection_id,
                expected_conn_rev,
                existing,
                &store_provider,
                &store_binding,
            )
            .await;
            return;
        }
    }

    let expected_account_revision = existing_opt.as_ref().map(|a| a.revision);
    let next_auth_gen = existing_opt
        .as_ref()
        .map_or(1, |a| a.auth_generation.saturating_add(1));
    let secret_ref_id = format!("sec-conn-{target_account_id}-g{next_auth_gen}");
    let opaque_secret_ref =
        format!("keychain://ovpt/connectors/{target_account_id}/g{next_auth_gen}");
    let prev_secret_ref = read_account_secret_ref(&state.store, existing_opt.as_ref()).await;

    let keyring = Arc::clone(&state.provider_transport.keyring);
    let backend_kind = keyring_backend_db_str(keyring.backend_kind());
    let Ok(parsed_ref) = SecretRef::new(&opaque_secret_ref) else {
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some("invalid_secret_ref".to_owned()),
        )
        .await;
        return;
    };

    if let Err(kerr) =
        store_connector_secret_in_keyring(keyring.as_ref(), &parsed_ref, &refresh_token)
    {
        let code = match kerr {
            KeyringError::Locked => "secret_store_locked",
            KeyringError::AccessDenied { .. } => "secret_access_denied",
            _ => "secret_store_unavailable",
        };
        terminate_connection_async(
            weak_state,
            actor_id,
            authority_generation,
            connection_id,
            expected_conn_rev,
            ConnectionTerminationOutcome::Failed,
            Some(code.to_owned()),
        )
        .await;
        return;
    }

    let complete_req = CompleteOAuthConnectionRequest {
        command: synthetic_cmd_ctx(actor_id, authority_generation, &state),
        connection_id: connection_id.to_owned(),
        connector_account_id: target_account_id.to_owned(),
        expected_connection_revision: expected_conn_rev,
        expected_account_revision,
        principal_binding: store_binding,
        consented_scopes: std::mem::take(&mut granted_scopes),
        secret_ref_id: secret_ref_id.clone(),
        opaque_secret_ref,
        backend_kind: backend_kind.to_owned(),
    };
    let store = Arc::clone(&state.store);
    let commit_res =
        tokio::task::spawn_blocking(move || store.complete_oauth_connection(complete_req)).await;

    match commit_res {
        Ok(Ok(result)) => {
            let expires_at_ms = token_set.expires_in_secs.map(|secs| {
                TimestampMs::new(
                    now_ms
                        .as_i64()
                        .saturating_add(i64::try_from(secs).unwrap_or(3_600).saturating_mul(1_000)),
                )
            });
            let cached_scopes = result.account.consented_scopes.clone();
            registry.cache_access_token(
                target_account_id,
                result.account.auth_generation,
                CachedAccessToken {
                    access_token: token_set.access_token.clone(),
                    expires_at_ms,
                    observed_scopes: cached_scopes,
                    verified_oidc_identity: Some(validated_identity),
                },
            );
            if let Some((old_sec_id, old_ref, old_proj)) = prev_secret_ref
                && let Ok(parsed_old) = SecretRef::new(&old_ref)
            {
                let _ = purge_revoked_secret_in_keyring(
                    &state,
                    &old_sec_id,
                    &parsed_old,
                    old_proj,
                    None,
                )
                .await;
            }
            publish_receipt_events(&state, result.receipt_id).await;
        }
        _ => {
            // Annulation concurrente ou échec SQLite : nettoyer immédiatement le secret écrit.
            match keyring.delete(&parsed_ref) {
                Ok(()) | Err(KeyringError::NotFound) => {}
                Err(err) => {
                    tracing::error!(
                        secret_ref_id = %secret_ref_id,
                        error = %err,
                        "Échec suppression secret provisoire du trousseau après annulation/échec commit OAuth"
                    );
                }
            }
        }
    }
}

async fn resolve_jwks(
    provider: ConnectorProvider,
    client_cfg: &ConnectorOAuthClientConfig,
    now_ms: TimestampMs,
) -> Result<OidcJwkSet, ConnectorError> {
    if let Some(ref static_set) = client_cfg.static_jwks {
        return Ok(static_set.clone());
    }
    let jwks_url = client_cfg.jwks_endpoint.as_deref().ok_or_else(|| {
        ConnectorError::InvalidConfiguration {
            reason: "jwks_endpoint absent pour valider id_token".to_owned(),
        }
    })?;
    fetch_oidc_jwks(
        provider,
        jwks_url,
        client_cfg.security_policy,
        client_cfg.timeouts,
        now_ms,
    )
    .await
}

fn synthetic_cmd_ctx(
    actor_id: &ActorId,
    authority_generation: AuthorityGeneration,
    state: &DaemonRuntimeState,
) -> ConnectorCommandContext {
    let gen_id = state.store.config().id_generator.new_uuid();
    let req_id = state.store.config().id_generator.new_uuid();
    ConnectorCommandContext {
        actor_id: actor_id.clone(),
        command_id: CommandId::from_uuid(gen_id),
        request_id: RequestId::from_uuid(req_id),
        authority_generation,
    }
}

async fn publish_receipt_events(state: &DaemonRuntimeState, receipt_id: unleash_domain::ReceiptId) {
    use rusqlite::OptionalExtension as _;

    let store = Arc::clone(&state.store);
    let seq_res = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _| {
            let rid = receipt_id.to_string();
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT last_event_seq FROM command_receipts WHERE receipt_id = ?1",
                    [&rid],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM events WHERE causation_receipt_id = ?1",
                [&rid],
                |r| r.get(0),
            )?;
            Ok((seq, usize::try_from(count.max(1)).unwrap_or(1)))
        })
    })
    .await;
    if let Ok(Ok((Some(seq), num_events))) = seq_res
        && let Ok(seq_u64) = u64::try_from(seq)
    {
        publish_committed_events_ordered(state, state.stream_id, seq_u64, num_events, &[]).await;
    }
}

async fn terminate_connection_async(
    weak_state: &Weak<DaemonRuntimeState>,
    actor_id: &ActorId,
    authority_generation: AuthorityGeneration,
    connection_id: &str,
    expected_revision: Revision,
    outcome: ConnectionTerminationOutcome,
    failure_reason_code: Option<String>,
) {
    let Some(state) = weak_state.upgrade() else {
        return;
    };
    let req = TerminateAccountConnectionRequest {
        command: synthetic_cmd_ctx(actor_id, authority_generation, &state),
        connection_id: connection_id.to_owned(),
        expected_revision,
        outcome,
        failure_reason_code,
        remediation: None,
    };
    let store = Arc::clone(&state.store);
    if let Ok(Ok(res)) =
        tokio::task::spawn_blocking(move || store.terminate_account_connection(req)).await
    {
        publish_receipt_events(&state, res.receipt_id).await;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Transition atomique identity mismatch lors du callback OAuth R6"
)]
async fn record_identity_mismatch_async(
    state: &DaemonRuntimeState,
    actor_id: &ActorId,
    authority_generation: AuthorityGeneration,
    connection_id: &str,
    expected_connection_revision: Revision,
    existing: &ConnectorAccountRecord,
    observed_provider: &StoreProviderKind,
    observed: &StorePrincipalBinding,
) {
    let expected_summary = format!(
        "{}:{}:{}",
        existing.provider_kind.as_str(),
        existing.principal_binding.principal_issuer,
        existing.principal_binding.principal_subject_id
    );
    let observed_summary = format!(
        "{}:{}:{}",
        observed_provider.as_str(),
        observed.principal_issuer,
        observed.principal_subject_id
    );
    let req = RecordConnectionIdentityMismatchRequest {
        command: synthetic_cmd_ctx(actor_id, authority_generation, state),
        connection_id: connection_id.to_owned(),
        connector_account_id: existing.connector_account_id.clone(),
        expected_connection_revision,
        expected_principal_summary: expected_summary,
        observed_principal_summary: observed_summary,
    };
    let store = Arc::clone(&state.store);
    if let Ok(Ok(res)) =
        tokio::task::spawn_blocking(move || store.record_connection_identity_mismatch(req)).await
    {
        publish_receipt_events(state, res.receipt_id).await;
    }
}

async fn read_account_secret_ref(
    store: &Arc<UnleashStore>,
    existing: Option<&ConnectorAccountRecord>,
) -> Option<(String, String, Option<ProjectId>)> {
    let sec_id = existing.and_then(|a| a.secret_ref_id.clone())?;
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _| {
            let row: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT opaque_secret_ref, scope_kind, scope_id FROM secret_references WHERE secret_ref_id = ?1",
                    [&sec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .ok();
            Ok(row.map(|(opaque, sk, sid)| {
                let project_id = if sk == "project" {
                    sid.parse::<ProjectId>().ok()
                } else {
                    None
                };
                (sec_id, opaque, project_id)
            }))
        })
    })
    .await
    .ok()?
    .ok()?
}

pub(crate) async fn purge_revoked_secret_in_keyring(
    state: &Arc<DaemonRuntimeState>,
    secret_ref_id: &str,
    parsed_ref: &SecretRef,
    project_id: Option<ProjectId>,
    update_receipt_for: Option<(ActorId, CommandId, Option<String>)>,
) -> bool {
    match state.provider_transport.keyring.delete(parsed_ref) {
        Ok(()) | Err(KeyringError::NotFound) => {
            let store = Arc::clone(&state.store);
            let sec_id = secret_ref_id.to_owned();
            match tokio::task::spawn_blocking(move || store.mark_secret_reference_purged(&sec_id))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => tracing::warn!(
                    secret_ref_id = %secret_ref_id,
                    error = %err,
                    "Impossible de nettoyer l'état local_purge_pending après suppression coffre"
                ),
                Err(err) => tracing::warn!(
                    secret_ref_id = %secret_ref_id,
                    error = %err,
                    "Join error marquage purge secret réussie"
                ),
            }
            true
        }
        Err(err) => {
            let diagnostic = format!("Purge locale dans le coffre OS en attente ({err})");
            tracing::error!(
                secret_ref_id = %secret_ref_id,
                error = %err,
                "Échec de suppression d'un secret révoqué dans le coffre OS ; alerte bloquante et reprise au démarrage planifiées"
            );
            let store = Arc::clone(&state.store);
            let sec_id = secret_ref_id.to_owned();
            let diag_for_store = diagnostic.clone();
            let diag_for_alert = diagnostic;
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(store_err) = store.mark_secret_reference_purge_failed(
                    &sec_id,
                    &diag_for_store,
                    update_receipt_for,
                ) {
                    tracing::error!(
                        secret_ref_id = %sec_id,
                        error = %store_err,
                        "Échec persistance local_purge_pending"
                    );
                }
                if let Err(alert_err) = store.record_alert(NewAlertSpec {
                    alert_id: format!("secret-purge-pending:{sec_id}"),
                    kind: String::from("secret_purge_pending"),
                    severity: AlertSeverity::Blocking,
                    blocking: true,
                    project_id,
                    subject_kind: String::from("secret_reference"),
                    subject_id: sec_id.clone(),
                    title: String::from("Suppression locale du secret en attente dans le coffre"),
                    summary: diag_for_alert,
                    reason_code: Some(String::from("SECRET_PURGE_PENDING")),
                    evidence_ref: None,
                    allowed_operations: vec![
                        String::from("RevokeSecretReference"),
                        String::from("GetSecretReferenceStatus"),
                        String::from("ListAlerts"),
                    ],
                }) {
                    tracing::error!(
                        secret_ref_id = %sec_id,
                        error = %alert_err,
                        "Échec enregistrement alerte bloquante SECRET_PURGE_PENDING"
                    );
                }
            })
            .await;
            false
        }
    }
}

pub(crate) async fn retry_pending_secret_purges(state: &Arc<DaemonRuntimeState>) {
    let store = Arc::clone(&state.store);
    let pending =
        match tokio::task::spawn_blocking(move || store.list_pending_secret_purges()).await {
            Ok(Ok(items)) => items,
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "Impossible de lister les purges secrètes en attente");
                return;
            }
            Err(err) => {
                tracing::warn!(error = %err, "Join error lecture des purges secrètes en attente");
                return;
            }
        };
    for (secret_ref_id, parsed_ref, project_id) in pending {
        let _ =
            purge_revoked_secret_in_keyring(state, &secret_ref_id, &parsed_ref, project_id, None)
                .await;
    }
}

/// Enveloppe de sécurité pour stocker un [`ConnectorSecret`] dans [`KeyringPort`] sans dépendance directe `secrecy`.
fn store_connector_secret_in_keyring(
    keyring: &dyn KeyringPort,
    reference: &SecretRef,
    secret: &ConnectorSecret,
) -> Result<(), KeyringError> {
    let mut owned = Zeroizing::new(secret.expose_secret().to_owned());
    let moved = std::mem::take(&mut *owned);
    keyring.store(reference, moved.into())
}

/// Résout un secret depuis [`KeyringPort`] vers [`ConnectorSecret`] avec zéroïsation automatique.
fn load_connector_secret_from_keyring(
    keyring: &dyn KeyringPort,
    reference: &SecretRef,
) -> Result<ConnectorSecret, KeyringError> {
    let resolved = ResolvedSecret::new(keyring.load(reference)?);
    Ok(ConnectorSecret::new(resolved.expose_for_transport()))
}

const fn keyring_backend_db_str(kind: KeyringBackendKind) -> &'static str {
    match kind {
        KeyringBackendKind::MacosKeychain => "macos_keychain",
        KeyringBackendKind::LinuxSecretService => "linux_secret_service",
        KeyringBackendKind::LocalSecureTest => "local_keyring",
        _ => "unavailable",
    }
}

async fn verify_account_with_runtime(
    input: &VerificationAccountInput,
) -> AccountVerificationVerdict {
    let acc = &input.account;
    if acc.state == StoreAccountState::AccessRevoked {
        return verdict_only(
            ConnectorAccountTestOutcome::AccessRevoked,
            "compte déjà révoqué",
        );
    }
    let Some(ref sec_id) = acc.secret_ref_id else {
        return verdict_only(
            ConnectorAccountTestOutcome::AuthRequired,
            "référence de secret absente",
        );
    };
    let _ = sec_id;
    let Some(ref opaque_ref) = input.opaque_secret_ref else {
        return verdict_only(
            ConnectorAccountTestOutcome::AuthRequired,
            "entrée secret_references introuvable",
        );
    };
    match input.secret_status.as_deref() {
        Some("revoked_local" | "revoked_remote") => {
            return verdict_only(
                ConnectorAccountTestOutcome::AccessRevoked,
                "référence de secret révoquée",
            );
        }
        Some("locked" | "pending_import") => {
            return verdict_only(
                ConnectorAccountTestOutcome::AuthRequired,
                "référence de secret verrouillée ou en attente",
            );
        }
        Some("active") => {}
        _ => {
            return verdict_only(
                ConnectorAccountTestOutcome::AuthRequired,
                "statut secret_references non actif",
            );
        }
    }

    let Ok(secret_ref) = SecretRef::new(opaque_ref) else {
        return verdict_only(
            ConnectorAccountTestOutcome::AuthRequired,
            "référence opaque de secret invalide",
        );
    };

    let stored_secret =
        match load_connector_secret_from_keyring(input.keyring.as_ref(), &secret_ref) {
            Ok(sec) if !sec.is_empty() => sec,
            Ok(_) | Err(KeyringError::NotFound) => {
                return verdict_only(
                    ConnectorAccountTestOutcome::AuthRequired,
                    "secret absent ou vide dans le coffre OS",
                );
            }
            Err(KeyringError::Locked | KeyringError::AccessDenied { .. }) => {
                return verdict_only(
                    ConnectorAccountTestOutcome::AuthRequired,
                    "coffre OS verrouillé ou accès refusé",
                );
            }
            Err(_) => {
                return degraded_unverified_or_mismatch(
                    acc.state,
                    "coffre de secrets OS indisponible",
                );
            }
        };

    match acc.provider_kind {
        StoreProviderKind::GoogleDrive | StoreProviderKind::MicrosoftGraph => {
            verify_oauth_provider_account(input, &secret_ref, stored_secret).await
        }
        StoreProviderKind::Notion => verify_notion_account(input, stored_secret).await,
        StoreProviderKind::Mcp => verify_mcp_account(input, stored_secret).await,
    }
}

fn verdict_only(outcome: ConnectorAccountTestOutcome, detail: &str) -> AccountVerificationVerdict {
    AccountVerificationVerdict {
        outcome,
        verification: None,
        detail: Some(detail.to_owned()),
    }
}

fn degraded_unverified_or_mismatch(
    current_state: StoreAccountState,
    detail: &str,
) -> AccountVerificationVerdict {
    let outcome = if current_state == StoreAccountState::IdentityMismatch {
        ConnectorAccountTestOutcome::IdentityMismatch
    } else {
        ConnectorAccountTestOutcome::AccessUnverified
    };
    verdict_only(outcome, detail)
}

fn map_connector_verify_error(
    current_state: StoreAccountState,
    err: &ConnectorError,
) -> AccountVerificationVerdict {
    match err {
        ConnectorError::AccessRevoked { reason } => {
            verdict_only(ConnectorAccountTestOutcome::AccessRevoked, reason)
        }
        ConnectorError::AccountIdentityMismatch { expected, observed } => verdict_only(
            ConnectorAccountTestOutcome::IdentityMismatch,
            &format!("divergence identité attendue={expected} observée={observed}"),
        ),
        ConnectorError::Unauthorized { reason } => {
            verdict_only(ConnectorAccountTestOutcome::AuthRequired, reason)
        }
        other => degraded_unverified_or_mismatch(current_state, &other.to_string()),
    }
}

fn evaluate_observed_against_account(
    acc: &ConnectorAccountRecord,
    obs: ProviderAccountObservation,
) -> AccountVerificationVerdict {
    let Ok((_, observed_binding, computed_digest)) = to_store_binding(&obs.binding) else {
        return degraded_unverified_or_mismatch(acc.state, "échec de canonisation d'identité");
    };
    if observed_binding != acc.principal_binding
        || computed_digest.as_prefixed_str() != acc.binding_digest
    {
        return verdict_only(
            ConnectorAccountTestOutcome::IdentityMismatch,
            "identité fournisseur divergente de la liaison enregistrée",
        );
    }

    AccountVerificationVerdict {
        outcome: ConnectorAccountTestOutcome::Active,
        verification: Some(AttributedAccountVerification {
            observed_binding,
            binding_digest: computed_digest,
            observed_scopes: obs.observed_scopes,
            identity_proof: obs.proof_summary,
        }),
        detail: None,
    }
}

fn resolve_client_for_verification(
    config: &ConnectorRuntimeConfig,
    acc: &ConnectorAccountRecord,
) -> Option<(ConnectorProvider, ConnectorOAuthClientConfig)> {
    let (provider, official, byo_map) = match acc.provider_kind {
        StoreProviderKind::GoogleDrive => (
            ConnectorProvider::GoogleDrive,
            &config.official_google,
            &config.byo_google,
        ),
        StoreProviderKind::MicrosoftGraph => (
            ConnectorProvider::OneDrive,
            &config.official_microsoft,
            &config.byo_microsoft,
        ),
        StoreProviderKind::Notion | StoreProviderKind::Mcp => return None,
    };
    let client = match acc.client_profile {
        StoreClientProfile::OvptOfficial => official.clone().or_else(|| {
            config
                .default_byo_profile_ref
                .as_deref()
                .and_then(|r| byo_map.get(r).cloned())
        }),
        StoreClientProfile::BringYourOwn => acc
            .profile_ref
            .as_deref()
            .and_then(|r| byo_map.get(r).cloned()),
        StoreClientProfile::InternalToken => official.clone().or_else(|| {
            acc.profile_ref
                .as_deref()
                .and_then(|r| byo_map.get(r).cloned())
                .or_else(|| {
                    config
                        .default_byo_profile_ref
                        .as_deref()
                        .and_then(|r| byo_map.get(r).cloned())
                })
        }),
    }?;
    validate_oauth_client_endpoints(&client).ok()?;
    Some((provider, client))
}

async fn run_oauth_probe_with_refresh_retry(
    input: &VerificationAccountInput,
    provider: ConnectorProvider,
    client_cfg: &ConnectorOAuthClientConfig,
    oauth_cfg: &OAuthAuthorizationConfig,
    secret_ref: &SecretRef,
    refresh_secret: &ConnectorSecret,
    required_scopes: &[String],
) -> AccountVerificationVerdict {
    let acc = &input.account;
    let now_ms = SystemConnectorClock.now_ms();
    let mut used_cache = false;
    let (mut access_token, mut token_scopes, mut oidc_identity) = match input
        .runtime
        .get_valid_cached_token(&acc.connector_account_id, acc.auth_generation, now_ms)
    {
        Some(cached) => {
            used_cache = true;
            cached
        }
        None => {
            match refresh_and_rotate(
                input,
                secret_ref,
                refresh_secret,
                oauth_cfg,
                client_cfg,
                now_ms,
            )
            .await
            {
                Ok(fresh) => fresh,
                Err(verdict) => return verdict,
            }
        }
    };

    for attempt in 0..2 {
        let probe_res = probe_google_or_onedrive(
            provider,
            client_cfg,
            &acc.connector_account_id,
            &access_token,
            required_scopes,
            OidcIdentityProbeInput {
                verified_oidc_identity: oidc_identity.clone(),
                userinfo_endpoint: client_cfg.userinfo_endpoint.clone(),
                expected_issuer: client_cfg.expected_issuer.clone(),
                token_observed_scopes: token_scopes.clone(),
            },
        )
        .await;

        match probe_res {
            Ok(obs) => return evaluate_observed_against_account(acc, obs),
            Err(ConnectorError::Unauthorized { .. }) if attempt == 0 && used_cache => {
                input
                    .runtime
                    .evict_account_tokens(&acc.connector_account_id);
                used_cache = false;
                match refresh_and_rotate(
                    input,
                    secret_ref,
                    refresh_secret,
                    oauth_cfg,
                    client_cfg,
                    SystemConnectorClock.now_ms(),
                )
                .await
                {
                    Ok(fresh) => {
                        access_token = fresh.0;
                        token_scopes = fresh.1;
                        oidc_identity = fresh.2;
                    }
                    Err(verdict) => return verdict,
                }
            }
            Err(err) => return map_connector_verify_error(acc.state, &err),
        }
    }

    degraded_unverified_or_mismatch(acc.state, "vérification OAuth épuisée")
}

async fn verify_oauth_provider_account(
    input: &VerificationAccountInput,
    secret_ref: &SecretRef,
    refresh_secret: ConnectorSecret,
) -> AccountVerificationVerdict {
    let acc = &input.account;
    let Some((provider, client_cfg)) = resolve_client_for_verification(&input.runtime.config, acc)
    else {
        return degraded_unverified_or_mismatch(
            acc.state,
            "configuration client OAuth absente pour revalider le compte",
        );
    };

    let required_scopes: Vec<String> = if acc.consented_scopes.is_empty() {
        vec![match provider {
            ConnectorProvider::GoogleDrive => "drive.readonly".to_owned(),
            ConnectorProvider::OneDrive => "Files.Read".to_owned(),
            ConnectorProvider::Notion => "read_content".to_owned(),
        }]
    } else {
        acc.consented_scopes.clone()
    };

    let oauth_cfg = to_oauth_authorization_config(
        provider,
        acc.client_profile,
        acc.profile_ref.as_deref(),
        &client_cfg,
        "",
        required_scopes.clone(),
    );

    run_oauth_probe_with_refresh_retry(
        input,
        provider,
        &client_cfg,
        &oauth_cfg,
        secret_ref,
        &refresh_secret,
        &required_scopes,
    )
    .await
}

async fn refresh_and_rotate(
    input: &VerificationAccountInput,
    secret_ref: &SecretRef,
    refresh_secret: &ConnectorSecret,
    oauth_cfg: &OAuthAuthorizationConfig,
    client_cfg: &ConnectorOAuthClientConfig,
    now_ms: TimestampMs,
) -> Result<(ConnectorSecret, Vec<String>, Option<ValidatedOidcIdentity>), AccountVerificationVerdict>
{
    let acc = &input.account;
    let mut tokens: OAuthTokenSet = refresh_access_token(oauth_cfg, refresh_secret, None, now_ms)
        .await
        .map_err(|err| map_connector_verify_error(acc.state, &err))?;

    let validated_id = if let Some(ref id_tok) = tokens.id_token {
        let jwks = resolve_jwks(oauth_cfg.provider, client_cfg, now_ms)
            .await
            .map_err(|err| map_connector_verify_error(acc.state, &err))?;
        let id = validate_oidc_refresh_id_token(
            id_tok,
            &jwks,
            oauth_cfg.provider,
            &oauth_cfg.client_id,
            client_cfg.expected_issuer.as_deref(),
            input.runtime.config.clock_skew_secs,
            now_ms,
        )
        .map_err(|err| map_connector_verify_error(acc.state, &err))?;

        let Ok((_, observed_binding, digest)) = to_store_binding(&id.binding) else {
            return Err(degraded_unverified_or_mismatch(
                acc.state,
                "échec canonisation identité au rafraîchissement",
            ));
        };
        if observed_binding != acc.principal_binding
            || digest.as_prefixed_str() != acc.binding_digest
        {
            return Err(verdict_only(
                ConnectorAccountTestOutcome::IdentityMismatch,
                "identité OIDC divergente au rafraîchissement de jeton",
            ));
        }
        Some(id)
    } else {
        None
    };

    // specs/connectors.md:30 : rotation atomique du refresh_token dans le coffre AVANT usage.
    if let Some(new_rt) = tokens.refresh_token.take().filter(|s| !s.is_empty())
        && let Err(kerr) =
            store_connector_secret_in_keyring(input.keyring.as_ref(), secret_ref, &new_rt)
    {
        return Err(match kerr {
            KeyringError::Locked | KeyringError::AccessDenied { .. } => verdict_only(
                ConnectorAccountTestOutcome::AuthRequired,
                "rotation refresh_token impossible : coffre verrouillé ou refusé",
            ),
            _ => degraded_unverified_or_mismatch(
                acc.state,
                "rotation refresh_token impossible : coffre indisponible",
            ),
        });
    }

    let scopes = tokens
        .scope
        .as_deref()
        .map(parse_scope_list)
        .unwrap_or_default();
    let expires_at_ms = tokens.expires_in_secs.map(|secs| {
        TimestampMs::new(
            now_ms
                .as_i64()
                .saturating_add(i64::try_from(secs).unwrap_or(3_600).saturating_mul(1_000)),
        )
    });
    input.runtime.cache_access_token(
        &acc.connector_account_id,
        acc.auth_generation,
        CachedAccessToken {
            access_token: tokens.access_token.clone(),
            expires_at_ms,
            observed_scopes: scopes.clone(),
            verified_oidc_identity: validated_id.clone(),
        },
    );
    Ok((tokens.access_token, scopes, validated_id))
}

async fn probe_google_or_onedrive(
    provider: ConnectorProvider,
    client_cfg: &ConnectorOAuthClientConfig,
    account_id: &str,
    access_token: &ConnectorSecret,
    required_scopes: &[String],
    oidc_probe: OidcIdentityProbeInput,
) -> Result<ProviderAccountObservation, ConnectorError> {
    let conn_cfg = ConnectorConfig {
        base_url: client_cfg.api_base_url.clone(),
        upload_base_url: None,
        security_policy: client_cfg.security_policy,
        timeouts: client_cfg.timeouts,
        clock: Arc::new(SystemConnectorClock),
        notion_version: "2022-06-28".to_owned(),
    };
    let scopes_set = required_scopes.iter().cloned().collect();
    let grant = ConnectorGrant::new(
        account_id,
        provider,
        scopes_set,
        std::collections::BTreeSet::new(),
        true,
        access_token.clone(),
    )?;
    match provider {
        ConnectorProvider::GoogleDrive => {
            GoogleDriveConnector::new(conn_cfg)?
                .verify_account(&grant, required_scopes, &oidc_probe)
                .await
        }
        ConnectorProvider::OneDrive => {
            OneDriveConnector::new(conn_cfg)?
                .verify_account(&grant, required_scopes, &oidc_probe)
                .await
        }
        ConnectorProvider::Notion => Err(ConnectorError::InvalidConfiguration {
            reason: "fournisseur non OAuth".to_owned(),
        }),
    }
}

/// Identité attribuée et scopes observés lors d'une connexion `ConnectAccount` par `SecretRef`.
pub(crate) struct ResolvedSecretRefIdentity {
    pub(crate) principal_binding: StorePrincipalBinding,
    pub(crate) binding_digest: String,
    pub(crate) consented_scopes: Vec<String>,
}

fn keyring_error_to_connect_store_err(err: &KeyringError) -> StoreError {
    match err {
        KeyringError::Locked => StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::SecretStoreLocked,
            message: String::from("coffre de secrets OS verrouillé"),
        },
        KeyringError::AccessDenied { .. } => StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::SecretAccessDenied,
            message: String::from("accès refusé au coffre de secrets OS"),
        },
        KeyringError::NotFound => StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ConnectorAuthRequired,
            message: String::from("secret introuvable dans le coffre de secrets OS"),
        },
        _ => StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ConnectorAccessUnverified,
            message: String::from("coffre de secrets OS indisponible"),
        },
    }
}

fn connector_probe_err_to_store_err(err: &ConnectorError) -> StoreError {
    match err {
        ConnectorError::AccessRevoked { reason } => StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ConnectorAccessRevoked,
            message: reason.clone(),
        },
        ConnectorError::Unauthorized { reason } => StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ConnectorAuthRequired,
            message: reason.clone(),
        },
        ConnectorError::AccountIdentityMismatch { expected, observed } => {
            StoreError::CapabilityDenied {
                reason: unleash_protocol::ReasonCode::AccountIdentityMismatch,
                message: format!("divergence identité attendue={expected} observée={observed}"),
            }
        }
        other => StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ConnectorAccessUnverified,
            message: other.to_string(),
        },
    }
}

fn load_connect_secret(
    keyring: &dyn KeyringPort,
    opaque_secret_ref: &str,
    empty_msg: &str,
) -> Result<ConnectorSecret, StoreError> {
    let secret_ref =
        SecretRef::new(opaque_secret_ref).map_err(|_| StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ConnectorAuthRequired,
            message: String::from("référence opaque de secret invalide"),
        })?;
    let secret = load_connector_secret_from_keyring(keyring, &secret_ref)
        .map_err(|e| keyring_error_to_connect_store_err(&e))?;
    if secret.is_empty() {
        return Err(StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ConnectorAuthRequired,
            message: empty_msg.to_owned(),
        });
    }
    Ok(secret)
}

async fn probe_notion_account_raw(
    notion_cfg: &NotionConnectorEndpointConfig,
    account_id: &str,
    bearer_secret: ConnectorSecret,
    required_scopes: &[String],
) -> Result<ProviderAccountObservation, ConnectorError> {
    let conn_cfg = ConnectorConfig {
        base_url: notion_cfg.api_base_url.clone(),
        upload_base_url: None,
        security_policy: notion_cfg.security_policy,
        timeouts: notion_cfg.timeouts,
        clock: Arc::new(SystemConnectorClock),
        notion_version: notion_cfg.notion_version.clone(),
    };
    let grant = ConnectorGrant::new(
        account_id,
        ConnectorProvider::Notion,
        required_scopes.iter().cloned().collect(),
        std::collections::BTreeSet::new(),
        true,
        bearer_secret,
    )?;
    NotionConnector::new(conn_cfg)?
        .verify_account(&grant, required_scopes)
        .await
}

fn mcp_observation_to_store_binding(
    obs: unleash_connectors::McpAccountObservation,
) -> Result<(StorePrincipalBinding, Sha256Digest, Vec<String>, String), StoreError> {
    let subject_type = match obs.subject_type {
        unleash_connectors::PrincipalSubjectType::User => StoreSubjectType::User,
        unleash_connectors::PrincipalSubjectType::Integration => StoreSubjectType::Integration,
        unleash_connectors::PrincipalSubjectType::Service => StoreSubjectType::Service,
    };
    let observed_binding = StorePrincipalBinding {
        principal_issuer: obs.issuer,
        principal_subject_type: subject_type,
        principal_subject_id: obs.subject_id,
        tenant_or_workspace_id: obs.tenant_or_workspace_id,
    };
    let digest = observed_binding.compute_binding_digest(StoreProviderKind::Mcp)?;
    Ok((
        observed_binding,
        digest,
        obs.observed_scopes,
        obs.proof_summary,
    ))
}

/// Résout l'identité attribuée distante pour `ConnectAccount(secret_ref_id)` hors verrou `SQLite`.
///
/// Pour `Notion` et `Mcp`, exige toujours un secret actif dans [`KeyringPort`] ET une
/// vérification distante attribuée réussie (`GET /v1/users/me` pour Notion, `mcp_probe` pour `Mcp`).
/// Refuse de manière fermée `GoogleDrive`/`MicrosoftGraph` en mode `secret_ref`, toute absence
/// ou verrouillage du coffre OS, ainsi que `Mcp` sans sonde `mcp_probe` configurée.
pub(crate) async fn resolve_secret_ref_connection(
    runtime: &ConnectorRuntimeRegistry,
    keyring: &dyn KeyringPort,
    provider: StoreProviderKind,
    account_id: &str,
    opaque_secret_ref: &str,
    requested_scopes: &[String],
) -> Result<ResolvedSecretRefIdentity, StoreError> {
    match provider {
        StoreProviderKind::GoogleDrive | StoreProviderKind::MicrosoftGraph => {
            Err(invalid_rule_err(
                "Google Drive et Microsoft Graph exigent le flux OAuth PKCE (pkce=true)",
            ))
        }
        StoreProviderKind::Notion => {
            let bearer = load_connect_secret(
                keyring,
                opaque_secret_ref,
                "secret Notion vide dans le coffre OS",
            )?;
            let required_scopes = if requested_scopes.is_empty() {
                vec![String::from("read_content")]
            } else {
                requested_scopes.to_vec()
            };
            let obs = probe_notion_account_raw(
                &runtime.config.notion,
                account_id,
                bearer,
                &required_scopes,
            )
            .await
            .map_err(|e| connector_probe_err_to_store_err(&e))?;
            let (_, binding, digest) = to_store_binding(&obs.binding)?;
            Ok(ResolvedSecretRefIdentity {
                principal_binding: binding,
                binding_digest: digest.as_prefixed_str(),
                consented_scopes: obs.observed_scopes,
            })
        }
        StoreProviderKind::Mcp => {
            let bearer = load_connect_secret(
                keyring,
                opaque_secret_ref,
                "secret MCP vide dans le coffre OS",
            )?;
            let Some(ref probe_cfg) = runtime.config.mcp_probe else {
                return Err(StoreError::CapabilityDenied {
                    reason: unleash_protocol::ReasonCode::ConnectorAccessUnverified,
                    message: String::from("aucune sonde MCP configurée pour vérifier ce compte"),
                });
            };
            let required_scopes = if requested_scopes.is_empty() {
                vec![String::from("read:metadata")]
            } else {
                requested_scopes.to_vec()
            };
            let now_ms = SystemConnectorClock.now_ms();
            let obs =
                verify_mcp_account_probe(probe_cfg, account_id, &bearer, &required_scopes, now_ms)
                    .await
                    .map_err(|e| connector_probe_err_to_store_err(&e))?;
            let (binding, digest, observed_scopes, _) = mcp_observation_to_store_binding(obs)?;
            Ok(ResolvedSecretRefIdentity {
                principal_binding: binding,
                binding_digest: digest.as_prefixed_str(),
                consented_scopes: observed_scopes,
            })
        }
    }
}

async fn verify_notion_account(
    input: &VerificationAccountInput,
    bearer_secret: ConnectorSecret,
) -> AccountVerificationVerdict {
    let acc = &input.account;
    let required_scopes: Vec<String> = if acc.consented_scopes.is_empty() {
        vec!["read_content".to_owned()]
    } else {
        acc.consented_scopes.clone()
    };
    match probe_notion_account_raw(
        &input.runtime.config.notion,
        &acc.connector_account_id,
        bearer_secret,
        &required_scopes,
    )
    .await
    {
        Ok(obs) => evaluate_observed_against_account(acc, obs),
        Err(err) => map_connector_verify_error(acc.state, &err),
    }
}

async fn verify_mcp_account(
    input: &VerificationAccountInput,
    bearer_secret: ConnectorSecret,
) -> AccountVerificationVerdict {
    let acc = &input.account;
    let Some(ref probe_cfg) = input.runtime.config.mcp_probe else {
        return degraded_unverified_or_mismatch(
            acc.state,
            "aucune sonde MCP configurée pour vérifier ce compte",
        );
    };
    let required_scopes: Vec<String> = if acc.consented_scopes.is_empty() {
        vec!["read:metadata".to_owned()]
    } else {
        acc.consented_scopes.clone()
    };
    let now_ms = SystemConnectorClock.now_ms();
    match verify_mcp_account_probe(
        probe_cfg,
        &acc.connector_account_id,
        &bearer_secret,
        &required_scopes,
        now_ms,
    )
    .await
    {
        Ok(obs) => {
            let Ok((observed_binding, digest, observed_scopes, proof_summary)) =
                mcp_observation_to_store_binding(obs)
            else {
                return degraded_unverified_or_mismatch(
                    acc.state,
                    "échec canonisation liaison MCP",
                );
            };
            if observed_binding != acc.principal_binding
                || digest.as_prefixed_str() != acc.binding_digest
            {
                return verdict_only(
                    ConnectorAccountTestOutcome::IdentityMismatch,
                    "identité MCP divergente de la liaison enregistrée",
                );
            }
            AccountVerificationVerdict {
                outcome: ConnectorAccountTestOutcome::Active,
                verification: Some(AttributedAccountVerification {
                    observed_binding,
                    binding_digest: digest,
                    observed_scopes,
                    identity_proof: proof_summary,
                }),
                detail: None,
            }
        }
        Err(err) => map_connector_verify_error(acc.state, &err),
    }
}

/// Convertit le fournisseur du Store F013 vers l'adaptateur documentaire `unleash-connectors`.
#[must_use]
pub const fn store_provider_to_connector_provider(
    kind: StoreProviderKind,
) -> Option<ConnectorProvider> {
    match kind {
        StoreProviderKind::GoogleDrive => Some(ConnectorProvider::GoogleDrive),
        StoreProviderKind::MicrosoftGraph => Some(ConnectorProvider::OneDrive),
        StoreProviderKind::Notion => Some(ConnectorProvider::Notion),
        StoreProviderKind::Mcp => None,
    }
}

/// Construit un mandat borné de lecture documentaire pour `DocumentConnector` (`ASTRA-141`, `ASTRA-142`).
///
/// # Errors
/// Retourne [`StoreError`] si la construction du mandat échoue.
pub(crate) fn build_document_read_grant(
    account: &ConnectorAccountRecord,
    allowed_roots: std::collections::BTreeSet<String>,
    runtime: &ConnectorRuntimeRegistry,
    now_ms: TimestampMs,
) -> Result<ConnectorGrant, StoreError> {
    let provider =
        store_provider_to_connector_provider(account.provider_kind).ok_or_else(|| {
            StoreError::InvalidArgument {
                reason: None,
                message: "fournisseur sans adaptateur DocumentConnector".to_owned(),
            }
        })?;
    let token = if let Some((secret, _, _)) = runtime.get_valid_cached_token(
        &account.connector_account_id,
        account.auth_generation,
        now_ms,
    ) {
        secret
    } else if runtime.config.document_connectors.contains_key(&provider) {
        // Double injectable explicite configuré sur le runtime sans jeton OAuth mis en cache.
        ConnectorSecret::new("injected-document-connector-grant")
    } else {
        return Err(StoreError::InvalidArgument {
            reason: Some(unleash_protocol::ReasonCode::ConnectorAuthRequired),
            message: "aucun jeton OAuth valide en cache pour ce compte connecteur".to_owned(),
        });
    };
    let scopes: std::collections::BTreeSet<String> =
        account.consented_scopes.iter().cloned().collect();
    let mut grant = ConnectorGrant::new(
        account.connector_account_id.clone(),
        provider,
        scopes,
        allowed_roots,
        true,
        token,
    )
    .map_err(|err| StoreError::InvalidArgument {
        reason: None,
        message: err.to_string(),
    })?
    .with_auth_generation(account.auth_generation);
    if let Ok(digest) = account.binding_digest.parse::<Sha256Digest>() {
        grant = grant.with_binding_digest(digest);
    }
    Ok(grant)
}

/// Convertit la cohérence de capture connecteur (et les avertissements partiels) vers le Store.
#[must_use]
pub(crate) fn map_capture_consistency(
    consistency: unleash_connectors::CaptureConsistency,
    has_partial_warnings: bool,
) -> unleash_store::connectors::CaptureConsistency {
    if has_partial_warnings {
        return unleash_store::connectors::CaptureConsistency::Unverified;
    }
    match consistency {
        unleash_connectors::CaptureConsistency::ImmutableVersionCoherent => {
            unleash_store::connectors::CaptureConsistency::ImmutableVersionCoherent
        }
        unleash_connectors::CaptureConsistency::BestEffortMultiRequest
        | unleash_connectors::CaptureConsistency::Unverified => {
            unleash_store::connectors::CaptureConsistency::Unverified
        }
        unleash_connectors::CaptureConsistency::Inconsistent => {
            unleash_store::connectors::CaptureConsistency::Inconsistent
        }
    }
}

/// Publie un contenu documentaire observé dans le CAS local du Store avec classe `document_copies`.
///
/// # Errors
/// Retourne [`StoreError`] si la préparation, l'écriture ou la publication de l'objet échoue.
pub(crate) fn publish_connector_document_object(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_id: &str,
) -> Result<(Sha256Digest, u64), StoreError> {
    let hash = Sha256Digest::from_bytes(bytes);
    let byte_count = u64::try_from(bytes.len()).unwrap_or(0);
    let handle = store.prepare_object(unleash_store::PrepareObjectRequest {
        object_hash: hash,
        byte_length: byte_count,
        media_type: media_type.to_owned(),
        owner_kind: "connector_snapshot".to_owned(),
        owner_id: owner_id.to_owned(),
    })?;
    store.write_prepared_object_bytes(&handle, bytes)?;
    store.publish_object_reference(unleash_store::PublishObjectReferenceRequest {
        object_hash: hash,
        pin_id: handle.pin_id,
        object_generation: handle.object_generation,
        owner_kind: "connector_snapshot".to_owned(),
        owner_id: owner_id.to_owned(),
        source_field: "content_hash".to_owned(),
    })?;
    store.execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, _| {
        tx.execute(
            "UPDATE object_records SET retention_class = 'document_copies' WHERE object_hash = ?1",
            [hash.as_prefixed_str()],
        )?;
        Ok(())
    })?;
    Ok((hash, byte_count))
}

/// Pilote réutilisable de surveillance documentaire périodique / reprise F013 (`ASTRA-142`).
///
/// Conserve les verrous par surveillance et les délais de repli (`RateLimited`) communs par compte
/// entre les cycles, tout en délégant l'état durable (`provider_cursor`, `last_poll_at_ms`,
/// `state`, invalidation d'index F009) au Store `SQLite`.
pub struct ConnectorWatchRunner {
    registry: Arc<ConnectorRuntimeRegistry>,
}

impl ConnectorWatchRunner {
    /// Crée un pilote de surveillance à partir de la configuration runtime connecteurs.
    #[must_use]
    pub fn new(config: ConnectorRuntimeConfig) -> Self {
        Self {
            registry: ConnectorRuntimeRegistry::new(config),
        }
    }

    /// Démarre la boucle périodique de surveillance documentaire liée au cycle de vie du daemon (`ASTRA-142`).
    ///
    /// Partage le `ConnectorRuntimeRegistry` (et son cache OAuth) de `state` et s'arrête proprement
    /// dès réception de `stop_rx` ou sortie du mode `Ready`.
    pub(crate) fn spawn_watch_scheduler(
        state: std::sync::Weak<DaemonRuntimeState>,
        mut stop_rx: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = tick.tick() => {
                        let Some(runtime_state) = state.upgrade() else {
                            break;
                        };
                        if runtime_state.current_mode() != unleash_domain::DaemonMode::Ready {
                            continue;
                        }
                        let registry = runtime_for_state(&runtime_state);
                        let now_ms = TimestampMs::new(chrono::Utc::now().timestamp_millis());
                        if let Err(err) =
                            poll_due_watches_with_registry(&runtime_state.store, &registry, now_ms)
                                .await
                        {
                            tracing::warn!(
                                error = %err,
                                "Passe périodique de surveillance documentaire F013 en échec transitoire"
                            );
                        }
                    }
                }
            }
        })
    }

    /// Exécute une passe bornée sur toutes les surveillances actives dues à `now_ms` (`ASTRA-142`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture initiale des surveillances dues échoue.
    pub async fn poll_due_watches_once(
        &self,
        store: &Arc<UnleashStore>,
        now_ms: TimestampMs,
    ) -> Result<WatchPollBatchSummary, StoreError> {
        poll_due_watches_with_registry(store, &self.registry, now_ms).await
    }
}

/// Résumé d'une passe de surveillance documentaire (`ASTRA-142`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WatchPollBatchSummary {
    /// Nombre de surveillances dues évaluées.
    pub watches_polled: usize,
    /// Nombre de surveillances sautées car le compte est en délai de repli (`RateLimited`).
    pub watches_skipped_rate_limited: usize,
    /// Nombre total de pages `list_changes` engagées dans `SQLite`.
    pub pages_committed: usize,
    /// Nombre total de nouvelles révisions documentaires appliquées.
    pub changes_applied: usize,
    /// Nombre total de révisions déjà connues dédupliquées sans doublon.
    pub duplicates_skipped: usize,
    /// Nombre total de suppressions (`tombstones`) appliquées.
    pub tombstones_applied: usize,
    /// Nombre total de générations d'index dérivé F009 invalidées (`obsolete`).
    pub index_generations_invalidated: usize,
    /// Nombre de surveillances basculées en `resync_required` après expiration de curseur.
    pub watches_marked_resync_required: usize,
    /// Nombre d'erreurs de quota (`RateLimited`) observées.
    pub rate_limits_observed: usize,
}

const MAX_WATCH_PAGES_PER_CYCLE: usize = 32;
const MAX_WATCH_READ_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_RATE_LIMIT_BACKOFF_MS: i64 = 60_000;

fn extract_watch_root(scope: &serde_json::Value) -> (String, Option<String>) {
    let root_id = scope
        .get("root_id")
        .or_else(|| scope.get("folder_id"))
        .or_else(|| scope.get("container_id"))
        .or_else(|| scope.get("database_id"))
        .or_else(|| scope.get("space_id"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("root")
        .to_owned();
    let container_id = scope
        .get("container_id")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    (root_id, container_id)
}

async fn run_store_blocking<T, F>(store: &Arc<UnleashStore>, f: F) -> Result<T, StoreError>
where
    T: Send + 'static,
    F: FnOnce(Arc<UnleashStore>) -> Result<T, StoreError> + Send + 'static,
{
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || f(store))
        .await
        .map_err(|_| {
            StoreError::InvariantViolation("tâche SQLite connecteur interrompue".to_owned())
        })?
}

async fn poll_due_watches_with_registry(
    store: &Arc<UnleashStore>,
    registry: &ConnectorRuntimeRegistry,
    now_ms: TimestampMs,
) -> Result<WatchPollBatchSummary, StoreError> {
    let due = run_store_blocking(store, move |s| s.list_due_connector_watches(now_ms)).await?;
    let mut summary = WatchPollBatchSummary::default();
    for watch in due {
        if registry.is_account_rate_limited(&watch.connector_account_id, now_ms) {
            summary.watches_skipped_rate_limited += 1;
            continue;
        }
        let lock = registry.watch_lock(&watch.watch_id);
        let _guard = lock.lock().await;
        poll_single_watch(store, registry, watch, now_ms, &mut summary).await?;
    }
    Ok(summary)
}

async fn handle_watch_list_changes_error(
    store: &Arc<UnleashStore>,
    registry: &ConnectorRuntimeRegistry,
    watch: &unleash_store::connectors::ConnectorWatchRecord,
    now_ms: TimestampMs,
    err: &ConnectorError,
    summary: &mut WatchPollBatchSummary,
) {
    let wid = watch.watch_id.clone();
    let wrev = watch.revision;
    match err {
        ConnectorError::CursorExpired { .. } => {
            let _ = run_store_blocking(store, move |s| {
                s.mark_connector_watch_resync_required(&wid, wrev, "CURSOR_EXPIRED")
            })
            .await;
            summary.watches_marked_resync_required += 1;
        }
        ConnectorError::RateLimited { retry_after_ms } => {
            let backoff = i64::try_from(retry_after_ms.unwrap_or(60_000))
                .unwrap_or(DEFAULT_RATE_LIMIT_BACKOFF_MS)
                .max(1_000);
            registry.set_account_rate_limit(
                &watch.connector_account_id,
                now_ms.as_i64().saturating_add(backoff),
            );
            let _ = run_store_blocking(store, move |s| {
                s.record_connector_watch_transient_error(&wid, wrev, "RATE_LIMITED")
            })
            .await;
            summary.rate_limits_observed += 1;
        }
        other => {
            let err_code = other.reason_code().as_str().to_owned();
            let _ = run_store_blocking(store, move |s| {
                s.record_connector_watch_transient_error(&wid, wrev, &err_code)
            })
            .await;
        }
    }
}

async fn poll_single_watch(
    store: &Arc<UnleashStore>,
    registry: &ConnectorRuntimeRegistry,
    mut watch: unleash_store::connectors::ConnectorWatchRecord,
    now_ms: TimestampMs,
    summary: &mut WatchPollBatchSummary,
) -> Result<(), StoreError> {
    let acc_id = watch.connector_account_id.clone();
    let account = match run_store_blocking(store, move |s| s.get_connector_account(&acc_id)).await {
        Ok(account) => account,
        Err(StoreError::NotFound { .. }) => return Ok(()),
        Err(err) => return Err(err),
    };
    if account.state != StoreAccountState::Active {
        return Ok(());
    }
    let Some(connector) = registry.document_connector_for(account.provider_kind) else {
        return Ok(());
    };
    summary.watches_polled += 1;
    let (root_id, container_id) = extract_watch_root(&watch.scope);
    let mut allowed_roots = std::collections::BTreeSet::new();
    allowed_roots.insert(root_id.clone());
    if let Some(ref cid) = container_id {
        allowed_roots.insert(cid.clone());
    }
    let grant = build_document_read_grant(&account, allowed_roots, registry, now_ms)?;

    for _ in 0..MAX_WATCH_PAGES_PER_CYCLE {
        let req = unleash_connectors::ListChangesRequest {
            root_id: root_id.clone(),
            container_id: container_id.clone(),
            cursor: watch.provider_cursor.clone(),
            page_size: 100,
        };
        let page = match connector.list_changes(&grant, req).await {
            Ok(page) => page,
            Err(err) => {
                handle_watch_list_changes_error(store, registry, &watch, now_ms, &err, summary)
                    .await;
                return Ok(());
            }
        };

        let changes = match collect_watch_page_changes(
            store,
            &*connector,
            &grant,
            &watch.connector_account_id,
            &root_id,
            container_id.as_deref(),
            &page,
        )
        .await
        {
            Ok(changes) => changes,
            Err(WatchPageReadError::Connector(err)) => {
                handle_watch_list_changes_error(store, registry, &watch, now_ms, &err, summary)
                    .await;
                return Ok(());
            }
            Err(WatchPageReadError::Store(err)) => return Err(err),
        };
        let cycle_completed = !page.has_more;
        let next_cursor = page.next_cursor.or_else(|| watch.provider_cursor.clone());
        let page_commit = unleash_store::connectors::WatchPollPageCommitRequest {
            watch_id: watch.watch_id.clone(),
            expected_watch_revision: watch.revision,
            changes,
            tombstone_provider_object_ids: page.tombstones,
            next_cursor: next_cursor.clone(),
            cycle_completed,
            observed_at_ms: Some(now_ms),
        };
        match run_store_blocking(store, move |s| s.apply_connector_watch_page(page_commit)).await {
            Ok(outcome) => {
                summary.pages_committed += 1;
                summary.changes_applied += outcome.applied_changes;
                summary.duplicates_skipped += outcome.skipped_duplicates;
                summary.tombstones_applied += outcome.applied_tombstones;
                summary.index_generations_invalidated += outcome.invalidated_index_generations;
                watch.revision = outcome.new_revision;
                watch.provider_cursor = next_cursor;
                if cycle_completed {
                    break;
                }
            }
            Err(StoreError::RevisionConflict { .. } | StoreError::ContractViolation { .. }) => {
                return Ok(());
            }
            Err(other) => return Err(other),
        }
    }
    Ok(())
}

enum WatchPageReadError {
    Connector(ConnectorError),
    Store(StoreError),
}

async fn collect_watch_page_changes(
    store: &Arc<UnleashStore>,
    connector: &dyn unleash_connectors::DocumentConnector,
    grant: &ConnectorGrant,
    account_id: &str,
    root_id: &str,
    container_id: Option<&str>,
    page: &unleash_connectors::DocumentChangesPage,
) -> Result<Vec<unleash_store::connectors::WatchPageChangeSpec>, WatchPageReadError> {
    let mut specs = Vec::new();
    for meta in &page.changes {
        let rev_ref = meta
            .remote_revision_or_etag
            .clone()
            .unwrap_or_else(|| format!("obs:{}", page.observed_at_ms.as_i64()));
        let acc_owned = account_id.to_owned();
        let obj_owned = meta.remote_id.clone();
        let rev_owned = rev_ref.clone();
        if run_store_blocking(store, move |s| {
            s.has_connector_resource_revision(&acc_owned, &obj_owned, &rev_owned)
        })
        .await
        .map_err(WatchPageReadError::Store)?
        {
            continue;
        }
        let read_req = unleash_connectors::ReadDocumentRequest {
            root_id: root_id.to_owned(),
            document_id: meta.remote_id.clone(),
            container_id: meta
                .container_id
                .clone()
                .or_else(|| container_id.map(ToOwned::to_owned)),
            expected_revision: meta.remote_revision_or_etag.clone(),
            max_bytes: MAX_WATCH_READ_BYTES,
        };
        let payload = connector
            .read_document(grant, read_req)
            .await
            .map_err(WatchPageReadError::Connector)?;
        let media = payload
            .metadata
            .mime_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let content_bytes = payload.content;
        let owner_id = payload.metadata.remote_id.clone();
        let (content_hash, byte_count) = run_store_blocking(store, move |s| {
            publish_connector_document_object(&s, &content_bytes, &media, &owner_id)
        })
        .await
        .map_err(WatchPageReadError::Store)?;
        let cap_consistency = map_capture_consistency(
            payload.provenance.capture_consistency,
            !payload.partial_capture_warnings.is_empty(),
        );
        let effective_rev = payload
            .metadata
            .remote_revision_or_etag
            .clone()
            .or_else(|| payload.provenance.remote_revision_or_etag.clone())
            .unwrap_or(rev_ref);
        specs.push(unleash_store::connectors::WatchPageChangeSpec {
            resource_id: format!("res-watch-{}", payload.metadata.remote_id),
            resource_kind: "document".to_owned(),
            provider_object_id: payload.metadata.remote_id,
            container_id: payload.metadata.container_id,
            title: payload.metadata.title,
            mime_type: payload.metadata.mime_type,
            parent_refs: payload.metadata.parent_ids,
            display_url: payload.metadata.source_uri,
            capabilities: vec!["read".to_owned()],
            revision_ref: effective_rev,
            content_hash,
            extraction_version: format!("remote_watch:{}", payload.provenance.provider),
            capture_consistency: cap_consistency,
            byte_count,
            observed_at_ms: payload.provenance.retrieved_at_ms,
        });
    }
    Ok(specs)
}

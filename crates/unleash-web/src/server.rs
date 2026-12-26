// SPDX-License-Identifier: Apache-2.0
//! Serveur HTTP/HTTPS et routeur fermé d'`unleash-web` (`ADR-27`, `INV-032`).
//!
//! - Écoute TCP (`hyper` HTTP/1.1) avec TLS natif optionnel (`tokio-rustls` TLS 1.2/1.3).
//! - Aucun proxy générique : expose uniquement les routes fermées `/api/v1/auth/*`,
//!   `/api/v1/operations`, `/api/v1/query/{operation}`, `/api/v1/command/{operation}`,
//!   `/api/v1/markdown`, `/api/v1/events`, `/api/v1/secrets/import-write-only` (si opt-in)
//!   et les assets statiques confinés (`/`, `/assets/*`).
//! - Arrêt propre sur signal sans jamais arrêter `unleashd` (`INV-032`).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use http::header::{
    ACCEPT, CACHE_CONTROL, CONNECTION, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    HeaderName, HeaderValue, LOCATION, RETRY_AFTER, SET_COOKIE, USER_AGENT,
};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{Service, service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls_pki_types::pem::PemObject as _;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tracing::Instrument as _;
use unleash_client::{ClientConfig, CommandCorrelationQueue};
use unleash_domain::ProjectId;
use unleash_gui_core::{
    FORBIDDEN_GUI_OPERATIONS, GuiCommandInput, GuiMarkdownInput, GuiQueryInput,
    MAX_GUI_PAYLOAD_BYTES, PresentationCore, PresentationError, StreamLimits,
    ensure_operation_kind, exposed_gui_operations, parse_markdown_ast,
};
use unleash_platform::KeyringPort;
use unleash_platform::keyring::OsNativeKeyring;
use unleash_platform::logging::{TraceContext, scope_trace_context, strip_query_string};
use unleash_protocol::{OperationKind, OperationName};
use url::Url;
use zeroize::Zeroizing;

use crate::assets::StaticAssets;
use crate::auth::{
    AuthRuntime, DataWorkspaceScopeStatus, PersistentWorkspaceStatus, WebAuthStatus,
    WebCapabilities, WebLoginPayload, WebLogoutResult,
};
use crate::config::{AuthMode, LoadedTlsMaterial, NormalizedOrigin, ValidatedConfig, WebConfig};
use crate::error::{HttpApiError, WebError};
use crate::secrets::{
    WebSecretImportRegistry, WebSecretImportRequest, execute_write_only_secret_import,
};
use crate::security::{
    AuthRateLimiter, IpWindowRateLimiter, PeerContext, apply_security_headers, extract_cookie,
    extract_csrf_header, format_clear_oidc_tx_cookie, format_clear_preauth_csrf_cookie,
    format_clear_session_cookie, format_oidc_tx_cookie, format_preauth_csrf_cookie,
    format_session_set_cookie, oidc_tx_cookie_name, preauth_csrf_cookie_name, resolve_peer_context,
    session_cookie_name, validate_host_header_for_mode, validate_origin_and_fetch_site_for_mode,
};
use crate::session::{
    MAX_ACTIVE_SESSIONS, SessionSnapshot, SessionStore, constant_time_eq_str,
    generate_random_token_256, sha256_digest,
};
use crate::sse::{
    DEFAULT_SSE_HEARTBEAT_INTERVAL, SseBody, SseEventSink, WorkspaceSseScope, parse_sse_request,
};

/// Plafond de taille des requêtes d'authentification (`16 KiB`).
const MAX_AUTH_BODY_BYTES: usize = 16 * 1024;

/// Plafond de taille de requête pour `POST /api/v1/secrets/import-write-only` (`128 KiB`).
const MAX_SECRET_IMPORT_BODY_BYTES: usize = 128 * 1024;

/// Délai maximal pour le handshake TLS natif entrant.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Délai maximal pour la lecture des en-têtes HTTP d'une requête.
const HTTP_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Délai maximal par défaut pour la lecture du corps HTTP d'une requête (anti Slow POST).
const HTTP_BODY_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Plafond par défaut de connexions TCP simultanées acceptées par `unleash-web`.
const MAX_CONCURRENT_CONNECTIONS: usize = 512;

/// Plafond par défaut de démarrages OIDC (`GET /api/v1/auth/oidc/login`) par minute et par IP.
const DEFAULT_OIDC_LOGIN_PER_MIN_PER_IP: u32 = 30;

/// Plafond par défaut de créations d'auto-sessions sans cookie (modes `none` et `trusted_proxy`) par minute et par IP client.
const DEFAULT_AUTO_SESSION_PER_MIN_PER_IP: u32 = 60;

/// Plafond par défaut de requêtes `POST /api/v1/query/*` par minute et par IP (`AUD-P5-UNLEASH-014`).
const DEFAULT_QUERY_PER_MIN_PER_IP: u32 = 600;

/// Options d'exécution injectables de [`WebServer`] (notamment pour les tests déterministes).
#[derive(Clone)]
pub struct WebServerOptions {
    /// Intervalle entre deux commentaires SSE `: keepalive\n\n` (défaut : `15 s`).
    pub heartbeat_interval: Duration,
    /// Nombre d'échecs de login avant verrouillage temporaire `429` (défaut : `5`).
    pub rate_limit_max_failures: u32,
    /// Durée de base du verrouillage anti brute-force en secondes (défaut : `10 s`).
    pub rate_limit_base_lockout_secs: u64,
    /// Délai maximal de lecture du corps HTTP avant `408 Request Timeout` (défaut : `15 s`).
    pub body_read_timeout: Duration,
    /// Plafond maximal de connexions TCP simultanées acceptées (défaut : `512`).
    pub max_concurrent_connections: usize,
    /// Plafond maximal de sessions simultanées conservées en mémoire (défaut : [`MAX_ACTIVE_SESSIONS`]).
    pub max_active_sessions: usize,
    /// Plafond de requêtes `GET /api/v1/auth/oidc/login` par minute et par IP (défaut : `30`).
    pub oidc_login_max_per_min_per_ip: u32,
    /// Plafond de créations d'auto-sessions sans cookie par minute et par IP client
    /// (modes `none` et `trusted_proxy`, défaut : `60`).
    pub auto_session_max_per_min_per_ip: u32,
    /// Backend de coffre de secrets optionnel (par défaut : `OsNativeKeyring::detect_default()`).
    pub keyring: Option<Arc<dyn KeyringPort>>,
}

impl Default for WebServerOptions {
    fn default() -> Self {
        Self {
            heartbeat_interval: DEFAULT_SSE_HEARTBEAT_INTERVAL,
            rate_limit_max_failures: 5,
            rate_limit_base_lockout_secs: 10,
            body_read_timeout: HTTP_BODY_READ_TIMEOUT,
            max_concurrent_connections: MAX_CONCURRENT_CONNECTIONS,
            max_active_sessions: MAX_ACTIVE_SESSIONS,
            oidc_login_max_per_min_per_ip: DEFAULT_OIDC_LOGIN_PER_MIN_PER_IP,
            auto_session_max_per_min_per_ip: DEFAULT_AUTO_SESSION_PER_MIN_PER_IP,
            keyring: None,
        }
    }
}

impl fmt::Debug for WebServerOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebServerOptions")
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("rate_limit_max_failures", &self.rate_limit_max_failures)
            .field(
                "rate_limit_base_lockout_secs",
                &self.rate_limit_base_lockout_secs,
            )
            .field("body_read_timeout", &self.body_read_timeout)
            .field(
                "max_concurrent_connections",
                &self.max_concurrent_connections,
            )
            .field("max_active_sessions", &self.max_active_sessions)
            .field(
                "oidc_login_max_per_min_per_ip",
                &self.oidc_login_max_per_min_per_ip,
            )
            .field(
                "auto_session_max_per_min_per_ip",
                &self.auto_session_max_per_min_per_ip,
            )
            .field("custom_keyring", &self.keyring.is_some())
            .finish()
    }
}

struct WebAppState {
    config: WebConfig,
    public_origin: Option<NormalizedOrigin>,
    base_path: Option<String>,
    remote_mode: bool,
    https_required: bool,
    is_native_tls: bool,
    bound_addr: SocketAddr,
    auth: AuthRuntime,
    sessions: Arc<SessionStore>,
    rate_limiter: AuthRateLimiter,
    oidc_login_limiter: IpWindowRateLimiter,
    auto_session_limiter: IpWindowRateLimiter,
    query_limiter: IpWindowRateLimiter,
    assets: StaticAssets,
    core: Arc<PresentationCore>,
    secret_registry: Arc<Mutex<WebSecretImportRegistry>>,
    /// Index serveur `project_id -> workspace_slug` pour l'isolation cross-workspace (`AUD-P5-UNLEASH-002`, `RBH-001`).
    workspace_projects: Arc<RwLock<HashMap<ProjectId, String>>>,
    /// Fichier partagé optionnel (HA multi-réplicas) dérivé du répertoire `session_revocation_file`.
    workspace_projects_file: Option<PathBuf>,
    /// Indique si `workspace_projects` a déjà été hydraté depuis `unleashd`/store partagé au boot.
    workspace_projects_hydrated: Arc<AtomicBool>,
    /// Indique si au moins un projet `SQLite` n'a pas de `workspace_slug` (CLI/seed/legacy) afin
    /// de supprimer les compteurs globaux non-scopés en mode fail-closed (`RBH-002` IMPORTANT-2).
    has_untagged_projects: Arc<AtomicBool>,
    keyring: Arc<dyn KeyringPort>,
    heartbeat_interval: Duration,
    body_read_timeout: Duration,
    max_concurrent_connections: usize,
    shutdown_rx: watch::Receiver<bool>,
}

/// Poignée de contrôle léger d'une instance [`WebServer`] en cours d'exécution.
#[derive(Clone)]
pub struct WebServerControl {
    state: Arc<WebAppState>,
}

impl fmt::Debug for WebServerControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebServerControl")
            .field("bound_addr", &self.state.bound_addr)
            .field("auth_mode", &self.state.auth.mode())
            .finish()
    }
}

impl WebServerControl {
    /// Retourne l'adresse TCP effectivement liée.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.state.bound_addr
    }

    /// Révoque immédiatement le code unique actif en mode `one_time_code`.
    pub fn revoke_one_time_code(&self) {
        if let AuthRuntime::OneTimeCode(ref otp) = self.state.auth {
            otp.revoke();
        }
    }

    /// Retourne une référence au [`PresentationCore`] partagé.
    #[must_use]
    pub fn presentation_core(&self) -> Arc<PresentationCore> {
        Arc::clone(&self.state.core)
    }
}

/// Instance prête à servir d'`unleash-web`, liée à son port TCP et son [`PresentationCore`].
pub struct WebServer {
    listener: TcpListener,
    tls_acceptor: Option<TlsAcceptor>,
    state: Arc<WebAppState>,
    shutdown_tx: watch::Sender<bool>,
    initial_one_time_code: Option<Zeroizing<String>>,
}

impl fmt::Debug for WebServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebServer")
            .field("bound_addr", &self.state.bound_addr)
            .field("auth_mode", &self.state.auth.mode())
            .field("is_native_tls", &self.state.is_native_tls)
            .field("has_initial_otp", &self.initial_one_time_code.is_some())
            .finish_non_exhaustive()
    }
}

impl WebServer {
    /// Valide la configuration en mode fail-closed, initialise TLS/Auth et lie le port TCP.
    ///
    /// # Errors
    /// Retourne [`WebError`] en cas d'échec de validation, chargement secret/TLS, auth ou bind TCP.
    pub async fn bind(
        config: WebConfig,
        client_config: ClientConfig,
        options: WebServerOptions,
    ) -> Result<Self, WebError> {
        let validated = config.validate()?;
        Self::bind_validated(validated, client_config, options).await
    }

    /// Variante à partir d'une [`ValidatedConfig`] déjà contrôlée.
    ///
    /// # Errors
    /// Retourne [`WebError`] si TLS, Auth ou le bind TCP échoue.
    pub async fn bind_validated(
        validated: ValidatedConfig,
        client_config: ClientConfig,
        options: WebServerOptions,
    ) -> Result<Self, WebError> {
        let tls_acceptor = match &validated.tls_material {
            Some(material) => Some(build_tls_acceptor(material)?),
            None => None,
        };
        let is_native_tls = tls_acceptor.is_some();
        let (auth, initial_one_time_code) = AuthRuntime::from_validated(&validated)?;

        let listen_addr = validated.config.listen_addr;
        let listener = TcpListener::bind(listen_addr)
            .await
            .map_err(|source| WebError::Bind {
                addr: listen_addr,
                source,
            })?;
        let bound_addr = listener.local_addr().map_err(|source| WebError::Bind {
            addr: listen_addr,
            source,
        })?;

        let stream_limits = StreamLimits::new(
            validated.config.max_concurrent_sse_per_session,
            validated.config.max_concurrent_sse_global,
        );
        let core = Arc::new(PresentationCore::new(
            Some(client_config),
            CommandCorrelationQueue::in_memory(),
            stream_limits,
        ));
        let sessions = Arc::new(SessionStore::with_capacity_signing_and_revocation(
            Duration::from_secs(validated.config.session_ttl_secs),
            Duration::from_secs(validated.config.session_idle_timeout_secs),
            options.max_active_sessions,
            validated.session_signing_key,
            validated.config.session_revocation_file.clone(),
        ));
        let rate_limiter = AuthRateLimiter::new(
            options.rate_limit_max_failures,
            options.rate_limit_base_lockout_secs,
        );
        let oidc_login_limiter = IpWindowRateLimiter::new(
            options.oidc_login_max_per_min_per_ip,
            Duration::from_secs(60),
        );
        let auto_session_limiter = IpWindowRateLimiter::new(
            options.auto_session_max_per_min_per_ip,
            Duration::from_secs(60),
        );
        let query_limiter =
            IpWindowRateLimiter::new(DEFAULT_QUERY_PER_MIN_PER_IP, Duration::from_secs(60));
        let assets = StaticAssets::new(validated.dist_dir.as_deref());
        let keyring = options
            .keyring
            .unwrap_or_else(OsNativeKeyring::detect_default);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let workspace_projects_file = validated
            .config
            .session_revocation_file
            .as_ref()
            .and_then(|p| p.parent().map(|dir| dir.join("workspace-projects.json")));
        let initial_workspace_projects = workspace_projects_file
            .as_deref()
            .map(load_workspace_projects_from_file)
            .unwrap_or_default();

        let state = Arc::new(WebAppState {
            config: validated.config,
            public_origin: validated.public_origin,
            base_path: validated.base_path,
            remote_mode: validated.remote_mode,
            https_required: validated.https_required,
            is_native_tls,
            bound_addr,
            auth,
            sessions,
            rate_limiter,
            oidc_login_limiter,
            auto_session_limiter,
            query_limiter,
            assets,
            core,
            secret_registry: Arc::new(Mutex::new(WebSecretImportRegistry::default())),
            workspace_projects: Arc::new(RwLock::new(initial_workspace_projects)),
            workspace_projects_file,
            workspace_projects_hydrated: Arc::new(AtomicBool::new(false)),
            has_untagged_projects: Arc::new(AtomicBool::new(false)),
            keyring,
            heartbeat_interval: options.heartbeat_interval,
            body_read_timeout: options.body_read_timeout.max(Duration::from_millis(50)),
            max_concurrent_connections: options.max_concurrent_connections.max(1),
            shutdown_rx,
        });

        Ok(Self {
            listener,
            tls_acceptor,
            state,
            shutdown_tx,
            initial_one_time_code,
        })
    }

    /// Retourne l'adresse TCP effectivement liée (utile avec `127.0.0.1:0`).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.state.bound_addr
    }

    /// Retourne le mode d'authentification actif.
    #[must_use]
    pub fn auth_mode(&self) -> AuthMode {
        self.state.auth.mode()
    }

    /// Indique si le mode `none` distant opt-in est actif.
    #[must_use]
    pub fn unauthenticated_remote_warning(&self) -> bool {
        self.state.auth.unauthenticated_remote_warning()
    }

    /// Indique si TLS natif est actif.
    #[must_use]
    pub fn is_native_tls(&self) -> bool {
        self.state.is_native_tls
    }

    /// Retourne l'unique exposition initiale du code OTP en mode `one_time_code` (jamais journalisée).
    #[must_use]
    pub fn initial_one_time_code(&self) -> Option<&Zeroizing<String>> {
        if self.state.auth.mode() == AuthMode::OneTimeCode {
            self.initial_one_time_code.as_ref()
        } else {
            None
        }
    }

    /// OPUS-024 : jeton de lancement du mode `none` loopback, à remettre une seule fois à l'opérateur.
    #[must_use]
    pub fn initial_launch_token(&self) -> Option<&Zeroizing<String>> {
        if self.state.auth.mode() == AuthMode::None {
            self.initial_one_time_code.as_ref()
        } else {
            None
        }
    }

    /// Révoque immédiatement le code unique actif en mode `one_time_code`.
    pub fn revoke_one_time_code(&self) {
        if let AuthRuntime::OneTimeCode(ref otp) = self.state.auth {
            otp.revoke();
        }
    }

    /// Retourne une poignée [`WebServerControl`] utilisable pendant `serve_until`.
    #[must_use]
    pub fn control(&self) -> WebServerControl {
        WebServerControl {
            state: Arc::clone(&self.state),
        }
    }

    /// Retourne une référence au [`PresentationCore`] partagé (notamment pour inspecter les flux actifs).
    #[must_use]
    pub fn presentation_core(&self) -> Arc<PresentationCore> {
        Arc::clone(&self.state.core)
    }

    /// Exécute la boucle serveur jusqu'à résolution de `shutdown`, puis ferme proprement les
    /// connexions et flux SSE sans jamais arrêter `unleashd` (`INV-032`).
    ///
    /// # Errors
    /// Retourne [`WebError`] en cas d'erreur critique de la boucle d'acceptation.
    pub async fn serve_until<F>(mut self, shutdown: F) -> Result<(), WebError>
    where
        F: Future<Output = ()>,
    {
        // Zéroïse le code initial dès l'entrée dans la boucle serveur (il a déjà été remis à l'opérateur).
        self.initial_one_time_code = None;
        let conn_semaphore = Arc::new(Semaphore::new(self.state.max_concurrent_connections));
        let mut connections = JoinSet::new();
        tokio::pin!(shutdown);

        tracing::info!(
            listen_addr = %self.state.bound_addr,
            auth_mode = %self.state.auth.mode(),
            tls = self.state.is_native_tls,
            remote_mode = self.state.remote_mode,
            max_concurrent_connections = self.state.max_concurrent_connections,
            "Hôte Web unleash-web démarré"
        );

        let pending_flush_handle = spawn_session_maintenance_task(
            Arc::clone(&self.state.sessions),
            Arc::clone(&self.state.core),
            !matches!(self.state.auth, AuthRuntime::PersistentConfinedUi(_)),
            self.state.shutdown_rx.clone(),
        );

        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => {
                    tracing::info!(
                        listen_addr = %self.state.bound_addr,
                        "Arrêt propre de unleash-web demandé (unleashd préservé)"
                    );
                    break;
                }
                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok((stream, peer_addr)) => {
                            if let Ok(permit) = Arc::clone(&conn_semaphore).try_acquire_owned() {
                                let state = Arc::clone(&self.state);
                                let tls = self.tls_acceptor.clone();
                                connections.spawn(async move {
                                    let _permit = permit;
                                    serve_single_connection(stream, peer_addr, tls, state).await;
                                });
                            } else {
                                tracing::warn!(
                                    error_code = "HTTP_CONNECTION_LIMIT_REACHED",
                                    peer_addr = %peer_addr,
                                    max_concurrent_connections = self.state.max_concurrent_connections,
                                    "Plafond de connexions TCP simultanées atteint : socket fermée"
                                );
                                drop(stream);
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                error_code = "HTTP_ACCEPT_FAILED",
                                error = %err,
                                "Échec accept TCP sur unleash-web"
                            );
                        }
                    }
                }
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        }

        drop(self.listener);
        let _ = self.shutdown_tx.send(true);
        pending_flush_handle.abort();
        let _ = pending_flush_handle.await;
        self.state.core.stop_all_streams();
        if tokio::time::timeout(HTTP_DRAIN_TIMEOUT, async {
            while connections.join_next().await.is_some() {}
        })
        .await
        .is_err()
        {
            connections.shutdown().await;
        }
        Ok(())
    }
}

fn spawn_session_maintenance_task(
    sessions: Arc<SessionStore>,
    core: Arc<PresentationCore>,
    sweep_sse_sessions: bool,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    if sessions.pending_revocation_count() > 0 {
                        let sessions_for_blocking = Arc::clone(&sessions);
                        if let Ok(settled) = tokio::task::spawn_blocking(move || {
                            sessions_for_blocking.flush_pending_revocations()
                        })
                        .await
                            && settled > 0
                        {
                            tracing::info!(
                                settled,
                                "Obligations de révocation de session en attente propagées au registre partagé"
                            );
                        }
                    }
                    // AUD-P5-UNLEASH-005 : révoque immédiatement tout flux SSE dont la session
                    // a expiré (TTL absolu / inactivité) ou a été révoquée sur un autre réplica HA.
                    if sweep_sse_sessions {
                        let (_, per_session) = core.active_stream_counts();
                        if !per_session.is_empty() {
                            let sids: Vec<String> = per_session.into_keys().collect();
                            let sessions_for_check = Arc::clone(&sessions);
                            if let Ok(expired_sids) = tokio::task::spawn_blocking(move || {
                                let _ = sessions_for_check.purge_expired();
                                sids.into_iter()
                                    .filter(|sid| !sessions_for_check.is_session_id_active_checked(sid))
                                    .collect::<Vec<_>>()
                            })
                            .await
                            {
                                for sid in expired_sids {
                                    let cancelled = core.cancel_session_streams(&sid);
                                    if cancelled > 0 {
                                        tracing::info!(
                                            cancelled,
                                            "Flux SSE révoqués après expiration ou révocation HA de session"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

fn build_tls_acceptor(material: &LoadedTlsMaterial) -> Result<TlsAcceptor, WebError> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&material.cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| WebError::Tls(format!("certificat PEM invalide : {err}")))?;
    if certs.is_empty() {
        return Err(WebError::Tls(String::from(
            "aucun certificat trouvé dans tls.cert_file",
        )));
    }
    let key = PrivateKeyDer::from_pem_slice(&material.key_pem)
        .map_err(|err| WebError::Tls(format!("clé privée PEM invalide : {err}")))?;

    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[
            &tokio_rustls::rustls::version::TLS13,
            &tokio_rustls::rustls::version::TLS12,
        ])
        .map_err(|err| WebError::Tls(format!("versions TLS invalides : {err}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|err| WebError::Tls(format!("paire certificat/clé TLS invalide : {err}")))?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

async fn serve_single_connection(
    tcp: tokio::net::TcpStream,
    peer_addr: SocketAddr,
    tls_acceptor: Option<TlsAcceptor>,
    state: Arc<WebAppState>,
) {
    let _ = tcp.set_nodelay(true);
    let shutdown = state.shutdown_rx.clone();
    let svc = service_fn(move |req: Request<Incoming>| {
        let st = Arc::clone(&state);
        async move { Ok::<_, std::convert::Infallible>(handle_request(req, peer_addr, st).await) }
    });

    if let Some(acceptor) = tls_acceptor {
        let Ok(Ok(tls_stream)) =
            tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await
        else {
            return;
        };
        serve_http1(tls_stream, svc, shutdown).await;
    } else {
        serve_http1(tcp, svc, shutdown).await;
    }
}

async fn serve_http1<I, S, B>(stream: I, svc: S, mut shutdown: watch::Receiver<bool>)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    S: Service<Request<Incoming>, Response = Response<B>, Error = std::convert::Infallible>,
    B: hyper::body::Body + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HTTP_HEADER_READ_TIMEOUT);
    let connection = builder.serve_connection(TokioIo::new(stream), svc);
    tokio::pin!(connection);
    tokio::select! {
        biased;
        _ = shutdown.wait_for(|stopped| *stopped) => connection.as_mut().graceful_shutdown(),
        _ = &mut connection => return,
    }
    let _ = connection.await;
}

const HEADER_X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
const HEADER_TRACEPARENT: HeaderName = HeaderName::from_static("traceparent");

fn extract_incoming_data_workspace_id(headers: &HeaderMap, state: &WebAppState) -> Option<String> {
    match &state.auth {
        AuthRuntime::PersistentConfinedUi(proxy_auth) => headers
            .get(crate::auth::aiguard_proxy::HEADER_AIGUARD_DATA_WORKSPACE_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .or_else(|| {
                proxy_auth
                    .config()
                    .data_workspace_id
                    .map(|id| id.hyphenated().to_string())
            }),
        _ => headers
            .get("x-unleash-workspace")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
    }
}

async fn handle_request(
    req: Request<Incoming>,
    peer_addr: SocketAddr,
    state: Arc<WebAppState>,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let started = Instant::now();
    let method_str = req.method().as_str().to_owned();
    let clean_path = strip_query_string(req.uri().path()).to_owned();
    let stripped_path = strip_configured_base_path(&clean_path, state.base_path.as_deref());

    let incoming_req_id = req
        .headers()
        .get(&HEADER_X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let incoming_traceparent = req
        .headers()
        .get(&HEADER_TRACEPARENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let is_kube_probe = req
        .headers()
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ua| ua.starts_with("kube-probe/"));
    let incoming_tenant_id = match &state.auth {
        AuthRuntime::PersistentConfinedUi(_) => req
            .headers()
            .get("x-aiguard-tenant-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
        _ => None,
    };
    let incoming_data_workspace_id = extract_incoming_data_workspace_id(req.headers(), &state);
    let actor_type = resolve_http_actor_type(req.headers(), &state, is_kube_probe);

    let trace_ctx = TraceContext::from_incoming(
        incoming_req_id.as_deref(),
        incoming_traceparent.as_deref(),
        incoming_tenant_id.as_deref(),
    )
    .with_workspace_id(incoming_data_workspace_id.as_deref());
    let is_untraced_kube_probe_healthz = is_kube_probe
        && method_str == "GET"
        && stripped_path == "/api/v1/healthz"
        && incoming_req_id.is_none()
        && incoming_traceparent.is_none();

    let span = tracing::info_span!(
        "http.request",
        request_id = trace_ctx.request_id.as_str(),
        trace_id = trace_ctx.trace_id.as_str(),
        span_id = trace_ctx.span_id.as_str(),
        parent_span_id = tracing::field::Empty,
        tenant_id = tracing::field::Empty,
        workspace_id = tracing::field::Empty,
    );
    if let Some(ref parent_span) = trace_ctx.parent_span_id {
        span.record("parent_span_id", parent_span.as_str());
    }
    if let Some(ref tenant_id) = trace_ctx.tenant_id {
        span.record("tenant_id", tenant_id.as_str());
    }
    if let Some(ref workspace_id) = trace_ctx.workspace_id {
        span.record("workspace_id", workspace_id.as_str());
    }

    let mut response = if is_untraced_kube_probe_healthz {
        handle_request_inner(req, peer_addr, state)
            .instrument(span.clone())
            .await
    } else {
        scope_trace_context(
            trace_ctx.clone(),
            handle_request_inner(req, peer_addr, state),
        )
        .instrument(span.clone())
        .await
    };

    if let Ok(val) = HeaderValue::from_str(&trace_ctx.request_id) {
        response.headers_mut().insert(HEADER_X_REQUEST_ID, val);
    }
    if let Ok(val) = HeaderValue::from_str(&trace_ctx.traceparent()) {
        response.headers_mut().insert(HEADER_TRACEPARENT, val);
    }

    let status = response.status().as_u16();
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    span.in_scope(|| {
        emit_http_request_completed_log(
            &method_str,
            &clean_path,
            status,
            duration_ms,
            actor_type,
            is_untraced_kube_probe_healthz,
        );
    });

    response
}

fn emit_http_request_completed_log(
    http_method: &str,
    http_path: &str,
    http_status: u16,
    duration_ms: u64,
    actor_type: &'static str,
    is_untraced_kube_probe_healthz: bool,
) {
    if http_status >= 500 {
        tracing::error!(
            http_method,
            http_path,
            http_status,
            duration_ms,
            actor_type,
            error_code = http_status_error_code(http_status),
            "http.request.completed"
        );
    } else if http_status >= 400 {
        tracing::warn!(
            http_method,
            http_path,
            http_status,
            duration_ms,
            actor_type,
            error_code = http_status_error_code(http_status),
            "http.request.completed"
        );
    } else if is_untraced_kube_probe_healthz {
        tracing::debug!(
            http_method,
            http_path,
            http_status,
            duration_ms,
            actor_type,
            "http.request.completed"
        );
    } else {
        tracing::info!(
            http_method,
            http_path,
            http_status,
            duration_ms,
            actor_type,
            "http.request.completed"
        );
    }
}

fn resolve_http_actor_type(
    headers: &HeaderMap,
    state: &WebAppState,
    is_kube_probe: bool,
) -> &'static str {
    if is_kube_probe {
        return "service";
    }
    match &state.auth {
        AuthRuntime::PersistentConfinedUi(_) => {
            if headers.contains_key("x-aiguard-owner-principal") {
                "user"
            } else {
                "anonymous"
            }
        }
        AuthRuntime::None { .. } => "user",
        _ => {
            let has_session_cookie = extract_cookie(headers, session_cookie_name(true)).is_some()
                || extract_cookie(headers, session_cookie_name(false)).is_some();
            if has_session_cookie {
                "user"
            } else {
                "anonymous"
            }
        }
    }
}

const fn http_status_error_code(status: u16) -> &'static str {
    match status {
        400 => "HTTP_BAD_REQUEST",
        401 => "HTTP_UNAUTHORIZED",
        403 => "HTTP_FORBIDDEN",
        404 => "HTTP_NOT_FOUND",
        405 => "HTTP_METHOD_NOT_ALLOWED",
        408 => "HTTP_REQUEST_TIMEOUT",
        409 => "HTTP_CONFLICT",
        413 => "HTTP_PAYLOAD_TOO_LARGE",
        426 => "HTTP_UPGRADE_REQUIRED",
        429 => "HTTP_TOO_MANY_REQUESTS",
        502 => "HTTP_BAD_GATEWAY",
        503 => "HTTP_SERVICE_UNAVAILABLE",
        504 => "HTTP_GATEWAY_TIMEOUT",
        500..=599 => "HTTP_INTERNAL_ERROR",
        _ => "HTTP_CLIENT_ERROR",
    }
}

async fn handle_request_inner(
    req: Request<Incoming>,
    peer_addr: SocketAddr,
    state: Arc<WebAppState>,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let trusted_proxy_cfg = match &state.auth {
        AuthRuntime::TrustedProxy(tp) => Some(tp.config()),
        _ => state.config.auth.trusted_proxy.as_ref(),
    };
    let peer = resolve_peer_context(
        peer_addr,
        req.headers(),
        state.is_native_tls,
        &state.config.trusted_proxies,
        trusted_proxy_cfg,
    );

    let is_persistent_confined = matches!(state.auth, AuthRuntime::PersistentConfinedUi(_));

    // 1. Validation anti-DNS-rebinding (`Host`) avant toute authentification ou routage.
    if let Err(err) = validate_host_header_for_mode(
        req.headers(),
        state.public_origin.as_ref(),
        state.bound_addr,
        is_persistent_confined,
    ) {
        tracing::warn!(
            error_code = "HOST_HEADER_REJECTED",
            client_ip = %peer.client_ip,
            path = %req.uri().path(),
            "Requête rejetée par garde Host anti-DNS-rebinding"
        );
        return build_error_response(&err, peer.is_secure);
    }

    // 1b. En mode `auth_mode = "none"` local (allow_unauthenticated_remote = false),
    //     refuser fail-closed toute requête hors loopback ou relayée par un reverse proxy distant.
    if is_local_none_off_loopback(req.headers(), &peer, &state) {
        tracing::warn!(
            error_code = "AUTH_LOOPBACK_REQUIRED",
            peer_ip = %peer.peer_addr.ip(),
            client_ip = %peer.client_ip,
            path = %req.uri().path(),
            "Requête refusée fail-closed : auth_mode=none strictement réservé au loopback direct"
        );
        return build_error_response(
            &HttpApiError::forbidden(
                "Accès refusé : auth_mode=none sans allow_unauthenticated_remote est réservé au loopback local direct.",
            ),
            peer.is_secure,
        );
    }

    let method = req.method().clone();
    let path = strip_configured_base_path(req.uri().path(), state.base_path.as_deref());

    // 1c. En mode `persistent_confined_ui`, vérifier la signature cryptographique AI-Guard
    //     sur TOUTE requête hors sonde `/api/v1/healthz` (y compris `/`, `/assets/*` et `/api/v1/*`).
    if let AuthRuntime::PersistentConfinedUi(ref proxy_auth) = state.auth
        && !(method == Method::GET && path == "/api/v1/healthz")
        && let Err(err) = proxy_auth.verify_headers(req.headers())
    {
        tracing::warn!(
            error_code = "AIGUARD_HMAC_REJECTED",
            client_ip = %peer.client_ip,
            path = %path,
            status = err.status.as_u16(),
            "Requête persistent_confined_ui refusée par vérification HMAC AI-Guard"
        );
        return build_error_response(&err, peer.is_secure);
    }

    // 2. Politique HTTPS obligatoire hors loopback / public_origin HTTPS.
    if state.https_required && !peer.is_secure {
        // Exception sondes de santé kubelet/HAProxy : GET /api/v1/healthz (ping daemon borné)
        // et GET /api/v1/auth/status -> JSON sans Set-Cookie.
        if method == Method::GET && path == "/api/v1/healthz" {
            return handle_healthz(&state, false).await;
        }
        if method == Method::GET && path == "/api/v1/auth/status" {
            let status = build_auth_status(&state, false, None, None, None);
            return build_json_response(StatusCode::OK, &status, false, &[], false);
        }
        let err = HttpApiError::upgrade_required(
            "HTTPS requis pour accéder à unleash-web hors loopback.",
        );
        return build_error_response(&err, false);
    }

    // 3. Protection anti-CSRF (`Origin` + `Sec-Fetch-Site`) avant authentification sur tout POST et SSE.
    if let Some(resp) = enforce_csrf_origin_gate(&method, &path, req.headers(), &peer, &state) {
        return resp;
    }

    // 4. Routage fermé (aucun proxy générique).
    route_request(method, &path, req, &peer, &state).await
}

fn strip_configured_base_path(raw_path: &str, base_path: Option<&str>) -> String {
    let Some(prefix) = base_path.filter(|p| !p.is_empty() && *p != "/") else {
        return raw_path.to_owned();
    };
    if raw_path == prefix {
        return String::from("/");
    }
    if let Some(rest) = raw_path.strip_prefix(prefix)
        && rest.starts_with('/')
    {
        return rest.to_owned();
    }
    raw_path.to_owned()
}

fn enforce_csrf_origin_gate(
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> Option<Response<BoxBody<Bytes, std::io::Error>>> {
    let require_origin = if *method == Method::POST {
        true
    } else if *method == Method::GET && path == "/api/v1/events" {
        false
    } else {
        return None;
    };
    let allow_confined_proxy_origin = matches!(state.auth, AuthRuntime::PersistentConfinedUi(_));
    if let Err(err) = validate_origin_and_fetch_site_for_mode(
        headers,
        state.public_origin.as_ref(),
        state.bound_addr,
        peer.is_secure,
        require_origin,
        allow_confined_proxy_origin,
    ) {
        tracing::warn!(
            error_code = "ORIGIN_CHECK_REJECTED",
            client_ip = %peer.client_ip,
            path = %path,
            "Requête rejetée par garde Origin/Sec-Fetch-Site"
        );
        return Some(build_error_response(&err, peer.is_secure));
    }
    None
}

async fn route_request(
    method: Method,
    path: &str,
    req: Request<Incoming>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    match (method, path) {
        (Method::GET, "/api/v1/healthz") => handle_healthz(state, peer.is_secure).await,
        (Method::GET, "/api/v1/auth/status") => {
            handle_auth_status(req.headers(), peer, state).await
        }
        (Method::POST, "/api/v1/auth/login") => handle_auth_login(req, peer, state).await,
        (Method::GET, "/api/v1/auth/oidc/login") => handle_oidc_login(peer, state).await,
        (Method::GET, "/api/v1/auth/oidc/callback") => {
            handle_oidc_callback(req.uri().query(), req.headers(), peer, state).await
        }
        (Method::POST, "/api/v1/auth/logout") => {
            handle_auth_logout(req.headers(), peer, state).await
        }
        (Method::GET, "/api/v1/operations") => {
            handle_list_operations(req.headers(), peer, state).await
        }
        (Method::POST, "/api/v1/markdown") => handle_markdown(req, peer, state).await,
        (Method::GET, "/api/v1/events") => handle_sse_events(req, peer, state).await,
        (Method::POST, "/api/v1/secrets/import-write-only") => {
            handle_secret_import_write_only(req, peer, state).await
        }
        (Method::POST, p) if p.starts_with("/api/v1/query/") => {
            let op = p.strip_prefix("/api/v1/query/").unwrap_or("").to_owned();
            handle_query_operation(op, req, peer, state).await
        }
        (Method::POST, p) if p.starts_with("/api/v1/command/") => {
            let op = p.strip_prefix("/api/v1/command/").unwrap_or("").to_owned();
            handle_command_operation(op, req, peer, state).await
        }
        (_, p) if p.starts_with("/api/") => {
            let err = if is_known_api_path(p) {
                HttpApiError::method_not_allowed()
            } else {
                HttpApiError::not_found("Route API introuvable.")
            };
            build_error_response(&err, peer.is_secure)
        }
        (Method::GET, p) => handle_static_asset(p.to_owned(), peer.is_secure, state, false).await,
        (Method::HEAD, p) => handle_static_asset(p.to_owned(), peer.is_secure, state, true).await,
        _ => build_error_response(&HttpApiError::method_not_allowed(), peer.is_secure),
    }
}

fn is_known_api_path(path: &str) -> bool {
    matches!(
        path,
        "/api/v1/healthz"
            | "/api/v1/auth/status"
            | "/api/v1/auth/login"
            | "/api/v1/auth/oidc/login"
            | "/api/v1/auth/oidc/callback"
            | "/api/v1/auth/logout"
            | "/api/v1/operations"
            | "/api/v1/markdown"
            | "/api/v1/events"
            | "/api/v1/secrets/import-write-only"
    ) || path.starts_with("/api/v1/query/")
        || path.starts_with("/api/v1/command/")
}

async fn handle_healthz(
    state: &WebAppState,
    is_secure: bool,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    const HEALTHZ_DAEMON_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
    match state
        .core
        .probe_daemon_health(HEALTHZ_DAEMON_PROBE_TIMEOUT)
        .await
    {
        Ok(()) => build_json_response(
            StatusCode::OK,
            &serde_json::json!({
                "status": "ok",
                "daemon": "reachable",
            }),
            is_secure,
            &[],
            false,
        ),
        Err(err) => {
            tracing::warn!(
                error_code = "DAEMON_HEALTHZ_UNAVAILABLE",
                error = %err,
                "Sonde /api/v1/healthz en échec : daemon injoignable ou figé"
            );
            build_json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &serde_json::json!({
                    "status": "degraded",
                    "daemon": "unavailable",
                }),
                is_secure,
                &[],
                false,
            )
        }
    }
}

fn is_local_none_off_loopback(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> bool {
    if !matches!(
        state.auth,
        AuthRuntime::None {
            unauthenticated_remote: false,
            ..
        }
    ) {
        return false;
    }
    if !peer.peer_addr.ip().to_canonical().is_loopback()
        || !peer.client_ip.to_canonical().is_loopback()
    {
        return true;
    }
    headers.contains_key("x-forwarded-for")
        || headers.contains_key("forwarded")
        || headers.contains_key("x-real-ip")
        || headers.contains_key("x-forwarded-host")
}

/// OPUS-024 : compare en temps constant l'empreinte du jeton `Authorization: Bearer` présenté.
fn presented_launch_token_matches(headers: &HeaderMap, expected_sha256: &[u8; 32]) -> bool {
    use subtle::ConstantTimeEq as _;
    headers
        .get(http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|presented| {
            bool::from(sha256_digest(presented.trim().as_bytes()).ct_eq(expected_sha256))
        })
}

fn sanitize_human_display_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 128 || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn build_auth_status(
    state: &WebAppState,
    authenticated: bool,
    actor_label: Option<String>,
    display_name: Option<String>,
    csrf_token: Option<String>,
) -> WebAuthStatus {
    build_auth_status_with_access(
        state,
        authenticated,
        actor_label,
        display_name,
        false,
        csrf_token,
    )
}

fn build_auth_status_with_access(
    state: &WebAppState,
    authenticated: bool,
    actor_label: Option<String>,
    display_name: Option<String>,
    read_only: bool,
    csrf_token: Option<String>,
) -> WebAuthStatus {
    build_auth_status_with_workspaces(
        state,
        authenticated,
        actor_label,
        display_name,
        read_only,
        csrf_token,
        Vec::new(),
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Construit le contrat JSON complet WebAuthStatus incluant data_workspace_scope (Mandat 55)"
)]
fn build_auth_status_with_workspaces(
    state: &WebAppState,
    authenticated: bool,
    actor_label: Option<String>,
    display_name: Option<String>,
    read_only: bool,
    csrf_token: Option<String>,
    authorized_workspaces: Vec<String>,
    requested_workspace: Option<&str>,
) -> WebAuthStatus {
    let persistent_workspace = match &state.auth {
        AuthRuntime::PersistentConfinedUi(proxy_auth) => {
            let cfg = proxy_auth.config();
            let label = cfg
                .workspace_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| String::from("Workspace persistant"), ToOwned::to_owned);
            Some(PersistentWorkspaceStatus {
                workspace_id: cfg.workspace_id.to_string(),
                tenant_id: cfg.tenant_id.to_string(),
                label,
                return_url: cfg.return_url.clone(),
                guardport_mode: String::from("required_fail_closed"),
                c14_relay_configured: cfg.c14_relay_configured,
                model_profile_id: cfg.model_profile_id.clone(),
                allow_local_api_keys: cfg.allow_local_api_keys,
                data_workspace_id: cfg.data_workspace_id.map(|id| id.to_string()),
                data_workspace_slug: cfg.data_workspace_slug.clone(),
                data_workspace_label: cfg.data_workspace_label.clone(),
                allow_public_workspace_read: cfg.allow_public_workspace_read,
            })
        }
        _ => None,
    };
    let data_workspace_scope = build_data_workspace_scope_status(
        state,
        authenticated,
        authorized_workspaces,
        requested_workspace,
    );
    let scribe_public_url = if authenticated {
        std::env::var("OVPT_SCRIBE_PUBLIC_URL")
            .ok()
            .as_deref()
            .and_then(crate::auth::sanitize_scribe_public_url)
    } else {
        None
    };
    WebAuthStatus {
        auth_mode: state.auth.mode(),
        authenticated,
        actor_label,
        display_name: if authenticated { display_name } else { None },
        read_only: authenticated && read_only,
        csrf_token,
        unauthenticated_remote_warning: state.auth.unauthenticated_remote_warning(),
        remote_mode: state.remote_mode,
        secure_context_required_for_clipboard: true,
        capabilities: WebCapabilities {
            secret_write_only: state.config.allow_web_secret_write_only && !read_only,
            remote_oauth: false,
            local_only_enforced: resolve_local_only_enforced(
                state,
                persistent_workspace
                    .as_ref()
                    .and_then(|pw| pw.return_url.as_deref()),
            ),
            openrouter_free_only: is_openrouter_free_only_env(),
        },
        persistent_workspace,
        scribe_public_url,
        data_workspace_scope,
    }
}

fn host_has_airgap_label(host: &str) -> bool {
    host.split('.').any(|label| {
        label
            .split(['-', '_'])
            .any(|token| token.eq_ignore_ascii_case("airgap"))
    })
}

fn url_host_is_airgap(raw: &str) -> bool {
    Url::parse(raw.trim())
        .ok()
        .and_then(|parsed| parsed.host_str().map(host_has_airgap_label))
        .unwrap_or(false)
}

fn is_local_only_enforced_from(
    ovpt_stack: Option<&str>,
    allow_external: Option<&str>,
    egress_cloud_allowed: Option<&str>,
    confined_urls: &[Option<&str>],
) -> bool {
    let airgap_stack = ovpt_stack.is_some_and(|raw| raw.trim().eq_ignore_ascii_case("airgap"));
    let flag_false = |raw: Option<&str>| {
        raw.is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "false" | "0" | "no" | "off"
            )
        })
    };
    let airgap_endpoint = confined_urls
        .iter()
        .flatten()
        .any(|raw| url_host_is_airgap(raw));
    airgap_stack
        || flag_false(allow_external)
        || flag_false(egress_cloud_allowed)
        || airgap_endpoint
}

fn resolve_local_only_enforced(state: &WebAppState, return_url: Option<&str>) -> bool {
    let ovpt_stack = std::env::var("OVPT_STACK").ok();
    let allow_external = std::env::var("AIFM_ALLOW_EXTERNAL").ok();
    let egress_cloud_allowed = std::env::var("AIFM_EGRESS_CLOUD_ALLOWED").ok();
    let c14_relay_url = std::env::var("UNLEASH_C14_RELAY_URL").ok();
    let guard_url = std::env::var("UNLEASH_GUARD_URL").ok();
    let public_origin = state.public_origin.as_ref().map(|o| o.serialized.as_str());
    is_local_only_enforced_from(
        ovpt_stack.as_deref(),
        allow_external.as_deref(),
        egress_cloud_allowed.as_deref(),
        &[
            c14_relay_url.as_deref(),
            guard_url.as_deref(),
            return_url,
            public_origin,
        ],
    )
}

fn humanize_workspace_slug(slug: &str) -> String {
    let trimmed = slug.trim();
    if trimmed.eq_ignore_ascii_case("public") {
        return String::from("Commun");
    }
    if trimmed.is_empty() || uuid::Uuid::parse_str(trimmed).is_ok() {
        return String::from("Workspace actif");
    }
    let stripped = trimmed
        .strip_prefix("ws-")
        .or_else(|| trimmed.strip_prefix("ws_"))
        .unwrap_or(trimmed);
    let words: Vec<String> = stripped
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.len() <= 3 && part.chars().all(|c| c.is_ascii_alphabetic()) {
                part.to_ascii_uppercase()
            } else {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => {
                        let mut out = first.to_uppercase().to_string();
                        out.push_str(chars.as_str());
                        out
                    }
                    None => String::new(),
                }
            }
        })
        .collect();
    if words.is_empty() {
        String::from("Workspace actif")
    } else {
        words.join(" ")
    }
}

fn persistent_confined_workspace_key(
    cfg: &crate::config::PersistentConfinedUiConfig,
) -> Option<String> {
    cfg.data_workspace_slug
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            cfg.data_workspace_id
                .map(|id| id.hyphenated().to_string().to_ascii_lowercase())
        })
}

fn build_data_workspace_scope_status(
    state: &WebAppState,
    authenticated: bool,
    authorized_workspaces: Vec<String>,
    requested_workspace: Option<&str>,
) -> Option<DataWorkspaceScopeStatus> {
    if !authenticated {
        return None;
    }
    if let AuthRuntime::PersistentConfinedUi(ref proxy_auth) = state.auth {
        let cfg = proxy_auth.config();
        if let Some(slug) = persistent_confined_workspace_key(cfg) {
            let label = cfg
                .data_workspace_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && uuid::Uuid::parse_str(s).is_err())
                .map_or_else(|| humanize_workspace_slug(&slug), ToOwned::to_owned);
            return Some(DataWorkspaceScopeStatus {
                workspace_id: cfg.data_workspace_id.map(|id| id.to_string()),
                slug,
                label,
                allow_public_workspace_read: cfg.allow_public_workspace_read,
                confined: true,
                authorized_workspaces: Vec::new(),
            });
        }
        return None;
    }

    if let Some(first_ws) = authorized_workspaces.first() {
        let active_slug = requested_workspace
            .map(|w| w.trim().to_ascii_lowercase())
            .filter(|w| authorized_workspaces.iter().any(|allowed| allowed == w))
            .unwrap_or_else(|| first_ws.clone());
        let label = humanize_workspace_slug(&active_slug);
        let allow_public = authorized_workspaces.iter().any(|w| w == "public");
        return Some(DataWorkspaceScopeStatus {
            workspace_id: None,
            slug: active_slug,
            label,
            allow_public_workspace_read: allow_public,
            confined: false,
            authorized_workspaces,
        });
    }
    None
}

fn effective_origin_for_request(state: &WebAppState, is_secure: bool) -> String {
    if let Some(ref origin) = state.public_origin {
        return origin.serialized.clone();
    }
    let scheme = if is_secure { "https" } else { "http" };
    format!("{scheme}://{}", state.bound_addr)
}

async fn run_sessions_blocking<T, F>(sessions: &Arc<SessionStore>, op: F) -> Result<T, HttpApiError>
where
    T: Send + 'static,
    F: FnOnce(&SessionStore) -> T + Send + 'static,
{
    let sessions_owned = Arc::clone(sessions);
    tokio::task::spawn_blocking(move || op(&sessions_owned))
        .await
        .map_err(|_| HttpApiError::internal("Tâche de registre de sessions interrompue."))
}

async fn resolve_active_session(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> Result<Option<(String, SessionSnapshot)>, HttpApiError> {
    if is_local_none_off_loopback(headers, peer, state) {
        return Ok(None);
    }
    let cookie_name = session_cookie_name(peer.is_secure);
    let Some(raw_token) = extract_cookie(headers, cookie_name) else {
        return Ok(None);
    };
    let lookup_token = raw_token.clone();
    let Some(snapshot) = run_sessions_blocking(&state.sessions, move |s| {
        s.get_and_touch_checked(&lookup_token)
    })
    .await?
    .map_err(|_| {
        tracing::warn!(
            error_code = "SESSION_REGISTRY_UNAVAILABLE",
            client_ip = %peer.client_ip,
            "Registre partagé de sessions indisponible : accès refusé fail-closed"
        );
        HttpApiError::service_unavailable("Registre partagé de sessions indisponible.")
    })?
    else {
        return Ok(None);
    };
    if let AuthRuntime::TrustedProxy(ref tp) = state.auth {
        match tp.authenticate(peer) {
            Ok(current_actor) if current_actor == snapshot.actor_label => {}
            _ => {
                let revoke_token = raw_token.clone();
                if let Some(revoked) =
                    run_sessions_blocking(&state.sessions, move |s| s.revoke(&revoke_token)).await?
                {
                    state.core.cancel_session_streams(&revoked.session_id);
                }
                return Ok(None);
            }
        }
    }
    Ok(Some((raw_token, snapshot)))
}

async fn resolve_session_for_logout(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> Result<Option<(String, SessionSnapshot)>, HttpApiError> {
    if is_local_none_off_loopback(headers, peer, state) {
        return Ok(None);
    }
    let cookie_name = session_cookie_name(peer.is_secure);
    let Some(raw_token) = extract_cookie(headers, cookie_name) else {
        return Ok(None);
    };
    let lookup_token = raw_token.clone();
    let Some(snapshot) = run_sessions_blocking(&state.sessions, move |s| {
        match s.get_and_touch_checked(&lookup_token) {
            Ok(found) => found,
            Err(_) => {
                // Registre partagé temporairement indisponible (`ASTRA-144`) : autorise la
                // résolution locale/signée en lecture seule afin que `POST /api/v1/auth/logout`
                // puisse révoquer localement et journaliser l'obligation durable au lieu de 503.
                s.resolve_for_logout(&lookup_token)
            }
        }
    })
    .await?
    else {
        return Ok(None);
    };
    if let AuthRuntime::TrustedProxy(ref tp) = state.auth {
        match tp.authenticate(peer) {
            Ok(current_actor) if current_actor == snapshot.actor_label => {}
            _ => {
                let revoke_token = raw_token.clone();
                if let Some(revoked) =
                    run_sessions_blocking(&state.sessions, move |s| s.revoke(&revoke_token)).await?
                {
                    state.core.cancel_session_streams(&revoked.session_id);
                }
                return Ok(None);
            }
        }
    }
    Ok(Some((raw_token, snapshot)))
}

fn is_openrouter_free_only_env() -> bool {
    std::env::var("OPENROUTER_FREE_ONLY").is_ok_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn enforce_provider_profile_web_guards(
    state: &WebAppState,
    payload: &serde_json::Map<String, serde_json::Value>,
    actor_label: &str,
) -> Result<(), HttpApiError> {
    let provider_kind = payload
        .get("provider_kind")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let placement_class = payload
        .get("placement_class")
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let locality = payload
        .get("locality")
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let endpoint = payload
        .get("endpoint")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    let model = payload
        .get("model")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();

    let is_external_cloud = match placement_class.as_deref() {
        Some("external_cloud") => true,
        Some("local_loopback" | "self_hosted_private") => false,
        _ => {
            if locality.as_deref() == Some("local_only") {
                false
            } else {
                matches!(
                    provider_kind.as_str(),
                    "openai"
                        | "anthropic"
                        | "openrouter"
                        | "google_gemini"
                        | "google_vertex"
                        | "azure_openai"
                        | "bedrock"
                )
            }
        }
    };

    if resolve_local_only_enforced(state, None) && is_external_cloud {
        tracing::warn!(
            error_code = "AIRGAP_EXTERNAL_CLOUD_FORBIDDEN",
            actor = %actor_label,
            provider_kind = %provider_kind,
            "SetProviderProfile cloud externe refusé en mode Airgap / local_only (AUD-P5-UNLEASH-001)"
        );
        return Err(HttpApiError::forbidden(
            "Mode Airgap / local_only actif : l'enregistrement d'un fournisseur Cloud externe est interdit.",
        ));
    }

    let endpoint_is_openrouter = Url::parse(endpoint)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|h| h == "openrouter.ai" || h.ends_with(".openrouter.ai"));
    if is_openrouter_free_only_env() && (provider_kind == "openrouter" || endpoint_is_openrouter) {
        let is_free = !model.is_empty()
            && (model.ends_with(":free") || model.eq_ignore_ascii_case("openrouter/free"));
        if !is_free {
            tracing::warn!(
                error_code = "OPENROUTER_FREE_ONLY_VIOLATION",
                actor = %actor_label,
                model = %model,
                "SetProviderProfile OpenRouter non-:free refusé (OPENROUTER_FREE_ONLY=true, AUD-P5-UNLEASH-003)"
            );
            return Err(HttpApiError::forbidden(
                "Politique OPENROUTER_FREE_ONLY active : seuls les modèles OpenRouter `:free` (ou `openrouter/free`) sont autorisés.",
            ));
        }
    }
    Ok(())
}

fn verify_value_workspace_scope(
    value: &serde_json::Value,
    authorized_workspaces: &[String],
    actor_label: &str,
) -> Result<(), HttpApiError> {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "workspace" | "workspace_slug" | "data_workspace_slug"
                ) && let Some(raw) = v
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    && !authorized_workspaces.iter().any(|ws| ws == &raw)
                {
                    tracing::warn!(
                        error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                        actor = %actor_label,
                        payload_field = %k,
                        requested_workspace = %raw,
                        "Accès refusé : workspace dans le corps de requête hors périmètre OIDC (AUD-P5-UNLEASH-002)"
                    );
                    return Err(HttpApiError::forbidden(
                        "Accès refusé : workspace non autorisé pour votre session OIDC.",
                    ));
                }
                verify_value_workspace_scope(v, authorized_workspaces, actor_label)?;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                verify_value_workspace_scope(item, authorized_workspaces, actor_label)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn verify_payload_workspace_scope(
    payload: &serde_json::Map<String, serde_json::Value>,
    authorized_workspaces: &[String],
    actor_label: &str,
) -> Result<(), HttpApiError> {
    if authorized_workspaces.is_empty() {
        return Ok(());
    }
    for (k, v) in payload {
        if matches!(
            k.as_str(),
            "workspace" | "workspace_slug" | "data_workspace_slug"
        ) && let Some(raw) = v
            .as_str()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            && !authorized_workspaces.iter().any(|ws| ws == &raw)
        {
            tracing::warn!(
                error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                actor = %actor_label,
                payload_field = %k,
                requested_workspace = %raw,
                "Accès refusé : workspace dans le corps de requête hors périmètre OIDC (AUD-P5-UNLEASH-002)"
            );
            return Err(HttpApiError::forbidden(
                "Accès refusé : workspace non autorisé pour votre session OIDC.",
            ));
        }
        verify_value_workspace_scope(v, authorized_workspaces, actor_label)?;
    }
    Ok(())
}

fn verify_session_workspace_and_csrf(
    headers: &HeaderMap,
    query_workspace: Option<&str>,
    peer: &PeerContext,
    snapshot: &SessionSnapshot,
    confined_workspace_slug: Option<&str>,
    require_csrf: bool,
    require_workspace_when_scoped: bool,
) -> Result<Option<String>, HttpApiError> {
    let presented_ws = headers
        .get("x-unleash-workspace")
        .and_then(|v| v.to_str().ok())
        .or(query_workspace)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut active_workspace: Option<String> = None;

    if let Some(confined_slug) = confined_workspace_slug {
        let expected = confined_slug.trim().to_ascii_lowercase();
        if let Some(ref raw_ws) = presented_ws
            && raw_ws != &expected
        {
            tracing::warn!(
                error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                actor = %snapshot.actor_label,
                expected_workspace = %expected,
                requested_workspace = %raw_ws,
                "Accès refusé : workspace demandé différent du workspace confiné AI-Guard (AUD-P5-UNLEASH-002)"
            );
            return Err(HttpApiError::forbidden(
                "Accès refusé : workspace non autorisé pour cet atelier confiné.",
            ));
        }
        if !expected.is_empty() {
            active_workspace = Some(expected);
        }
    }

    if active_workspace.is_none() && !snapshot.authorized_workspaces.is_empty() {
        match presented_ws {
            Some(raw_ws) => {
                let allowed = snapshot
                    .authorized_workspaces
                    .iter()
                    .any(|ws| ws == &raw_ws);
                if !allowed {
                    tracing::warn!(
                        error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                        actor = %snapshot.actor_label,
                        requested_workspace = %raw_ws,
                        "Accès refusé : workspace OIDC non autorisé pour cette session"
                    );
                    return Err(HttpApiError::forbidden(
                        "Accès refusé : workspace non autorisé pour votre session OIDC.",
                    ));
                }
                active_workspace = Some(raw_ws);
            }
            None if require_workspace_when_scoped => {
                tracing::warn!(
                    error_code = "WORKSPACE_HEADER_REQUIRED",
                    actor = %snapshot.actor_label,
                    authorized_count = snapshot.authorized_workspaces.len(),
                    "Accès refusé : en-tête X-Unleash-Workspace obligatoire pour toute session scopée par workspace (AUD-P5-UNLEASH-002)"
                );
                return Err(HttpApiError::forbidden(
                    "En-tête X-Unleash-Workspace obligatoire pour une session scopée par workspace.",
                ));
            }
            None => {}
        }
    }
    if require_csrf {
        let Some(presented) = extract_csrf_header(headers) else {
            tracing::warn!(
                error_code = "CSRF_HEADER_MISSING",
                actor = %snapshot.actor_label,
                client_ip = %peer.client_ip,
                "En-tête X-Unleash-CSRF manquant"
            );
            return Err(HttpApiError::forbidden("En-tête X-Unleash-CSRF manquant."));
        };
        if !constant_time_eq_str(&presented, snapshot.csrf_token.as_str()) {
            tracing::warn!(
                error_code = "CSRF_TOKEN_INVALID",
                actor = %snapshot.actor_label,
                client_ip = %peer.client_ip,
                "Jeton X-Unleash-CSRF invalide"
            );
            return Err(HttpApiError::forbidden("Jeton X-Unleash-CSRF invalide."));
        }
    }
    Ok(active_workspace)
}

fn load_workspace_projects_from_file(path: &Path) -> HashMap<ProjectId, String> {
    let Ok(bytes) = std::fs::read(path) else {
        return HashMap::new();
    };
    let Ok(raw_map) = serde_json::from_slice::<HashMap<String, String>>(&bytes) else {
        return HashMap::new();
    };
    raw_map
        .into_iter()
        .filter_map(|(k, v)| {
            let pid = uuid::Uuid::parse_str(k.trim())
                .ok()
                .map(ProjectId::from_uuid)?;
            let slug = v.trim().to_ascii_lowercase();
            (!slug.is_empty()).then_some((pid, slug))
        })
        .collect()
}

fn persist_workspace_project_to_file(path: &Path, project_id: ProjectId, ws: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let lock_path = path.with_extension("lock");
    let mut lock_opts = std::fs::OpenOptions::new();
    lock_opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        lock_opts.mode(0o600);
    }
    let _lock_guard = lock_opts.open(&lock_path).ok().and_then(|file| {
        file.lock().ok()?;
        Some(file)
    });
    let mut merged = load_workspace_projects_from_file(path);
    merged.insert(project_id, ws.trim().to_ascii_lowercase());
    let serialized_map: HashMap<String, String> = merged
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let Ok(bytes) = serde_json::to_vec(&serialized_map) else {
        return;
    };
    let tmp_path = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    if let Ok(mut f) = opts.open(&tmp_path) {
        use std::io::Write as _;
        if f.write_all(&bytes).is_ok() && f.sync_all().is_ok() {
            drop(f);
            let _ = std::fs::rename(&tmp_path, path);
            return;
        }
        drop(f);
        let _ = std::fs::remove_file(&tmp_path);
    }
}

fn extract_workspace_owners_from_list_projects(
    value: &serde_json::Value,
) -> (Vec<(ProjectId, String)>, bool) {
    let mut out = Vec::new();
    let mut has_untagged = false;
    let mut collect_slice = |items: &[serde_json::Value]| {
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(pid) = obj
                .get("project_id")
                .and_then(serde_json::Value::as_str)
                .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())
                .map(ProjectId::from_uuid)
            else {
                continue;
            };
            let ws_opt = obj
                .get("settings_json")
                .and_then(serde_json::Value::as_object)
                .and_then(|s| s.get("workspace_slug"))
                .and_then(serde_json::Value::as_str)
                .or_else(|| {
                    obj.get("workspace_slug")
                        .and_then(serde_json::Value::as_str)
                })
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            if let Some(ws) = ws_opt {
                out.push((pid, ws));
            } else {
                has_untagged = true;
            }
        }
    };
    match value {
        serde_json::Value::Array(items) => collect_slice(items),
        serde_json::Value::Object(map) => {
            for key in ["items", "projects"] {
                if let Some(serde_json::Value::Array(items)) = map.get(key) {
                    collect_slice(items);
                }
            }
        }
        _ => {}
    }
    (out, has_untagged)
}

fn merge_workspace_owners(
    state: &WebAppState,
    entries: impl IntoIterator<Item = (ProjectId, String)>,
) {
    let mut guard = state
        .workspace_projects
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (pid, ws) in entries {
        guard.insert(pid, ws);
    }
}

async fn sync_workspace_projects(state: &WebAppState, force_refresh: bool) {
    if !force_refresh && state.workspace_projects_hydrated.load(Ordering::Acquire) {
        return;
    }
    if let Some(path) = state.workspace_projects_file.clone()
        && let Ok(from_file) =
            tokio::task::spawn_blocking(move || load_workspace_projects_from_file(&path)).await
    {
        merge_workspace_owners(state, from_file);
    }
    let query_input = GuiQueryInput {
        project_id: None,
        payload: serde_json::Map::new(),
    };
    if let Ok(resp) = state
        .core
        .execute_query_as_operator(OperationName::ListProjects, query_input, None)
        .await
    {
        let (owners, has_untagged) = extract_workspace_owners_from_list_projects(&resp.result);
        merge_workspace_owners(state, owners);
        state
            .has_untagged_projects
            .store(has_untagged, Ordering::Release);
        state
            .workspace_projects_hydrated
            .store(true, Ordering::Release);
    }
}

/// Requêtes système globales sans données tenant/projet (RBH-002).
#[must_use]
const fn is_workspace_global_query(op: OperationName) -> bool {
    matches!(
        op,
        OperationName::GetDaemonStatus
            | OperationName::GetHealth
            | OperationName::GetClientCapabilities
            | OperationName::InspectRecovery
            | OperationName::ReadGuardHealth
            | OperationName::ReadPolicySummary
            | OperationName::ReadSettings
            | OperationName::ListProviderProfiles
            | OperationName::GetProviderProfile
            | OperationName::ListGuidedTemplates
            | OperationName::ListConnectorAccounts
            | OperationName::GetConnectorAccount
            | OperationName::GetAccountConnection
            | OperationName::GetBackupManifest
    )
}

/// Requêtes de registre mixtes (entrées globales/utilisateur/builtin + entrées scopées projet/dépôt)
/// filtrées par [`WorkspaceSseScope::filter_mixed_scope_value`] (`RBH-002` BLOCKER-1).
#[must_use]
const fn is_workspace_mixed_scope_query(op: OperationName) -> bool {
    matches!(
        op,
        OperationName::GetSecretReferenceStatus
            | OperationName::SearchRoles
            | OperationName::SearchSkills
            | OperationName::GetRoleVersion
            | OperationName::GetRoleDraft
            | OperationName::GetSkillVersion
            | OperationName::GetSkillDraft
    )
}

/// Requêtes multi-projets / listes légitimement appelables avec `project_id: None` sous
/// session scopée par workspace, filtrées en mode fail-closed élément par élément (`RBH-002`).
/// Toute requête de détail/lecture hors globales, mixtes et hors cette liste exige un `project_id`
/// appartenant au workspace actif (`403` fail-closed avant dispatch daemon).
#[must_use]
const fn is_workspace_multi_project_query(op: OperationName) -> bool {
    matches!(
        op,
        OperationName::ListProjects
            | OperationName::GetOverview
            | OperationName::GetStateSnapshot
            | OperationName::GetActivitySnapshot
            | OperationName::ListMissions
            | OperationName::ListAgents
            | OperationName::ListGoals
            | OperationName::ListDecisions
            | OperationName::ListAlerts
            | OperationName::ListConversations
            | OperationName::SearchConversations
            | OperationName::SearchEvents
            | OperationName::ListDependencies
            | OperationName::ListWorkspaces
            | OperationName::ListWorkflows
            | OperationName::ListRuns
            | OperationName::ListReports
            | OperationName::SearchKnowledge
            | OperationName::SearchAutomations
            | OperationName::ListInvocations
            | OperationName::ListProcesses
            | OperationName::DiscoverTerminals
            | OperationName::ListWorktrees
            | OperationName::ListAssignments
            | OperationName::ListVersionUsages
    )
}

/// Commandes système globales légitimes sans `project_id` (RBH-002).
#[must_use]
const fn is_workspace_global_command(op: OperationName) -> bool {
    matches!(
        op,
        OperationName::CreateProject
            | OperationName::SetSettings
            | OperationName::SetPolicy
            | OperationName::SetProviderProfile
            | OperationName::TestProviderProfile
            | OperationName::BeginSecretImport
            | OperationName::SetSecretReference
            | OperationName::RevokeSecretReference
            | OperationName::ConnectAccount
            | OperationName::CancelAccountConnection
            | OperationName::DisconnectAccount
            | OperationName::TestConnectorAccount
            | OperationName::ConfigureGuard
            | OperationName::SuspendSubject
            | OperationName::ResumeSubject
            | OperationName::RevokeSubject
            | OperationName::RequestBackup
            | OperationName::ValidateBackup
            | OperationName::RestoreBackup
            | OperationName::PurgeHistory
            | OperationName::RebuildIndex
            | OperationName::StopDaemon
    )
}

fn extract_payload_scoped_project_ids(
    payload: &serde_json::Map<String, serde_json::Value>,
) -> Vec<ProjectId> {
    ["project_id", "scope_id", "scope_owner_key"]
        .into_iter()
        .filter_map(|key| {
            payload
                .get(key)
                .and_then(serde_json::Value::as_str)
                .and_then(|raw| uuid::Uuid::parse_str(raw.trim()).ok())
                .map(ProjectId::from_uuid)
        })
        .collect()
}

fn verify_project_workspace_access(
    state: &WebAppState,
    active_workspace: &str,
    project_id: Option<ProjectId>,
    payload: &serde_json::Map<String, serde_json::Value>,
    actor_label: &str,
    is_create_project: bool,
    create_target_project: Option<ProjectId>,
) -> Result<(), HttpApiError> {
    let guard = state
        .workspace_projects
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if is_create_project {
        if let Some(target_pid) = create_target_project
            && let Some(owner) = guard.get(&target_pid)
            && owner != active_workspace
        {
            tracing::warn!(
                error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                actor = %actor_label,
                active_workspace = %active_workspace,
                project_id = %target_pid,
                "CreateProject refusé : project_id déjà rattaché à un autre workspace (AUD-P5-UNLEASH-002)"
            );
            return Err(HttpApiError::forbidden(
                "Accès refusé : ce projet appartient à un autre workspace.",
            ));
        }
        return Ok(());
    }
    let payload_scoped_pids = extract_payload_scoped_project_ids(payload);
    let scope_kind = payload
        .get("scope_kind")
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if matches!(scope_kind.as_deref(), Some("project" | "repository")) {
        let has_owned = project_id
            .into_iter()
            .chain(payload_scoped_pids.iter().copied())
            .any(|pid| {
                guard
                    .get(&pid)
                    .is_some_and(|owner| owner == active_workspace)
            });
        if !has_owned {
            tracing::warn!(
                error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                actor = %actor_label,
                active_workspace = %active_workspace,
                scope_kind = ?scope_kind,
                "Accès refusé : portée project/repository sans projet rattaché au workspace actif (RBH-002)"
            );
            return Err(HttpApiError::forbidden(
                "Accès refusé : portée projet/dépôt hors du périmètre de votre workspace actif.",
            ));
        }
    }
    for pid in project_id.into_iter().chain(payload_scoped_pids) {
        let allowed = guard
            .get(&pid)
            .is_some_and(|owner| owner == active_workspace);
        if !allowed {
            tracing::warn!(
                error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                actor = %actor_label,
                active_workspace = %active_workspace,
                project_id = %pid,
                "Accès refusé : projet hors du workspace actif de la session (AUD-P5-UNLEASH-002)"
            );
            return Err(HttpApiError::forbidden(
                "Accès refusé : projet hors du périmètre de votre workspace actif.",
            ));
        }
    }
    Ok(())
}

fn verify_command_workspace_access(
    state: &WebAppState,
    active_workspace: &str,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: uuid::Uuid,
    payload: &serde_json::Map<String, serde_json::Value>,
    actor_label: &str,
) -> Result<(), HttpApiError> {
    let create_target_project = (op == OperationName::CreateProject)
        .then(|| project_id.unwrap_or_else(|| ProjectId::from_uuid(aggregate_id)));
    verify_project_workspace_access(
        state,
        active_workspace,
        project_id,
        payload,
        actor_label,
        op == OperationName::CreateProject,
        create_target_project,
    )?;
    if op == OperationName::CreateProject {
        return Ok(());
    }
    let agg_as_project = ProjectId::from_uuid(aggregate_id);
    let guard = state
        .workspace_projects
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(owner) = guard.get(&agg_as_project)
        && owner != active_workspace
    {
        tracing::warn!(
            error_code = "WORKSPACE_SCOPE_FORBIDDEN",
            actor = %actor_label,
            operation = op.as_str(),
            active_workspace = %active_workspace,
            aggregate_id = %aggregate_id,
            "Commande refusée : aggregate_id appartient à un projet d'un autre workspace (RBH-002)"
        );
        return Err(HttpApiError::forbidden(
            "Accès refusé : ressource cible hors du périmètre de votre workspace actif.",
        ));
    }
    let has_explicit_project = project_id.is_some();
    if !has_explicit_project && !is_workspace_global_command(op) {
        let aggregate_owned = guard
            .get(&agg_as_project)
            .is_some_and(|owner| owner == active_workspace);
        if !aggregate_owned {
            tracing::warn!(
                error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                actor = %actor_label,
                operation = op.as_str(),
                active_workspace = %active_workspace,
                aggregate_id = %aggregate_id,
                "Commande scopée projet sans project_id refusée en mode fail-closed (RBH-002)"
            );
            return Err(HttpApiError::forbidden(
                "Accès refusé : project_id appartenant à votre workspace actif obligatoire pour cette commande.",
            ));
        }
    }
    Ok(())
}

async fn require_authenticated_session(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
    require_csrf: bool,
) -> Result<(String, SessionSnapshot, Option<String>), HttpApiError> {
    require_authenticated_session_with_workspace(headers, None, peer, state, require_csrf, true)
        .await
}

async fn require_authenticated_session_with_workspace(
    headers: &HeaderMap,
    query_workspace: Option<&str>,
    peer: &PeerContext,
    state: &WebAppState,
    require_csrf: bool,
    require_workspace_when_scoped: bool,
) -> Result<(String, SessionSnapshot, Option<String>), HttpApiError> {
    let (raw_token, snapshot, confined_slug) =
        if let AuthRuntime::PersistentConfinedUi(proxy_auth) = &state.auth {
            let verified = proxy_auth.verify_headers(headers)?;
            let confined_slug = persistent_confined_workspace_key(proxy_auth.config());
            let authorized_workspaces = confined_slug.iter().cloned().collect();
            (
                String::new(),
                SessionSnapshot {
                    session_id: verified.session_id,
                    actor_label: verified.actor_label,
                    display_name: verified.display_name,
                    read_only: false,
                    csrf_token: verified.csrf_token,
                    authorized_workspaces,
                },
                confined_slug,
            )
        } else {
            let (tok, snap) = resolve_active_session(headers, peer, state)
                .await?
                .ok_or_else(|| HttpApiError::unauthorized("Authentification requise."))?;
            (tok, snap, None)
        };
    let active_ws = verify_session_workspace_and_csrf(
        headers,
        query_workspace,
        peer,
        &snapshot,
        confined_slug.as_deref(),
        require_csrf,
        require_workspace_when_scoped,
    )?;
    Ok((raw_token, snapshot, active_ws))
}

async fn require_authenticated_session_for_logout(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
    require_csrf: bool,
) -> Result<(String, SessionSnapshot), HttpApiError> {
    let (raw_token, snapshot, confined_slug) =
        if let AuthRuntime::PersistentConfinedUi(proxy_auth) = &state.auth {
            let verified = proxy_auth.verify_headers(headers)?;
            let confined_slug = persistent_confined_workspace_key(proxy_auth.config());
            let authorized_workspaces = confined_slug.iter().cloned().collect();
            (
                String::new(),
                SessionSnapshot {
                    session_id: verified.session_id,
                    actor_label: verified.actor_label,
                    display_name: verified.display_name,
                    read_only: false,
                    csrf_token: verified.csrf_token,
                    authorized_workspaces,
                },
                confined_slug,
            )
        } else {
            let (tok, snap) = resolve_session_for_logout(headers, peer, state)
                .await?
                .ok_or_else(|| HttpApiError::unauthorized("Authentification requise."))?;
            (tok, snap, None)
        };
    let _ = verify_session_workspace_and_csrf(
        headers,
        None,
        peer,
        &snapshot,
        confined_slug.as_deref(),
        require_csrf,
        false,
    )?;
    Ok((raw_token, snapshot))
}

async fn handle_auth_status(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    if let AuthRuntime::PersistentConfinedUi(ref proxy_auth) = state.auth {
        return match proxy_auth.verify_headers(headers) {
            Ok(verified) => {
                let status = build_auth_status(
                    state,
                    true,
                    Some(verified.actor_label),
                    verified.display_name,
                    Some(verified.csrf_token.as_str().to_owned()),
                );
                build_json_response(StatusCode::OK, &status, peer.is_secure, &[], false)
            }
            Err(err) => build_error_response(&err, peer.is_secure),
        };
    }

    match resolve_active_session(headers, peer, state).await {
        Ok(Some((_, session))) => {
            let requested_ws = headers
                .get("x-unleash-workspace")
                .and_then(|v| v.to_str().ok());
            let status = build_auth_status_with_workspaces(
                state,
                true,
                Some(session.actor_label),
                session.display_name,
                session.read_only,
                Some(session.csrf_token.as_str().to_owned()),
                session.authorized_workspaces,
                requested_ws,
            );
            return build_json_response(StatusCode::OK, &status, peer.is_secure, &[], false);
        }
        Ok(None) => {}
        Err(err) => return build_error_response(&err, peer.is_secure),
    }

    match &state.auth {
        AuthRuntime::None {
            unauthenticated_remote,
            launch_token_sha256,
        } => {
            if let Some(expected) = launch_token_sha256
                && !presented_launch_token_matches(headers, expected)
            {
                let status = build_auth_status(state, false, None, None, None);
                return build_json_response(StatusCode::OK, &status, peer.is_secure, &[], false);
            }
            let actor = if *unauthenticated_remote {
                "remote:none"
            } else {
                "local:none"
            };
            issue_auto_session_status(state, peer, actor, None).await
        }
        AuthRuntime::TrustedProxy(tp) => match tp.authenticate(peer) {
            Ok(actor) => {
                let display_name = peer
                    .trusted_proxy_user
                    .as_deref()
                    .and_then(sanitize_human_display_name);
                let response = issue_auto_session_status(state, peer, &actor, display_name).await;
                if response.status() == StatusCode::OK {
                    tracing::info!(
                        actor = %actor,
                        auth_mode = "trusted_proxy",
                        client_ip = %peer.client_ip,
                        "Session web créée via trusted_proxy"
                    );
                }
                response
            }
            Err(reason) => {
                tracing::warn!(
                    error_code = "TRUSTED_PROXY_UNAUTHENTICATED",
                    client_ip = %peer.client_ip,
                    reason,
                    "Accès trusted_proxy non authentifié"
                );
                let status = build_auth_status(state, false, None, None, None);
                build_json_response(StatusCode::OK, &status, peer.is_secure, &[], false)
            }
        },
        AuthRuntime::Password(_) | AuthRuntime::OneTimeCode(_) => {
            issue_preauth_csrf_status(headers, peer, state)
        }
        AuthRuntime::Oidc(_) | AuthRuntime::PersistentConfinedUi(_) => {
            let status = build_auth_status(state, false, None, None, None);
            build_json_response(StatusCode::OK, &status, peer.is_secure, &[], false)
        }
    }
}

async fn issue_auto_session_status(
    state: &WebAppState,
    peer: &PeerContext,
    actor: &str,
    display_name: Option<String>,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    if let Err(retry_after) = state.auto_session_limiter.check_and_record(peer.client_ip) {
        tracing::warn!(
            error_code = "SESSION_RATE_LIMITED",
            client_ip = %peer.client_ip,
            retry_after_secs = retry_after,
            "Création d'auto-sessions sans cookie limitée par IP (anti-churn)"
        );
        return build_error_response(
            &HttpApiError::too_many_requests(
                "Trop de créations de sessions sans cookie depuis cette adresse IP.",
                retry_after,
            ),
            peer.is_secure,
        );
    }
    let actor_owned = actor.to_owned();
    match run_sessions_blocking(&state.sessions, move |s| {
        s.create_or_rotate_with_display_name(None, actor_owned, display_name, None)
    })
    .await
    {
        Ok(Ok(outcome)) => {
            cancel_session_outcome_streams(state, &outcome);
            let created = outcome.created;
            let cookie = format_session_set_cookie(
                created.cookie_token.as_str(),
                peer.is_secure,
                state.sessions.ttl_secs(),
            );
            let status = build_auth_status(
                state,
                true,
                Some(created.snapshot.actor_label),
                created.snapshot.display_name,
                Some(created.snapshot.csrf_token.as_str().to_owned()),
            );
            build_json_response(StatusCode::OK, &status, peer.is_secure, &[cookie], false)
        }
        Ok(Err(_)) | Err(_) => build_error_response(
            &HttpApiError::internal("Création de session impossible."),
            peer.is_secure,
        ),
    }
}

fn cancel_session_outcome_streams(
    state: &WebAppState,
    outcome: &crate::session::SessionCreateOutcome,
) {
    if let Some(ref old_sid) = outcome.replaced_session_id {
        state.core.cancel_session_streams(old_sid);
    }
    if let Some(ref evicted_sid) = outcome.evicted_session_id {
        state.core.cancel_session_streams(evicted_sid);
    }
}

fn is_valid_preauth_csrf_token(token: &str) -> bool {
    (32..=128).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn issue_preauth_csrf_status(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let preauth_name = preauth_csrf_cookie_name(peer.is_secure);
    if let Some(existing) = extract_cookie(headers, preauth_name)
        && is_valid_preauth_csrf_token(&existing)
    {
        let status = build_auth_status(state, false, None, None, Some(existing));
        return build_json_response(StatusCode::OK, &status, peer.is_secure, &[], false);
    }
    if let Ok(token) = generate_random_token_256() {
        let cookie = format_preauth_csrf_cookie(token.as_str(), peer.is_secure);
        let status = build_auth_status(state, false, None, None, Some(token.as_str().to_owned()));
        build_json_response(StatusCode::OK, &status, peer.is_secure, &[cookie], false)
    } else {
        let status = build_auth_status(state, false, None, None, None);
        build_json_response(StatusCode::OK, &status, peer.is_secure, &[], false)
    }
}

async fn handle_auth_login(
    req: Request<Incoming>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    if let Err(err) = validate_login_request_headers(req.headers(), peer) {
        return build_error_response(&err, peer.is_secure);
    }
    let previous_session_cookie =
        extract_cookie(req.headers(), session_cookie_name(peer.is_secure));

    let body_bytes =
        match read_bounded_body(req, MAX_AUTH_BODY_BYTES, state.body_read_timeout).await {
            Ok(b) => Zeroizing::new(b),
            Err(err) => return build_error_response(&err, peer.is_secure),
        };
    let payload: WebLoginPayload = match serde_json::from_slice(&body_bytes) {
        Ok(p) => p,
        Err(_) => {
            return build_error_response(
                &HttpApiError::bad_request("Charge utile JSON de connexion invalide."),
                peer.is_secure,
            );
        }
    };
    drop(body_bytes);

    match (&state.auth, payload) {
        (AuthRuntime::Password(pw_auth), WebLoginPayload::Password(creds)) => {
            handle_password_login(
                pw_auth,
                creds,
                previous_session_cookie.as_deref(),
                peer,
                state,
            )
            .await
        }
        (AuthRuntime::OneTimeCode(otp_auth), WebLoginPayload::OneTimeCode(otp_in)) => {
            handle_otp_login(
                otp_auth,
                otp_in,
                previous_session_cookie.as_deref(),
                peer,
                state,
            )
            .await
        }
        _ => build_error_response(
            &HttpApiError::bad_request(
                "Type de connexion incompatible avec le mode d'authentification configuré.",
            ),
            peer.is_secure,
        ),
    }
}

fn validate_login_request_headers(
    headers: &HeaderMap,
    peer: &PeerContext,
) -> Result<(), HttpApiError> {
    let content_type_ok = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        });
    if !content_type_ok {
        return Err(HttpApiError::bad_request(
            "Content-Type: application/json requis.",
        ));
    }
    if let Some(preauth_cookie) = extract_cookie(headers, preauth_csrf_cookie_name(peer.is_secure))
    {
        let presented = extract_csrf_header(headers);
        let valid = presented
            .as_deref()
            .is_some_and(|hdr| constant_time_eq_str(hdr, &preauth_cookie));
        if !valid {
            tracing::warn!(
                error_code = "CSRF_PREAUTH_INVALID",
                client_ip = %peer.client_ip,
                "Requête login rejetée : X-Unleash-CSRF pré-auth absent ou invalide"
            );
            return Err(HttpApiError::forbidden(
                "Jeton X-Unleash-CSRF pré-authentification invalide.",
            ));
        }
    }
    Ok(())
}

async fn handle_password_login(
    pw_auth: &crate::auth::password::PasswordAuthenticator,
    creds: crate::auth::PasswordLoginPayload,
    previous_session_cookie: Option<&str>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let account_key = format!("password:{}", creds.username.trim());
    if let Err(retry_after) = state.rate_limiter.check(peer.client_ip, &account_key) {
        tracing::warn!(
            error_code = "AUTH_RATE_LIMITED",
            client_ip = %peer.client_ip,
            auth_mode = "password",
            retry_after_secs = retry_after,
            "Tentative de connexion bloquée par rate-limiting"
        );
        return build_error_response(
            &HttpApiError::too_many_requests(
                "Trop de tentatives de connexion échouées. Réessayez ultérieurement.",
                retry_after,
            ),
            peer.is_secure,
        );
    }
    let human_username = sanitize_human_display_name(&creds.username);
    match pw_auth
        .verify(creds.username, creds.password.into_zeroizing())
        .await
    {
        Ok(Some(actor_label)) => {
            state
                .rate_limiter
                .record_success(peer.client_ip, &account_key);
            finish_interactive_login(
                state,
                peer,
                previous_session_cookie,
                &actor_label,
                human_username,
            )
            .await
        }
        Ok(None) => {
            let locked = state
                .rate_limiter
                .record_failure(peer.client_ip, &account_key);
            tracing::warn!(
                error_code = "AUTH_PASSWORD_FAILED",
                client_ip = %peer.client_ip,
                auth_mode = "password",
                locked_secs = ?locked,
                "Échec d'authentification par mot de passe"
            );
            let err = match locked {
                Some(secs) => HttpApiError::too_many_requests(
                    "Trop de tentatives de connexion échouées. Compte temporairement verrouillé.",
                    secs,
                ),
                None => HttpApiError::unauthorized("Identifiants invalides."),
            };
            build_error_response(&err, peer.is_secure)
        }
        Err(WebError::RateLimited(_)) => build_error_response(
            &HttpApiError::too_many_requests(
                "Trop de vérifications d'authentification simultanées. Réessayez ultérieurement.",
                2,
            ),
            peer.is_secure,
        ),
        Err(_) => build_error_response(
            &HttpApiError::internal("Erreur interne de vérification d'authentification."),
            peer.is_secure,
        ),
    }
}

async fn handle_otp_login(
    otp_auth: &crate::auth::otp::OtpAuthenticator,
    otp_in: crate::auth::OtpLoginPayload,
    previous_session_cookie: Option<&str>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let account_key = "otp:global";
    if let Err(retry_after) = state.rate_limiter.check(peer.client_ip, account_key) {
        tracing::warn!(
            error_code = "AUTH_RATE_LIMITED",
            client_ip = %peer.client_ip,
            auth_mode = "one_time_code",
            retry_after_secs = retry_after,
            "Tentative OTP bloquée par rate-limiting"
        );
        return build_error_response(
            &HttpApiError::too_many_requests(
                "Trop de tentatives de code unique. Réessayez ultérieurement.",
                retry_after,
            ),
            peer.is_secure,
        );
    }
    let candidate = otp_in.code.into_zeroizing();
    let res = otp_auth.verify_and_consume(candidate.as_str());
    drop(candidate);
    match res {
        Ok(actor_label) => {
            state
                .rate_limiter
                .record_success(peer.client_ip, account_key);
            finish_interactive_login(state, peer, previous_session_cookie, &actor_label, None).await
        }
        Err(reason) => {
            let locked = state
                .rate_limiter
                .record_failure(peer.client_ip, account_key);
            tracing::warn!(
                error_code = "AUTH_OTP_FAILED",
                client_ip = %peer.client_ip,
                auth_mode = "one_time_code",
                reason = ?reason,
                locked_secs = ?locked,
                "Échec d'authentification par code unique"
            );
            let err = match locked {
                Some(secs) => HttpApiError::too_many_requests(
                    "Trop de tentatives de code unique. Verrouillage temporaire actif.",
                    secs,
                ),
                None => {
                    HttpApiError::unauthorized("Code unique invalide, expiré ou déjà consommé.")
                }
            };
            build_error_response(&err, peer.is_secure)
        }
    }
}

async fn finish_interactive_login(
    state: &WebAppState,
    peer: &PeerContext,
    previous_cookie: Option<&str>,
    actor_label: &str,
    display_name: Option<String>,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let prev_owned = previous_cookie.map(str::to_owned);
    let actor_owned = actor_label.to_owned();
    match run_sessions_blocking(&state.sessions, move |s| {
        s.create_or_rotate_with_display_name(prev_owned.as_deref(), actor_owned, display_name, None)
    })
    .await
    {
        Ok(Ok(outcome)) => {
            cancel_session_outcome_streams(state, &outcome);
            let created = outcome.created;
            tracing::info!(
                actor = %actor_label,
                auth_mode = %state.auth.mode(),
                client_ip = %peer.client_ip,
                "Authentification web réussie"
            );
            let cookies = vec![
                format_session_set_cookie(
                    created.cookie_token.as_str(),
                    peer.is_secure,
                    state.sessions.ttl_secs(),
                ),
                format_clear_preauth_csrf_cookie(peer.is_secure),
            ];
            let status = build_auth_status(
                state,
                true,
                Some(created.snapshot.actor_label),
                created.snapshot.display_name,
                Some(created.snapshot.csrf_token.as_str().to_owned()),
            );
            build_json_response(StatusCode::OK, &status, peer.is_secure, &cookies, false)
        }
        Ok(Err(_)) | Err(_) => build_error_response(
            &HttpApiError::internal("Impossible de créer la session authentifiée."),
            peer.is_secure,
        ),
    }
}

async fn handle_oidc_login(
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let AuthRuntime::Oidc(ref oidc) = state.auth else {
        return build_error_response(
            &HttpApiError::not_found("Le profil OIDC n'est pas actif sur cette instance."),
            peer.is_secure,
        );
    };
    if let Err(retry_after) = state.oidc_login_limiter.check_and_record(peer.client_ip) {
        tracing::warn!(
            error_code = "OIDC_START_RATE_LIMITED",
            client_ip = %peer.client_ip,
            retry_after_secs = retry_after,
            "Démarrage OIDC limité par IP (anti-DoS)"
        );
        return build_error_response(
            &HttpApiError::too_many_requests(
                "Trop de démarrages OIDC depuis cette adresse IP. Réessayez ultérieurement.",
                retry_after,
            ),
            peer.is_secure,
        );
    }
    let callback_origin = effective_origin_for_request(state, peer.is_secure);
    match oidc.begin_login(&callback_origin).await {
        Ok(redirect) => {
            let tx_cookie = format_oidc_tx_cookie(
                redirect.binding_cookie_value.as_str(),
                peer.is_secure,
                redirect.max_age_secs,
            );
            build_redirect_response(&redirect.authorization_url, peer.is_secure, &[tx_cookie])
        }
        Err(err) => build_error_response(&err, peer.is_secure),
    }
}

async fn handle_oidc_callback(
    query: Option<&str>,
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let AuthRuntime::Oidc(ref oidc) = state.auth else {
        return build_error_response(
            &HttpApiError::not_found("Le profil OIDC n'est pas actif sur cette instance."),
            peer.is_secure,
        );
    };

    let binding_cookie = extract_cookie(headers, oidc_tx_cookie_name(peer.is_secure));
    let clear_tx_cookie = format_clear_oidc_tx_cookie(peer.is_secure);
    let previous_session_cookie = extract_cookie(headers, session_cookie_name(peer.is_secure));

    match oidc
        .complete_callback(query, binding_cookie.as_deref())
        .await
    {
        Ok(user) => {
            let actor_label_for_log = user.actor_label.clone();
            let read_only_for_log = user.read_only;
            let prev_owned = previous_session_cookie.clone();
            match run_sessions_blocking(&state.sessions, move |s| {
                s.create_or_rotate_with_access_and_workspaces(
                    prev_owned.as_deref(),
                    user.actor_label,
                    user.display_name,
                    user.read_only,
                    user.end_session_endpoint,
                    user.authorized_workspaces,
                )
            })
            .await
            {
                Ok(Ok(outcome)) => {
                    cancel_session_outcome_streams(state, &outcome);
                    let created = outcome.created;
                    tracing::info!(
                        actor = %actor_label_for_log,
                        auth_mode = "oidc",
                        read_only = read_only_for_log,
                        client_ip = %peer.client_ip,
                        "Authentification SSO OIDC réussie"
                    );
                    let session_cookie = format_session_set_cookie(
                        created.cookie_token.as_str(),
                        peer.is_secure,
                        state.sessions.ttl_secs(),
                    );
                    build_redirect_response("/", peer.is_secure, &[session_cookie, clear_tx_cookie])
                }
                Ok(Err(_)) | Err(_) => build_oidc_callback_error_response(
                    headers,
                    &HttpApiError::internal("Impossible de créer la session OIDC."),
                    peer.is_secure,
                    &[clear_tx_cookie],
                ),
            }
        }
        Err(err) => {
            tracing::warn!(
                error_code = "OIDC_CALLBACK_FAILED",
                client_ip = %peer.client_ip,
                status = err.status.as_u16(),
                "Échec du callback OIDC"
            );
            build_oidc_callback_error_response(headers, &err, peer.is_secure, &[clear_tx_cookie])
        }
    }
}

async fn handle_auth_logout(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let (raw_token, snapshot) =
        match require_authenticated_session_for_logout(headers, peer, state, true).await {
            Ok(pair) => pair,
            Err(err) => return build_error_response(&err, peer.is_secure),
        };
    if matches!(state.auth, AuthRuntime::PersistentConfinedUi(_)) {
        state.core.cancel_session_streams(&snapshot.session_id);
        let result = WebLogoutResult {
            logged_out: true,
            end_session_url: None,
            revocation_propagation: crate::session::RevocationPropagation::LocalOnly,
        };
        return build_json_response(StatusCode::OK, &result, peer.is_secure, &[], false);
    }

    let revoke_outcome = match run_sessions_blocking(&state.sessions, move |s| {
        s.revoke_with_propagation(&raw_token)
    })
    .await
    {
        Ok(outcome) => outcome,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };
    let Some(revoked) = revoke_outcome.session else {
        return build_error_response(
            &HttpApiError::unauthorized("Session déjà révoquée."),
            peer.is_secure,
        );
    };

    let cancelled_streams = state.core.cancel_session_streams(&revoked.session_id);
    tracing::info!(
        actor = %revoked.actor_label,
        cancelled_streams,
        revocation_propagation = ?revoke_outcome.propagation,
        client_ip = %peer.client_ip,
        "Déconnexion web effectuée"
    );

    // URI racine canonique avec `/` final conforme à Keycloak 26.8+ (`post.logout.redirect.uris`
    // exact sans joker, cf. `deploy/web/README.md`).
    let post_logout_uri = format!(
        "{}/",
        effective_origin_for_request(state, peer.is_secure).trim_end_matches('/')
    );
    let end_session_url = match &state.auth {
        AuthRuntime::Oidc(oidc) => oidc.build_end_session_url(
            revoked.oidc_end_session_endpoint.as_deref(),
            &post_logout_uri,
        ),
        _ => None,
    };

    let result = WebLogoutResult {
        logged_out: true,
        end_session_url,
        revocation_propagation: revoke_outcome.propagation,
    };
    let clear_cookie = format_clear_session_cookie(peer.is_secure);
    build_json_response(
        StatusCode::OK,
        &result,
        peer.is_secure,
        &[clear_cookie],
        true,
    )
}

async fn handle_list_operations(
    headers: &HeaderMap,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    if let Err(err) =
        require_authenticated_session_with_workspace(headers, None, peer, state, false, false).await
    {
        return build_error_response(&err, peer.is_secure);
    }
    let ops: Vec<&'static str> = exposed_gui_operations()
        .into_iter()
        .map(|op| op.as_str())
        .collect();
    build_json_response(StatusCode::OK, &ops, peer.is_secure, &[], false)
}

async fn authorize_query_workspace(
    state: &WebAppState,
    ws: &str,
    op: OperationName,
    input: &GuiQueryInput,
    actor_label: &str,
) -> Result<Option<ProjectId>, HttpApiError> {
    let needs_refresh = matches!(
        op,
        OperationName::GetOverview
            | OperationName::GetSnapshot
            | OperationName::GetStateSnapshot
            | OperationName::GetActivitySnapshot
    );
    sync_workspace_projects(state, needs_refresh).await;
    if verify_project_workspace_access(
        state,
        ws,
        input.project_id,
        &input.payload,
        actor_label,
        false,
        None,
    )
    .is_err()
    {
        sync_workspace_projects(state, true).await;
        verify_project_workspace_access(
            state,
            ws,
            input.project_id,
            &input.payload,
            actor_label,
            false,
            None,
        )?;
    }
    // Seule l'enveloppe `input.project_id` est réellement appliquée par `unleashd` (`RBH-002`).
    let scoped_project_id = input.project_id;
    if scoped_project_id.is_none()
        && !is_workspace_global_query(op)
        && !is_workspace_mixed_scope_query(op)
        && !is_workspace_multi_project_query(op)
    {
        tracing::warn!(
            error_code = "WORKSPACE_SCOPE_FORBIDDEN",
            actor = %actor_label,
            operation = op.as_str(),
            active_workspace = %ws,
            "Requête scopée projet sans project_id refusée en mode fail-closed (RBH-002)"
        );
        return Err(HttpApiError::forbidden(
            "Accès refusé : project_id appartenant à votre workspace actif obligatoire pour cette requête.",
        ));
    }
    Ok(scoped_project_id)
}

fn sanitize_unscoped_workspace_counters(
    scope: &WorkspaceSseScope,
    has_untagged_projects: bool,
    op: OperationName,
    result: &mut serde_json::Value,
) {
    let Some(map) = result.as_object_mut() else {
        return;
    };
    let owned_projects = scope.count_owned_projects();
    let suppress_global_counts =
        owned_projects == 0 || scope.has_foreign_projects() || has_untagged_projects;
    match op {
        OperationName::GetOverview => {
            if map.contains_key("projects_count") {
                map.insert(
                    String::from("projects_count"),
                    serde_json::Value::from(owned_projects),
                );
            }
            if suppress_global_counts {
                for key in [
                    "active_goals_count",
                    "active_missions_count",
                    "active_runs_count",
                ] {
                    if map.contains_key(key) {
                        map.insert(String::from(key), serde_json::Value::from(0_u64));
                    }
                }
            }
        }
        OperationName::GetActivitySnapshot => {
            if suppress_global_counts {
                for key in ["active_runs", "active_terminals", "unknown_outcome_actions"] {
                    if map.contains_key(key) {
                        map.insert(String::from(key), serde_json::Value::from(0_u64));
                    }
                }
            }
        }
        _ => {}
    }
}

fn filter_query_response_for_workspace(
    state: &WebAppState,
    ws: String,
    op: OperationName,
    scoped_project_id: Option<ProjectId>,
    actor_label: &str,
    result: &mut serde_json::Value,
) -> Result<(), HttpApiError> {
    if op == OperationName::ListProjects {
        let (owners, has_untagged) = extract_workspace_owners_from_list_projects(result);
        merge_workspace_owners(state, owners);
        state
            .has_untagged_projects
            .store(has_untagged, Ordering::Release);
        state
            .workspace_projects_hydrated
            .store(true, Ordering::Release);
    }
    let scope = WorkspaceSseScope {
        active_workspace: ws,
        project_workspaces: Arc::clone(&state.workspace_projects),
    };
    if scope.is_foreign_project_object(result) {
        tracing::warn!(
            error_code = "WORKSPACE_SCOPE_FORBIDDEN",
            actor = %actor_label,
            operation = op.as_str(),
            active_workspace = %scope.active_workspace,
            "Réponse requête ciblant un projet hors workspace refusée en mode fail-closed (RBH-002)"
        );
        return Err(HttpApiError::forbidden(
            "Accès refusé : ressource hors du périmètre de votre workspace actif.",
        ));
    }
    if is_workspace_global_query(op) {
        scope.strip_foreign_project_items(result);
        return Ok(());
    }
    if is_workspace_mixed_scope_query(op) {
        if !scope.filter_mixed_scope_value(result) {
            tracing::warn!(
                error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                actor = %actor_label,
                operation = op.as_str(),
                active_workspace = %scope.active_workspace,
                "Réponse registre mixte ciblant un projet hors workspace refusée en mode fail-closed (RBH-002)"
            );
            return Err(HttpApiError::forbidden(
                "Accès refusé : entrée de registre hors du périmètre de votre workspace actif.",
            ));
        }
        return Ok(());
    }
    if scoped_project_id.is_some() {
        // Requête déjà validée sur un `project_id` appartenant au workspace actif :
        // préserver les projections projet sans champ `project_id` par item (`ListWorkflows`,
        // `ListRuns`, `ListReports`, `GetOverview.tasks/alerts`, etc.) tout en retirant toute
        // référence imbriquée explicitement étrangère (`RBH-002`).
        scope.strip_foreign_project_items(result);
    } else {
        scope.filter_projects_value(result);
        sanitize_unscoped_workspace_counters(
            &scope,
            state.has_untagged_projects.load(Ordering::Acquire),
            op,
            result,
        );
    }
    Ok(())
}

async fn authorize_command_workspace(
    state: &WebAppState,
    ws: &str,
    op: OperationName,
    input: &mut GuiCommandInput,
    actor_label: &str,
) -> Result<(), HttpApiError> {
    sync_workspace_projects(state, false).await;
    if verify_command_workspace_access(
        state,
        ws,
        op,
        input.project_id,
        input.aggregate_id,
        &input.payload,
        actor_label,
    )
    .is_err()
    {
        sync_workspace_projects(state, true).await;
        verify_command_workspace_access(
            state,
            ws,
            op,
            input.project_id,
            input.aggregate_id,
            &input.payload,
            actor_label,
        )?;
    }
    if op == OperationName::CreateProject {
        input.payload.insert(
            String::from("workspace_slug"),
            serde_json::Value::String(ws.to_owned()),
        );
    }
    Ok(())
}

async fn authorize_sse_workspace(
    state: &WebAppState,
    active_ws: Option<String>,
    project_id: Option<ProjectId>,
    actor_label: &str,
) -> Result<Option<WorkspaceSseScope>, HttpApiError> {
    let Some(ws) = active_ws else {
        return Ok(None);
    };
    sync_workspace_projects(state, false).await;
    let scope = WorkspaceSseScope {
        active_workspace: ws,
        project_workspaces: Arc::clone(&state.workspace_projects),
    };
    if let Some(pid) = project_id
        && !scope.allows_project(pid)
    {
        sync_workspace_projects(state, true).await;
        if !scope.allows_project(pid) {
            tracing::warn!(
                error_code = "WORKSPACE_SCOPE_FORBIDDEN",
                actor = %actor_label,
                active_workspace = %scope.active_workspace,
                project_id = %pid,
                "Abonnement SSE refusé : project_id hors du workspace actif (AUD-P5-UNLEASH-002)"
            );
            return Err(HttpApiError::forbidden(
                "Accès refusé : abonnement SSE interdit pour un projet hors de votre workspace actif.",
            ));
        }
    }
    Ok(Some(scope))
}

async fn handle_query_operation(
    op_name: String,
    req: Request<Incoming>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    if let Err(retry_after) = state.query_limiter.check_and_record(peer.client_ip) {
        tracing::warn!(
            error_code = "QUERY_RATE_LIMITED",
            client_ip = %peer.client_ip,
            operation = op_name.as_str(),
            retry_after_secs = retry_after,
            "Rafale de requêtes /api/v1/query limitée par IP (AUD-P5-UNLEASH-014)"
        );
        return build_error_response(
            &HttpApiError::too_many_requests(
                "Trop de requêtes de lecture simultanées depuis cette adresse IP.",
                retry_after,
            ),
            peer.is_secure,
        );
    }
    let (_, session, active_ws) =
        match require_authenticated_session(req.headers(), peer, state, true).await {
            Ok(triple) => triple,
            Err(err) => return build_error_response(&err, peer.is_secure),
        };
    let op = match resolve_web_operation(&op_name, OperationKind::Query) {
        Ok(op) => op,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };
    let body = match read_bounded_body(req, MAX_GUI_PAYLOAD_BYTES, state.body_read_timeout).await {
        Ok(b) => b,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };
    let input: GuiQueryInput = match serde_json::from_slice(&body) {
        Ok(i) => i,
        Err(err) => {
            return build_error_response(
                &HttpApiError::bad_request(format!("GuiQueryInput invalide : {err}")),
                peer.is_secure,
            );
        }
    };
    let allowed_payload_workspaces = active_ws.as_ref().map_or(
        session.authorized_workspaces.as_slice(),
        std::slice::from_ref,
    );
    if let Err(err) = verify_payload_workspace_scope(
        &input.payload,
        allowed_payload_workspaces,
        &session.actor_label,
    ) {
        return build_error_response(&err, peer.is_secure);
    }
    let scoped_project_id = if let Some(ref ws) = active_ws {
        match authorize_query_workspace(state, ws, op, &input, &session.actor_label).await {
            Ok(pid) => pid,
            Err(err) => return build_error_response(&err, peer.is_secure),
        }
    } else {
        None
    };
    let op_actor = ipc_operator_actor_for_session(&session.actor_label);
    match state
        .core
        .execute_query_as_operator(op, input, op_actor.as_deref())
        .await
    {
        Ok(mut resp) => {
            if let Some(ws) = active_ws
                && let Err(err) = filter_query_response_for_workspace(
                    state,
                    ws,
                    op,
                    scoped_project_id,
                    &session.actor_label,
                    &mut resp.result,
                )
            {
                return build_error_response(&err, peer.is_secure);
            }
            build_json_response(StatusCode::OK, &resp, peer.is_secure, &[], false)
        }
        Err(err) => build_error_response(&HttpApiError::from_presentation(&err), peer.is_secure),
    }
}

fn ipc_operator_actor_for_session(actor_label: &str) -> Option<String> {
    let trimmed = actor_label.trim();
    let (prefix, rest) = if let Some(s) = trimmed.strip_prefix("oidc:") {
        ("oidc:", s)
    } else if let Some(s) = trimmed.strip_prefix("password:") {
        ("password:", s)
    } else if let Some(s) = trimmed.strip_prefix("otp:") {
        ("otp:", s)
    } else if let Some(s) = trimmed.strip_prefix("proxy:") {
        ("proxy:", s)
    } else if let Some(s) = trimmed.strip_prefix("aiguard:") {
        ("aiguard:", s)
    } else {
        return None;
    };
    if rest.is_empty() {
        return None;
    }
    if trimmed.len() <= 108 && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Some(trimmed.to_owned());
    }
    let digest = sha256_digest(trimmed.as_bytes());
    let short_hex = hex::encode(digest.get(..16).unwrap_or(&digest));
    Some(format!("{prefix}sha256:{short_hex}"))
}

async fn record_command_post_effects(
    state: &WebAppState,
    actor_label: &str,
    active_ws: Option<&str>,
    create_target_project: Option<ProjectId>,
    receipt: &unleash_protocol::CommandReceipt,
    maybe_secret_meta: Option<unleash_gui_core::BeginSecretImportMeta>,
) {
    if let (Some(ws), Some(created_pid)) = (active_ws, create_target_project) {
        {
            let mut guard = state
                .workspace_projects
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(created_pid, ws.to_owned());
        }
        if let Some(path) = state.workspace_projects_file.clone() {
            let ws_owned = ws.to_owned();
            let _ = tokio::task::spawn_blocking(move || {
                persist_workspace_project_to_file(&path, created_pid, &ws_owned);
            })
            .await;
        }
    }
    if state.config.allow_web_secret_write_only
        && let Some(meta) = maybe_secret_meta
    {
        let accepted_at_ms = u64::try_from(receipt.accepted_at.timestamp_millis()).ok();
        let mut reg = state
            .secret_registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(err) = reg.register(actor_label, &meta, accepted_at_ms) {
            tracing::warn!(
                error_code = "SECRET_IMPORT_SESSION_REJECTED",
                actor = %actor_label,
                error = %err.payload.message,
                "Enregistrement session BeginSecretImport refusé"
            );
        }
    }
}

async fn handle_command_operation(
    op_name: String,
    req: Request<Incoming>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let (_, session, active_ws) =
        match require_authenticated_session(req.headers(), peer, state, true).await {
            Ok(triple) => triple,
            Err(err) => return build_error_response(&err, peer.is_secure),
        };
    if session.read_only {
        tracing::warn!(
            error_code = "VIEWER_MUTATION_FORBIDDEN",
            actor = %session.actor_label,
            operation = op_name.as_str(),
            "Commande de mutation refusée : session Web en lecture seule (viewer, CDX-UNL-008)"
        );
        return build_error_response(
            &HttpApiError::forbidden(
                "Accès lecture seule (rôle viewer) : toute commande de mutation est interdite.",
            ),
            peer.is_secure,
        );
    }
    let op = match resolve_web_operation(&op_name, OperationKind::Command) {
        Ok(op) => op,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };
    let body = match read_bounded_body(req, MAX_GUI_PAYLOAD_BYTES, state.body_read_timeout).await {
        Ok(b) => b,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };
    let mut input: GuiCommandInput = match serde_json::from_slice(&body) {
        Ok(i) => i,
        Err(err) => {
            return build_error_response(
                &HttpApiError::bad_request(format!("GuiCommandInput invalide : {err}")),
                peer.is_secure,
            );
        }
    };
    let allowed_payload_workspaces = active_ws.as_ref().map_or(
        session.authorized_workspaces.as_slice(),
        std::slice::from_ref,
    );
    if let Err(err) = verify_payload_workspace_scope(
        &input.payload,
        allowed_payload_workspaces,
        &session.actor_label,
    ) {
        return build_error_response(&err, peer.is_secure);
    }
    let create_target_project = (op == OperationName::CreateProject).then(|| {
        input
            .project_id
            .unwrap_or_else(|| ProjectId::from_uuid(input.aggregate_id))
    });
    if let Some(ref ws) = active_ws
        && let Err(err) =
            authorize_command_workspace(state, ws, op, &mut input, &session.actor_label).await
    {
        return build_error_response(&err, peer.is_secure);
    }
    if op == OperationName::SetProviderProfile
        && let Err(err) =
            enforce_provider_profile_web_guards(state, &input.payload, &session.actor_label)
    {
        return build_error_response(&err, peer.is_secure);
    }
    let command_id = input.command_id;
    let op_actor = ipc_operator_actor_for_session(&session.actor_label);
    match state
        .core
        .submit_command_as_operator(op, input, op_actor.as_deref())
        .await
    {
        Ok((receipt, maybe_secret_meta)) => {
            tracing::info!(
                actor = %session.actor_label,
                operation = op.as_str(),
                command_id = %command_id,
                receipt_state = ?receipt.state,
                "Commande web exécutée"
            );
            record_command_post_effects(
                state,
                &session.actor_label,
                active_ws.as_deref(),
                create_target_project,
                &receipt,
                maybe_secret_meta,
            )
            .await;
            build_json_response(StatusCode::OK, &receipt, peer.is_secure, &[], false)
        }
        Err(err) => build_error_response(&HttpApiError::from_presentation(&err), peer.is_secure),
    }
}

async fn handle_markdown(
    req: Request<Incoming>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    if let Err(err) = require_authenticated_session(req.headers(), peer, state, true).await {
        return build_error_response(&err, peer.is_secure);
    }
    let body = match read_bounded_body(req, MAX_GUI_PAYLOAD_BYTES, state.body_read_timeout).await {
        Ok(b) => b,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };
    let input: GuiMarkdownInput = match serde_json::from_slice(&body) {
        Ok(i) => i,
        Err(err) => {
            return build_error_response(
                &HttpApiError::bad_request(format!("GuiMarkdownInput invalide : {err}")),
                peer.is_secure,
            );
        }
    };
    match parse_markdown_ast(&input.markdown) {
        Ok(ast) => build_json_response(StatusCode::OK, &ast, peer.is_secure, &[], false),
        Err(err) => build_error_response(&HttpApiError::from_presentation(&err), peer.is_secure),
    }
}

async fn handle_sse_events(
    req: Request<Incoming>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let query_ws = req.uri().query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes()).find_map(|(k, v)| {
            let trimmed = v.trim();
            if k == "workspace" && !trimmed.is_empty() {
                Some(trimmed.to_owned())
            } else {
                None
            }
        })
    });
    let (_, session, active_ws) = match require_authenticated_session_with_workspace(
        req.headers(),
        query_ws.as_deref(),
        peer,
        state,
        true,
        true,
    )
    .await
    {
        Ok(triple) => triple,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };
    let parsed = match parse_sse_request(req.uri().query(), req.headers()) {
        Ok(p) => p,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };
    let sse_scope = match authorize_sse_workspace(
        state,
        active_ws,
        parsed.subscribe_input.project_id,
        &session.actor_label,
    )
    .await
    {
        Ok(scope) => scope,
        Err(err) => return build_error_response(&err, peer.is_secure),
    };

    let (sink, rx) = SseEventSink::pair_scoped(sse_scope);
    let (_cursor, lease) = match state
        .core
        .subscribe_events_with_sink(
            session.session_id.clone(),
            parsed.subscribe_input,
            parsed.resume_cursor,
            sink,
        )
        .await
    {
        Ok(res) => res,
        Err(PresentationError::StreamCancelled) => {
            let err = if state.sessions.contains_session_id(&session.session_id) {
                HttpApiError::service_unavailable("Abonnement SSE interrompu avant ouverture.")
            } else {
                HttpApiError::unauthorized("Session révoquée ou expirée.")
            };
            return build_error_response(&err, peer.is_secure);
        }
        Err(err) => {
            return build_error_response(&HttpApiError::from_presentation(&err), peer.is_secure);
        }
    };

    let body = SseBody::into_boxed(
        rx,
        lease,
        state.heartbeat_interval,
        state.shutdown_rx.clone(),
    );
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    apply_security_headers(headers, peer.is_secure, false);
    response
}

async fn handle_secret_import_write_only(
    req: Request<Incoming>,
    peer: &PeerContext,
    state: &WebAppState,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    if !state.config.allow_web_secret_write_only {
        return build_error_response(
            &HttpApiError::not_found("Route d'import de secrets write-only désactivée."),
            peer.is_secure,
        );
    }
    if !peer.is_secure {
        return build_error_response(
            &HttpApiError::upgrade_required(
                "HTTPS strict requis pour l'import de secrets write-only.",
            ),
            false,
        );
    }
    let (_, session, _) =
        match require_authenticated_session(req.headers(), peer, state, true).await {
            Ok(triple) => triple,
            Err(err) => return build_error_response(&err, peer.is_secure),
        };
    if session.read_only {
        tracing::warn!(
            error_code = "VIEWER_SECRET_IMPORT_FORBIDDEN",
            actor = %session.actor_label,
            "Import de secret refusé : session Web en lecture seule (viewer, CDX-UNL-008)"
        );
        return build_error_response(
            &HttpApiError::forbidden(
                "Accès lecture seule (rôle viewer) : l'import de secrets est interdit.",
            ),
            peer.is_secure,
        );
    }
    let body =
        match read_bounded_body(req, MAX_SECRET_IMPORT_BODY_BYTES, state.body_read_timeout).await {
            Ok(b) => Zeroizing::new(b),
            Err(err) => return build_error_response(&err, peer.is_secure),
        };
    let payload: WebSecretImportRequest = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(_) => {
            return build_error_response(
                &HttpApiError::bad_request("Charge utile JSON d'import secret invalide."),
                peer.is_secure,
            );
        }
    };
    drop(body);

    match execute_write_only_secret_import(
        &state.secret_registry,
        &state.keyring,
        &session.actor_label,
        payload,
    )
    .await
    {
        Ok(outcome) => build_json_response(StatusCode::OK, &outcome, peer.is_secure, &[], false),
        Err(err) => build_error_response(&err, peer.is_secure),
    }
}

async fn handle_static_asset(
    path: String,
    is_secure: bool,
    state: &WebAppState,
    head_only: bool,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let assets = state.assets.clone();
    let base_path = state.base_path.clone();
    let resolved = match tokio::task::spawn_blocking(move || {
        assets.resolve_with_base_path(&path, base_path.as_deref())
    })
    .await
    {
        Ok(res) => res,
        Err(_) => Err(HttpApiError::internal(
            "Tâche de lecture d'asset statique interrompue.",
        )),
    };
    match resolved {
        Ok(asset) => {
            let len = asset.bytes.len();
            let body = if head_only {
                full_body(Bytes::new())
            } else {
                full_body(Bytes::from(asset.bytes))
            };
            let mut resp = Response::new(body);
            *resp.status_mut() = StatusCode::OK;
            let headers = resp.headers_mut();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static(asset.content_type));
            headers.insert(CACHE_CONTROL, HeaderValue::from_static(asset.cache_control));
            if let Ok(len_val) = HeaderValue::from_str(&len.to_string()) {
                headers.insert(CONTENT_LENGTH, len_val);
            }
            apply_security_headers(headers, is_secure, false);
            resp
        }
        Err(err) => build_error_response(&err, is_secure),
    }
}

fn resolve_web_operation(
    raw_name: &str,
    expected_kind: OperationKind,
) -> Result<OperationName, HttpApiError> {
    let Ok(op) = raw_name.parse::<OperationName>() else {
        return Err(HttpApiError::not_found(format!(
            "Opération inconnue : {raw_name}"
        )));
    };
    if !op.is_exposed_to_gui() || FORBIDDEN_GUI_OPERATIONS.contains(&op) {
        return Err(HttpApiError::forbidden(format!(
            "Opération interdite sur l'interface Web : {}",
            op.as_str()
        )));
    }
    ensure_operation_kind(op, expected_kind)
        .map_err(|err| HttpApiError::from_presentation(&err))?;
    Ok(op)
}

async fn read_bounded_body(
    req: Request<Incoming>,
    max_bytes: usize,
    read_timeout: Duration,
) -> Result<Vec<u8>, HttpApiError> {
    if let Some(len_hdr) = req.headers().get(CONTENT_LENGTH)
        && let Ok(len_str) = len_hdr.to_str()
        && let Ok(declared) = len_str.trim().parse::<usize>()
        && declared > max_bytes
    {
        return Err(HttpApiError::payload_too_large(max_bytes));
    }

    let mut body = req.into_body();
    let read_fut = async {
        let mut out = Vec::new();
        while let Some(frame_res) = body.frame().await {
            let frame = frame_res.map_err(|_| {
                HttpApiError::bad_request("Lecture du corps de requête interrompue.")
            })?;
            if let Some(data) = frame.data_ref() {
                if out.len().saturating_add(data.len()) > max_bytes {
                    return Err(HttpApiError::payload_too_large(max_bytes));
                }
                out.extend_from_slice(data);
            }
        }
        Ok(out)
    };
    tokio::time::timeout(read_timeout, read_fut)
        .await
        .map_err(|_| {
            HttpApiError::request_timeout(
                "Délai maximal de lecture du corps de requête HTTP dépassé.",
            )
        })?
}

fn full_body(bytes: Bytes) -> BoxBody<Bytes, std::io::Error> {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

fn build_json_response<T: serde::Serialize>(
    status: StatusCode,
    value: &T,
    is_secure: bool,
    set_cookies: &[String],
    clear_site_data: bool,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let bytes = serde_json::to_vec(value)
        .unwrap_or_else(|_| b"{\"code\":\"InternalFailure\",\"reason_code\":null,\"retry_class\":\"never\",\"message\":\"Erreur JSON\"}".to_vec());
    let mut resp = Response::new(full_body(Bytes::from(bytes)));
    *resp.status_mut() = status;
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    append_set_cookies(headers, set_cookies);
    apply_security_headers(headers, is_secure, clear_site_data);
    resp
}

fn build_redirect_response(
    location: &str,
    is_secure: bool,
    set_cookies: &[String],
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let mut resp = Response::new(full_body(Bytes::new()));
    *resp.status_mut() = StatusCode::FOUND;
    let headers = resp.headers_mut();
    if let Ok(loc_val) = HeaderValue::from_str(location) {
        headers.insert(LOCATION, loc_val);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    append_set_cookies(headers, set_cookies);
    apply_security_headers(headers, is_secure, false);
    resp
}

fn build_error_response(
    err: &HttpApiError,
    is_secure: bool,
) -> Response<BoxBody<Bytes, std::io::Error>> {
    build_error_response_with_cookies(err, is_secure, &[])
}

fn build_error_response_with_cookies(
    err: &HttpApiError,
    is_secure: bool,
    set_cookies: &[String],
) -> Response<BoxBody<Bytes, std::io::Error>> {
    let mut resp = build_json_response(err.status, &err.payload, is_secure, set_cookies, false);
    if let Some(secs) = err.retry_after_secs
        && let Ok(val) = HeaderValue::from_str(&secs.to_string())
    {
        resp.headers_mut().insert(RETRY_AFTER, val);
    }
    if err.status == StatusCode::REQUEST_TIMEOUT || err.status == StatusCode::PAYLOAD_TOO_LARGE {
        resp.headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
    }
    resp
}

const OIDC_ERROR_PAGE_CSS: &str = "\
:root{color-scheme:light dark;--bg:#FAFAF8;--card:#FFFFFF;--border:#E4E4DF;--fg:#101010;--muted:#5C5C57;--accent:#E2F471;--accent-fg:#171B07;--focus:#5555FF;--badge-bg:#FEF2F2;--badge-fg:#991B1B;--badge-bd:#FECACA}\
@media (prefers-color-scheme:dark){:root{--bg:#151713;--card:#1C1F19;--border:#393A34;--fg:#F2F4EB;--muted:#B9BFAF;--accent:#E2F471;--accent-fg:#171B07;--focus:#8A8AFF;--badge-bg:#350B16;--badge-fg:#FFA0AD;--badge-bd:#7F1D1D}}\
*{box-sizing:border-box}body{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:var(--bg);color:var(--fg);font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Inter,Roboto,sans-serif;line-height:1.5}\
main{width:100%;max-width:460px;background:var(--card);border:1px solid var(--border);border-radius:10px;padding:32px;box-shadow:none}\
.brand{display:flex;align-items:center;gap:10px;font-weight:700;font-size:15px;letter-spacing:.02em;color:var(--fg);margin-bottom:20px}\
.dot{width:10px;height:10px;border-radius:999px;background:var(--accent);display:inline-block}\
.badge{display:inline-flex;align-items:center;padding:4px 10px;border-radius:999px;font-size:12px;font-weight:600;background:var(--badge-bg);color:var(--badge-fg);border:1px solid var(--badge-bd);margin-bottom:14px}\
h1{margin:0 0 10px;font-size:21px;line-height:1.3;font-weight:700}\
p{margin:0 0 24px;color:var(--muted);font-size:14.5px}\
.actions{display:flex;gap:12px;flex-wrap:wrap}\
a.btn{display:inline-flex;align-items:center;justify-content:center;padding:10px 18px;border-radius:10px;background:var(--accent);color:var(--accent-fg);text-decoration:none;font-weight:600;font-size:14px}\
a.btn:focus-visible{outline:2px solid var(--focus);outline-offset:2px}";

fn accept_prefers_html(headers: &HeaderMap) -> bool {
    let mut html_q: f32 = 0.0;
    let mut json_q: f32 = 0.0;
    for val in headers.get_all(ACCEPT) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let mut parts = item.split(';');
            let Some(media) = parts.next().map(str::trim) else {
                continue;
            };
            let mut q: f32 = 1.0;
            for param in parts {
                let trimmed = param.trim();
                if let Some(q_val) = trimmed
                    .strip_prefix("q=")
                    .or_else(|| trimmed.strip_prefix("Q="))
                    && let Ok(parsed) = q_val.trim().parse::<f32>()
                    && (0.0..=1.0).contains(&parsed)
                {
                    q = parsed;
                }
            }
            if media.eq_ignore_ascii_case("text/html") && q > html_q {
                html_q = q;
            } else if media.eq_ignore_ascii_case("application/json") && q > json_q {
                json_q = q;
            }
        }
    }
    html_q > 0.0 && html_q >= json_q
}

fn build_oidc_callback_error_response(
    req_headers: &HeaderMap,
    err: &HttpApiError,
    is_secure: bool,
    set_cookies: &[String],
) -> Response<BoxBody<Bytes, std::io::Error>> {
    if !accept_prefers_html(req_headers) {
        return build_error_response_with_cookies(err, is_secure, set_cookies);
    }

    let (badge, title, detail) = match err.status {
        StatusCode::FORBIDDEN => (
            "403 · Accès refusé",
            "Autorisation requise pour cet espace Unleash",
            "Votre compte SSO a bien été authentifié, mais il ne dispose pas du rôle ou de l'autorisation requise pour accéder à cette instance. Contactez votre administrateur ou utilisez un compte habilité.",
        ),
        StatusCode::UNAUTHORIZED => (
            "401 · Session SSO invalide",
            "Authentification SSO interrompue",
            "La transaction de connexion SSO est expirée, déjà utilisée ou invalide. Relancez la connexion depuis la page d'accueil Unleash.",
        ),
        _ => (
            "Erreur SSO",
            "Connexion SSO momentanément indisponible",
            "L'authentification auprès du fournisseur d'identité n'a pas pu aboutir. Réessayez depuis la page d'accueil Unleash.",
        ),
    };

    let html = format!(
        "<!doctype html><html lang=\"fr\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title} — OVPT Unleash</title>\
         <style>{OIDC_ERROR_PAGE_CSS}</style></head>\
         <body><main role=\"alert\">\
         <div class=\"brand\"><span class=\"dot\" aria-hidden=\"true\"></span><span>OVPT Unleash</span></div>\
         <div class=\"badge\">{badge}</div>\
         <h1>{title}</h1>\
         <p>{detail}</p>\
         <div class=\"actions\"><a class=\"btn\" href=\"/\">Retour à la connexion</a></div>\
         </main></body></html>"
    );

    let style_hash = BASE64_STANDARD.encode(sha256_digest(OIDC_ERROR_PAGE_CSS.as_bytes()));
    let strict_html_csp = format!(
        "default-src 'none'; style-src 'sha256-{style_hash}'; img-src 'self' data:; base-uri 'none'; frame-ancestors 'none'; object-src 'none'; form-action 'self'"
    );

    let mut resp = Response::new(full_body(Bytes::from(html)));
    *resp.status_mut() = err.status;
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    append_set_cookies(headers, set_cookies);
    apply_security_headers(headers, is_secure, false);
    if let Ok(csp_val) = HeaderValue::from_str(&strict_html_csp) {
        headers.insert(CONTENT_SECURITY_POLICY, csp_val);
    }
    if let Some(secs) = err.retry_after_secs
        && let Ok(val) = HeaderValue::from_str(&secs.to_string())
    {
        headers.insert(RETRY_AFTER, val);
    }
    resp
}

fn append_set_cookies(headers: &mut HeaderMap, cookies: &[String]) {
    for cookie in cookies {
        if let Ok(val) = HeaderValue::from_str(cookie) {
            headers.append(SET_COOKIE, val);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn astra_134_serve_http1_drains_inflight_response_on_shutdown() {
        let (mut client, server_stream) = tokio::io::duplex(4096);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (entered_tx, entered_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let entered_slot = Arc::new(Mutex::new(Some(entered_tx)));
        let release_slot = Arc::new(Mutex::new(Some(release_rx)));

        let server_task = tokio::spawn(async move {
            let svc = service_fn(move |_req: Request<Incoming>| {
                let entered_slot = Arc::clone(&entered_slot);
                let release_slot = Arc::clone(&release_slot);
                async move {
                    let entered_tx = entered_slot.lock().expect("entered lock").take();
                    if let Some(tx) = entered_tx {
                        let _ = tx.send(());
                    }
                    let release_rx = release_slot.lock().expect("release lock").take();
                    if let Some(rx) = release_rx {
                        let _ = rx.await;
                    }
                    Ok::<_, std::convert::Infallible>(Response::new(full_body(Bytes::from_static(
                        b"drained-ok",
                    ))))
                }
            });
            serve_http1(server_stream, svc, shutdown_rx).await;
        });

        client
            .write_all(b"GET /api/v1/healthz HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n")
            .await
            .expect("write request");

        // Wait until the handler is actively processing the request, then trigger shutdown.
        entered_rx.await.expect("handler entered");
        shutdown_tx.send(true).expect("signal shutdown");
        tokio::task::yield_now().await;
        assert!(
            !server_task.is_finished(),
            "serve_http1 must not abort while an HTTP response is still in flight"
        );

        // Release the handler and verify the complete HTTP response is delivered before close.
        release_tx.send(()).expect("release handler");
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut response))
            .await
            .expect("client must observe response + clean EOF")
            .expect("read response");
        let response_text = String::from_utf8(response).expect("utf8 response");
        assert!(
            response_text.starts_with("HTTP/1.1 200 OK\r\n"),
            "unexpected status line: {response_text}"
        );
        assert!(
            response_text.ends_with("drained-ok"),
            "in-flight body must be fully drained: {response_text}"
        );
        tokio::time::timeout(Duration::from_secs(2), server_task)
            .await
            .expect("server task finishes cleanly")
            .expect("no panic");
    }

    #[tokio::test]
    async fn astra_134_serve_http1_closes_idle_keepalive_on_shutdown() {
        let (mut client, server_stream) = tokio::io::duplex(4096);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let server_task = tokio::spawn(async move {
            let svc = service_fn(|_req: Request<Incoming>| async move {
                Ok::<_, std::convert::Infallible>(Response::new(full_body(Bytes::from_static(
                    b"pong",
                ))))
            });
            serve_http1(server_stream, svc, shutdown_rx).await;
        });

        client
            .write_all(b"GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n")
            .await
            .expect("write ping");
        let mut buf = [0_u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
            .await
            .expect("read ping response")
            .expect("read ok");
        assert!(
            String::from_utf8_lossy(buf.get(..n).unwrap_or_default()).ends_with("pong"),
            "keep-alive response expected"
        );

        // Connection is now idle keep-alive: signaling shutdown must close it immediately.
        shutdown_tx.send(true).expect("signal shutdown");
        let mut tail = Vec::new();
        let eof = tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut tail))
            .await
            .expect("idle keep-alive must close promptly on shutdown")
            .expect("eof");
        assert_eq!(eof, 0);
        tokio::time::timeout(Duration::from_secs(2), server_task)
            .await
            .expect("server task exits")
            .expect("no panic");
    }

    #[test]
    fn m132_local_only_enforced_detects_airgap_env_flags() {
        assert!(!is_local_only_enforced_from(None, None, None, &[]));
        assert!(!is_local_only_enforced_from(
            Some("cloud"),
            Some("true"),
            Some("true"),
            &[]
        ));
        assert!(is_local_only_enforced_from(Some("airgap"), None, None, &[]));
        assert!(is_local_only_enforced_from(Some("AIRGAP"), None, None, &[]));
        assert!(is_local_only_enforced_from(None, Some("false"), None, &[]));
        assert!(is_local_only_enforced_from(None, Some("0"), None, &[]));
        assert!(is_local_only_enforced_from(None, None, Some("false"), &[]));
        assert!(is_local_only_enforced_from(None, None, Some("no"), &[]));
    }

    #[test]
    fn m139_local_only_enforced_detects_confined_airgap_endpoints() {
        // Endpoints Cloud ou chemin contenant "airgap" : jamais classés Airgap
        assert!(!is_local_only_enforced_from(
            None,
            None,
            None,
            &[
                Some("https://engine-v1.ovpt-aifm.svc.cluster.local:8447"),
                Some("https://gateway.ai-guard.svc.cluster.local:8443"),
                Some("https://aifm.dev.k8s.home.arpa/airgap-docs"),
                Some("https://myairgap.example.com"),
            ]
        ));
        // Endpoints confinés Airgap (C14, GuardPort, return_url ou public_origin)
        assert!(is_local_only_enforced_from(
            None,
            None,
            None,
            &[Some(
                "https://engine-v1.ovpt-aifm-airgap.svc.cluster.local:8447"
            )]
        ));
        assert!(is_local_only_enforced_from(
            None,
            None,
            None,
            &[Some(
                "https://gateway.ai-guard-airgap.svc.cluster.local:8443"
            )]
        ));
        assert!(is_local_only_enforced_from(
            None,
            None,
            None,
            &[Some("https://aifm-airgap.qa.k8s.home.arpa/")]
        ));
        assert!(is_local_only_enforced_from(
            None,
            None,
            None,
            &[Some("https://ws-ai-guard-airgap.dev.k8s.home.arpa")]
        ));
    }

    #[test]
    fn obs_m76_05_oidc_error_page_uses_canonical_ovpt_palette() {
        let css = OIDC_ERROR_PAGE_CSS.to_ascii_lowercase();
        assert!(
            !css.contains("#0f766e") && !css.contains("#14b8a6"),
            "palette sarcelle héritée interdite dans OIDC_ERROR_PAGE_CSS"
        );
        assert!(
            css.contains("#fafaf8") && css.contains("#e2f471"),
            "tokens OVPT §0 (#FAFAF8, #E2F471) attendus dans OIDC_ERROR_PAGE_CSS"
        );
        assert!(
            css.contains("#151713") && css.contains("box-shadow:none"),
            "mode sombre OVPT (#151713) et box-shadow:none attendus"
        );
    }
}

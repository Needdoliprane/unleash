// SPDX-License-Identifier: Apache-2.0
//! Proxy d'egress HTTP/CONNECT local partagé lié au mandat d'exécution (`REQ-SEC-006`,
//! `REQ-SEC-007`, `Q-05`, `F017`, `F019`).
//!
//! Filtre chaque requête HTTP et `CONNECT` selon la liste d'origines ou couples `host:port`
//! autorisés ([`EgressPolicy`]), bloque les cibles `SSRF` (loopback sauf exception explicite de
//! harnais local, IP privées `RFC 1918`, `CGNAT`, `link-local` / métadonnées cloud `169.254.169.254`,
//! `ULA`, adresses non spécifiées, mappages IPv6 et résolution DNS vers ces plages), bloque toute
//! redirection `3xx` sortant du mandat et bloque les origines canaris de modèles sous
//! `ModelPolicy::Forbidden`.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Method, Request, Response, StatusCode, Uri};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client as HyperClient;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use unleash_domain::{LeaseId, ModelPolicy, RunId};
use url::{Host, Url};

type ProxyBody = BoxBody<Bytes, hyper::Error>;
type TunnelFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

const MAX_CONCURRENT_PROXY_TASKS: usize = 128;
const TUNNEL_QUEUE_CAPACITY: usize = 64;
const PROXY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PROXY_IO_TIMEOUT: Duration = Duration::from_secs(300);

/// Erreur typée émise par [`EgressPolicy`], [`normalize_origin`] et [`EgressProxy`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum EgressError {
    /// Origine ou hôte bloqué par la politique d'egress, la garde `SSRF` ou `ModelPolicy::Forbidden`.
    #[error("Sortie réseau bloquée vers '{origin}' : {reason}")]
    EgressBlocked {
        /// Origine ou cible refusée.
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

/// Politique d'egress autorisée par le mandat d'exécution (`Q-05` / `F017` / `F019`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EgressPolicy {
    /// Ensemble des origines normalisées (`scheme://host:port`) autorisées par le mandat.
    pub allowed_origins: BTreeSet<String>,
    /// Ensemble des couples `host:port` explicitement autorisés (utile pour mandats `CONNECT`).
    #[serde(default)]
    pub allowed_host_ports: BTreeSet<String>,
    /// Ensemble optionnel d'origines canaris de modèles à refuser sous `ModelPolicy::Forbidden`.
    pub model_canary_origins: BTreeSet<String>,
    /// Bloque toute redirection HTTP `3xx` pointant hors du périmètre autorisé.
    pub block_redirects_outside_mandate: bool,
    /// Autorise explicitement les origines loopback déjà inscrites dans le mandat (fixtures
    /// locales uniquement), tout en maintenant le blocage `SSRF` pour toute autre IP ou DNS interne.
    #[serde(default)]
    pub allow_explicit_loopback_origins: bool,
}

impl EgressPolicy {
    /// Construit une politique stricte autorisant uniquement les origines HTTP/HTTPS fournies,
    /// en refusant toute cible `SSRF` (dont loopback, IP privées, `link-local` et métadonnées).
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si une URL est invalide ou sans hôte/port.
    /// - [`EgressError::EgressBlocked`] si le schéma, les identifiants URL ou une cible `SSRF` sont interdits.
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
    /// - [`EgressError::InvalidConfiguration`] si une entrée `host:port` est invalide ou porte `0`.
    /// - [`EgressError::EgressBlocked`] si l'hôte est bloqué par la garde `SSRF`.
    pub fn from_host_ports(host_ports: &[&str]) -> Result<Self, EgressError> {
        Self::build_from_host_ports(host_ports, false)
    }

    /// Variante de [`EgressPolicy::from_host_ports`] autorisant les hôtes loopback explicites.
    ///
    /// # Errors
    /// - [`EgressError::InvalidConfiguration`] si une entrée `host:port` est invalide ou porte `0`.
    /// - [`EgressError::EgressBlocked`] si l'hôte est bloqué par la garde `SSRF` non loopback.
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
                reason: format!("URL d'origine autorisée invalide '{raw}' : {err}"),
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
            let candidate = format!("https://{raw}");
            let parsed =
                Url::parse(&candidate).map_err(|err| EgressError::InvalidConfiguration {
                    reason: format!("Couple host:port autorisé invalide '{raw}' : {err}"),
                })?;
            let Some(port) = parsed.port() else {
                return Err(EgressError::InvalidConfiguration {
                    reason: format!("Port explicite manquant dans '{raw}'"),
                });
            };
            if port == 0 {
                return Err(EgressError::InvalidConfiguration {
                    reason: format!("Port 0 interdit dans '{raw}'"),
                });
            }
            let norm = normalize_origin(&parsed)?;
            validate_url_ssrf(&parsed, allow_explicit_loopback_origins, &norm)?;
            let host = parsed
                .host_str()
                .ok_or_else(|| EgressError::InvalidConfiguration {
                    reason: format!("Hôte manquant dans '{raw}'"),
                })?
                .to_ascii_lowercase();
            allowed_host_ports.insert(format!("{host}:{port}"));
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
            reason: format!("URL canari invalide '{raw}' : {err}"),
        })?;
        self.model_canary_origins.insert(normalize_origin(&parsed)?);
        Ok(())
    }

    /// Vérifie si une origine normalisée est admise par ce mandat, la garde `SSRF` et `model_policy`.
    ///
    /// # Errors
    /// - [`EgressError::EgressBlocked`] si l'origine vise un canari modèle sous `Forbidden`, une
    ///   cible `SSRF` interdite ou est absente du mandat.
    pub fn check_origin(
        &self,
        origin: &str,
        model_policy: ModelPolicy,
    ) -> Result<(), EgressError> {
        if model_policy == ModelPolicy::Forbidden && self.model_canary_origins.contains(origin) {
            return Err(EgressError::EgressBlocked {
                origin: origin.to_owned(),
                reason: String::from("model_policy_forbidden"),
            });
        }
        let parsed = Url::parse(origin).map_err(|_| EgressError::EgressBlocked {
            origin: origin.to_owned(),
            reason: String::from("invalid_origin"),
        })?;
        validate_url_ssrf(&parsed, self.allow_explicit_loopback_origins, origin)?;

        let host_port = host_port_of(&parsed);
        let in_origins = self.allowed_origins.contains(origin);
        let in_host_ports = host_port
            .as_deref()
            .is_some_and(|hp| self.allowed_host_ports.contains(hp));
        if !in_origins && !in_host_ports {
            return Err(EgressError::EgressBlocked {
                origin: origin.to_owned(),
                reason: String::from("origin_not_in_mandate"),
            });
        }
        Ok(())
    }
}

/// Événement d'audit enregistré par le proxy d'egress pour chaque requête ou redirection filtrée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressAuditEvent {
    /// Numéro séquentiel de l'événement au sein du proxy.
    pub sequence: u64,
    /// Méthode HTTP observée (`GET`, `POST`, `CONNECT`, etc.).
    pub method: String,
    /// Cible demandée.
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
            origin: url.as_str().to_owned(),
            reason: format!("unsupported_scheme:{scheme}"),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(EgressError::EgressBlocked {
            origin: url.as_str().to_owned(),
            reason: String::from("userinfo_in_url_forbidden"),
        });
    }
    let host = url
        .host_str()
        .ok_or_else(|| EgressError::InvalidConfiguration {
            reason: format!("URL sans hôte : '{url}'"),
        })?
        .to_ascii_lowercase();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| EgressError::InvalidConfiguration {
            reason: format!("URL sans port résoluble : '{url}'"),
        })?;
    Ok(format!("{scheme}://{host}:{port}"))
}

fn host_port_of(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let port = url.port_or_known_default()?;
    Some(format!("{host}:{port}"))
}

fn validate_url_ssrf(
    url: &Url,
    allow_explicit_loopback: bool,
    origin_label: &str,
) -> Result<(), EgressError> {
    match url.host() {
        Some(Host::Ipv4(ip)) => check_ip_ssrf(
            IpAddr::V4(ip),
            allow_explicit_loopback,
            origin_label,
        ),
        Some(Host::Ipv6(ip)) => check_ip_ssrf(
            IpAddr::V6(ip),
            allow_explicit_loopback,
            origin_label,
        ),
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
            reason: format!("URL sans hôte résoluble : '{url}'"),
        }),
    }
}

fn check_ip_ssrf(
    ip: IpAddr,
    allow_loopback: bool,
    origin_label: &str,
) -> Result<(), EgressError> {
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
    let mapped_prefix = matches!(
        [s0, s1, s2, s3, s4, s5],
        [0, 0, 0, 0, 0, 0xffff] | [0, 0, 0, 0, 0, 0] | [0x0064, 0xff9b, 0, 0, 0, 0]
    ) || [s0, s1, s2] == [0x0064, 0xff9b, 0x0001];
    if mapped_prefix {
        let embedded = Ipv4Addr::from((u32::from(s6) << 16) | u32::from(s7));
        return classify_restricted_ipv4(embedded);
    }
    if (s0 & 0xfe00) == 0xfc00 {
        return Some("unique_local_ipv6");
    }
    if (s0 & 0xffc0) == 0xfe80 {
        return Some("link_local_ipv6");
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
            let explicit_loopback_domain = is_loopback_domain(domain);
            let Ok(Ok(addrs)) =
                tokio::time::timeout(PROXY_CONNECT_TIMEOUT, lookup_host((domain, port))).await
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

#[derive(Debug)]
struct ProxyState {
    run_id: RunId,
    lease_id: LeaseId,
    model_policy: ModelPolicy,
    policy: EgressPolicy,
    revoked: AtomicBool,
    next_seq: AtomicU64,
    blocked_count: AtomicU64,
    events: Mutex<Vec<EgressAuditEvent>>,
    client: HyperClient<HttpConnector, ProxyBody>,
}

impl ProxyState {
    fn record_event(
        &self,
        method: &Method,
        target_url: &str,
        resolved_origin: &str,
        allowed: bool,
        reason: &str,
        redirect_target_origin: Option<String>,
    ) {
        if !allowed {
            self.blocked_count.fetch_add(1, Ordering::SeqCst);
            tracing::warn!(
                run_id = %self.run_id,
                lease_id = %self.lease_id,
                %method,
                target_url,
                resolved_origin,
                reason,
                ?redirect_target_origin,
                "EgressProxy a bloqué une sortie ou redirection hors mandat"
            );
        }
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut guard) = self.events.lock() {
            guard.push(EgressAuditEvent {
                sequence: seq,
                method: method.as_str().to_owned(),
                target_url: target_url.to_owned(),
                resolved_origin: resolved_origin.to_owned(),
                allowed,
                reason: reason.to_owned(),
                redirect_target_origin,
            });
        }
    }
}

/// Preuve vivante qu'un [`EgressProxy`] loopback est actuellement lié et non révoqué.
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
            .is_some_and(|st| !st.revoked.load(Ordering::SeqCst))
    }
}

/// Serveur proxy HTTP/1.1 (`HTTP` + `CONNECT`) loopback lié au mandat d'exécution.
#[derive(Debug)]
pub struct EgressProxy {
    addr: SocketAddr,
    state: Arc<ProxyState>,
    cancel_tx: watch::Sender<bool>,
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
        let listener =
            TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|err| EgressError::InvalidConfiguration {
                    reason: format!("Impossible de binder EgressProxy sur 127.0.0.1:0 : {err}"),
                })?;
        let addr = listener
            .local_addr()
            .map_err(|err| EgressError::InvalidConfiguration {
                reason: format!("Impossible de lire l'adresse locale d'EgressProxy : {err}"),
            })?;

        let client = HyperClient::builder(TokioExecutor::new()).build_http::<ProxyBody>();
        let state = Arc::new(ProxyState {
            run_id,
            lease_id,
            model_policy,
            policy,
            revoked: AtomicBool::new(false),
            next_seq: AtomicU64::new(0),
            blocked_count: AtomicU64::new(0),
            events: Mutex::new(Vec::new()),
            client,
        });

        let (cancel_tx, accept_cancel_rx) = watch::channel(false);
        let loop_cancel_rx = cancel_tx.subscribe();
        let accept_state = Arc::clone(&state);

        let task = tokio::spawn(run_accept_loop(
            listener,
            accept_state,
            accept_cancel_rx,
            loop_cancel_rx,
        ));

        Ok(Self {
            addr,
            state,
            cancel_tx,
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

    /// Révoque immédiatement le mandat : toute requête suivante est bloquée (`403 Forbidden`).
    pub fn revoke(&self) {
        self.state.revoked.store(true, Ordering::SeqCst);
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
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Arrête proprement le serveur proxy ainsi que toutes les connexions et tunnels actifs.
    pub async fn shutdown(mut self) {
        self.revoke();
        let _ = self.cancel_tx.send(true);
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
        let _ = self.cancel_tx.send(true);
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

async fn run_accept_loop(
    listener: TcpListener,
    accept_state: Arc<ProxyState>,
    mut accept_cancel_rx: watch::Receiver<bool>,
    loop_cancel_rx: watch::Receiver<bool>,
) {
    let (tunnel_tx, mut tunnel_rx) = mpsc::channel::<TunnelFuture>(TUNNEL_QUEUE_CAPACITY);
    let mut child_tasks: JoinSet<()> = JoinSet::new();

    loop {
        tokio::select! {
            () = wait_for_cancel(&mut accept_cancel_rx) => {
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
                        let conn_state = Arc::clone(&accept_state);
                        let conn_tunnel_tx = tunnel_tx.clone();
                        let mut conn_cancel = loop_cancel_rx.clone();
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
                            tokio::select! {
                                () = wait_for_cancel(&mut conn_cancel) => {}
                                _ = tokio::time::timeout(PROXY_IO_TIMEOUT, conn_fut) => {}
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
        return Ok(forbidden_response(
            "mandate_revoked",
            "Mandat d'egress révoqué",
        ));
    }

    if method == Method::CONNECT {
        return Ok(handle_connect_request(state, tunnel_tx, cancel_rx, req).await);
    }

    let Ok(target_url) = extract_http_target_url(&req) else {
        state.record_event(&method, &raw_target, "", false, "invalid_target_url", None);
        return Ok(forbidden_response(
            "invalid_target_url",
            "URL cible invalide",
        ));
    };

    let origin = match normalize_origin(&target_url) {
        Ok(o) => o,
        Err(EgressError::EgressBlocked { reason, .. }) => {
            state.record_event(&method, target_url.as_str(), "", false, &reason, None);
            return Ok(forbidden_response(
                &reason,
                "Origine refusée par EgressProxy",
            ));
        }
        Err(_) => {
            state.record_event(
                &method,
                target_url.as_str(),
                "",
                false,
                "invalid_origin",
                None,
            );
            return Ok(forbidden_response("invalid_origin", "Origine invalide"));
        }
    };

    if let Err(EgressError::EgressBlocked { reason, .. }) =
        state.policy.check_origin(&origin, state.model_policy)
    {
        state.record_event(&method, target_url.as_str(), &origin, false, &reason, None);
        return Ok(forbidden_response(&reason, "Origine hors mandat"));
    }

    if let Err(code) =
        resolve_validated_addrs(&target_url, state.policy.allow_explicit_loopback_origins).await
    {
        state.record_event(&method, target_url.as_str(), &origin, false, code, None);
        return Ok(forbidden_response(
            code,
            "Destination résolue bloquée par la garde SSRF",
        ));
    }

    forward_http_with_redirect_filter(state, req, &target_url, &origin).await
}

struct ValidatedConnectTarget {
    origin: String,
    dial_addrs: Vec<SocketAddr>,
}

async fn validate_connect_target(
    state: &ProxyState,
    method: &Method,
    authority_str: &str,
) -> Result<ValidatedConnectTarget, Response<ProxyBody>> {
    let parsed = parse_connect_url(state, method, authority_str)?;
    let origin = check_connect_origin_and_policy(state, method, authority_str, &parsed)?;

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
            Err(error_response(
                StatusCode::BAD_GATEWAY,
                "connect_dns_unresolved",
                "Hôte CONNECT introuvable",
            ))
        }
        Err(code) => {
            state.record_event(method, authority_str, &origin, false, code, None);
            Err(forbidden_response(
                code,
                "Cible CONNECT bloquée par la garde SSRF",
            ))
        }
    }
}

fn parse_connect_url(
    state: &ProxyState,
    method: &Method,
    authority_str: &str,
) -> Result<Url, Response<ProxyBody>> {
    let candidate_url = format!("https://{authority_str}");
    let Ok(parsed) = Url::parse(&candidate_url) else {
        state.record_event(
            method,
            authority_str,
            "",
            false,
            "invalid_connect_target",
            None,
        );
        return Err(forbidden_response(
            "invalid_connect_target",
            "Cible CONNECT invalide",
        ));
    };
    if parsed.port().is_none() || parsed.port() == Some(0) {
        state.record_event(
            method,
            authority_str,
            "",
            false,
            "invalid_connect_port",
            None,
        );
        return Err(forbidden_response(
            "invalid_connect_port",
            "Port CONNECT invalide",
        ));
    }
    Ok(parsed)
}

fn check_connect_origin_and_policy(
    state: &ProxyState,
    method: &Method,
    authority_str: &str,
    parsed: &Url,
) -> Result<String, Response<ProxyBody>> {
    let Ok(origin) = normalize_origin(parsed) else {
        state.record_event(
            method,
            authority_str,
            "",
            false,
            "invalid_connect_origin",
            None,
        );
        return Err(forbidden_response(
            "invalid_connect_origin",
            "Origine CONNECT invalide",
        ));
    };

    if state.model_policy == ModelPolicy::Forbidden
        && let Some(hp) = host_port_of(parsed)
    {
        let http_canary = format!("http://{hp}");
        if state.policy.model_canary_origins.contains(&http_canary)
            || state.policy.model_canary_origins.contains(&origin)
        {
            state.record_event(
                method,
                authority_str,
                &origin,
                false,
                "model_policy_forbidden",
                None,
            );
            return Err(forbidden_response(
                "model_policy_forbidden",
                "Destination modèle interdite sous ModelPolicy::Forbidden",
            ));
        }
    }

    if let Err(EgressError::EgressBlocked { reason, .. }) =
        state.policy.check_origin(&origin, state.model_policy)
    {
        state.record_event(method, authority_str, &origin, false, &reason, None);
        return Err(forbidden_response(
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

    let validated = match validate_connect_target(state, &method, &authority_str).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let mut tunnel_cancel = cancel_rx.clone();
    let dial_addrs = validated.dial_addrs;
    let tunnel_fut: TunnelFuture = Box::pin(async move {
        tokio::select! {
            () = wait_for_cancel(&mut tunnel_cancel) => {}
            () = run_connect_tunnel(req, dial_addrs) => {}
        }
    });

    if !matches!(
        tokio::time::timeout(PROXY_CONNECT_TIMEOUT, tunnel_tx.send(tunnel_fut)).await,
        Ok(Ok(()))
    ) {
        state.record_event(
            &method,
            &authority_str,
            &validated.origin,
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
        &validated.origin,
        true,
        "allowed_connect",
        None,
    );

    Response::builder()
        .status(StatusCode::OK)
        .body(empty_body())
        .unwrap_or_else(|_| Response::new(empty_body()))
}

async fn run_connect_tunnel(req: Request<Incoming>, dial_addrs: Vec<SocketAddr>) {
    let Ok(Ok(upgraded)) =
        tokio::time::timeout(PROXY_CONNECT_TIMEOUT, hyper::upgrade::on(req)).await
    else {
        return;
    };
    let Ok(Ok(mut server_stream)) =
        tokio::time::timeout(PROXY_CONNECT_TIMEOUT, TcpStream::connect(dial_addrs.as_slice()))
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

async fn forward_http_with_redirect_filter(
    state: &ProxyState,
    req: Request<Incoming>,
    target_url: &Url,
    origin: &str,
) -> Result<Response<ProxyBody>, Infallible> {
    let method = req.method().clone();
    let Ok(upstream_uri) = target_url.as_str().parse::<Uri>() else {
        state.record_event(
            &method,
            target_url.as_str(),
            origin,
            false,
            "invalid_upstream_uri",
            None,
        );
        return Ok(forbidden_response(
            "invalid_upstream_uri",
            "URI amont invalide",
        ));
    };

    let (mut parts, body) = req.into_parts();
    parts.uri = upstream_uri;
    parts.headers.remove("proxy-connection");
    let outbound = Request::from_parts(parts, body.boxed());

    let upstream_resp = match state.client.request(outbound).await {
        Ok(resp) => resp,
        Err(err) => {
            state.record_event(
                &method,
                target_url.as_str(),
                origin,
                false,
                "upstream_error",
                None,
            );
            return Ok(error_response(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                &format!("Échec amont EgressProxy : {err}"),
            ));
        }
    };

    if state.policy.block_redirects_outside_mandate
        && upstream_resp.status().is_redirection()
        && let Some(blocked) =
            check_redirect_response(state, &method, target_url, origin, &upstream_resp)
    {
        return Ok(blocked);
    }

    state.record_event(&method, target_url.as_str(), origin, true, "allowed", None);
    Ok(upstream_resp.map(BodyExt::boxed))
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

fn extract_http_target_url(req: &Request<Incoming>) -> Result<Url, ()> {
    let uri = req.uri();
    if uri.scheme().is_some() {
        return Url::parse(&uri.to_string()).map_err(|_| ());
    }
    let host = req
        .headers()
        .get(http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or(())?;
    let path_and_query = uri
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str);
    Url::parse(&format!("http://{host}{path_and_query}")).map_err(|_| ())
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

fn error_response(status: StatusCode, code: &str, msg: &str) -> Response<ProxyBody> {
    let mut resp = Response::new(full_body(msg));
    *resp.status_mut() = status;
    if let Ok(val) = HeaderValue::from_str(code) {
        resp.headers_mut().insert("x-unleash-egress-blocked", val);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_origin_normalizes_case_and_rejects_userinfo_and_file() {
        let plain = Url::parse("http://EXAMPLE.com/path").unwrap();
        assert_eq!(normalize_origin(&plain).unwrap(), "http://example.com:80");

        let tls = Url::parse("https://127.0.0.1:8443/v1").unwrap();
        assert_eq!(normalize_origin(&tls).unwrap(), "https://127.0.0.1:8443");

        let file = Url::parse("file:///etc/passwd").unwrap();
        assert!(matches!(
            normalize_origin(&file),
            Err(EgressError::EgressBlocked { .. })
        ));

        let userinfo = Url::parse("https://alice:secret@example.com/").unwrap();
        assert!(matches!(
            normalize_origin(&userinfo),
            Err(EgressError::EgressBlocked { .. })
        ));
    }

    #[test]
    fn host_port_allowlist_enforces_ssrf_and_port_rules() {
        let ok = EgressPolicy::from_host_ports(&["api.anthropic.com:443"]).unwrap();
        assert!(
            ok.check_origin("https://api.anthropic.com:443", ModelPolicy::Forbidden)
                .is_ok()
        );
        assert!(EgressPolicy::from_host_ports(&["api.anthropic.com"]).is_err());
        assert!(EgressPolicy::from_host_ports(&["api.anthropic.com:0"]).is_err());
        assert!(matches!(
            EgressPolicy::from_host_ports(&["169.254.169.254:80"]),
            Err(EgressError::EgressBlocked { .. })
        ));
        assert!(matches!(
            EgressPolicy::from_host_ports(&["127.0.0.1:8080"]),
            Err(EgressError::EgressBlocked { .. })
        ));
    }
}

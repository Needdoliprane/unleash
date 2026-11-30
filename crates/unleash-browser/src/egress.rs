// SPDX-License-Identifier: Apache-2.0
//! Proxy d'egress HTTP local lié au mandat d'exécution (`EgressProxy`), délégué à
//! [`unleash_platform::egress`].
//!
//! Filtre chaque requête HTTP et `CONNECT` selon la liste d'origines autorisées
//! par le manifeste ([`EgressPolicy`]), bloque les redirections `3xx` sortant du
//! périmètre autorisé, bloque les cibles `SSRF` et bloque toute destination identifiée
//! comme canari modèle sous `ModelPolicy::Forbidden`.

use std::collections::BTreeSet;
use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use unleash_domain::{LeaseId, ModelPolicy, RunId};
use unleash_platform::egress::{
    EgressError, EgressPolicy as PlatformEgressPolicy, EgressProxy as PlatformEgressProxy,
    normalize_origin as platform_normalize_origin, redact_url_for_audit,
};
use url::Url;

pub use unleash_platform::egress::{EgressAuditEvent, EgressProxyBinding};

use crate::error::BrowserError;

/// Politique d'egress autorisée par le manifeste du run navigateur.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressPolicy {
    /// Ensemble des origines normalisées (`scheme://host:port`) autorisées par le mandat.
    pub allowed_origins: BTreeSet<String>,
    /// Ensemble optionnel d'origines canaris de modèles à refuser explicitement sous `Forbidden`.
    pub model_canary_origins: BTreeSet<String>,
    /// Bloque toute redirection HTTP `3xx` pointant hors de `allowed_origins`.
    pub block_redirects_outside_mandate: bool,
}

impl EgressPolicy {
    /// Construit une politique autorisant uniquement les origines fournies (avec filtrage des redirections activé).
    ///
    /// # Errors
    /// - [`BrowserError::InvalidConfiguration`] si une URL fournie n'est pas une origine `HTTP`/`HTTPS` valide.
    /// - [`BrowserError::EgressBlocked`] si le schéma, les identifiants URL ou une cible `SSRF`
    ///   non loopback sont interdits.
    pub fn from_urls(allowed: &[&str]) -> Result<Self, BrowserError> {
        let platform = PlatformEgressPolicy::from_urls_allowing_loopback(allowed)
            .map_err(map_egress_error)?;
        Ok(Self {
            allowed_origins: platform.allowed_origins,
            model_canary_origins: platform.model_canary_origins,
            block_redirects_outside_mandate: platform.block_redirects_outside_mandate,
        })
    }

    /// Ajoute une origine canari de modèle à surveiller et bloquer sous `ModelPolicy::Forbidden`.
    ///
    /// # Errors
    /// - [`BrowserError::InvalidConfiguration`] si l'URL est invalide.
    /// - [`BrowserError::EgressBlocked`] si le schéma ou les identifiants URL sont interdits.
    pub fn add_model_canary_url(&mut self, raw: &str) -> Result<(), BrowserError> {
        let parsed = Url::parse(raw).map_err(|err| BrowserError::InvalidConfiguration {
            reason: format!("URL canari invalide '{}': {err}", redact_url_for_audit(raw)),
        })?;
        self.model_canary_origins.insert(normalize_origin(&parsed)?);
        Ok(())
    }

    /// Vérifie si une origine normalisée est admise par ce mandat et cette politique modèle.
    ///
    /// # Errors
    /// - [`BrowserError::EgressBlocked`] si l'origine vise un canari modèle sous `Forbidden`,
    ///   une cible `SSRF` interdite ou est absente de `allowed_origins`.
    pub fn check_origin(
        &self,
        origin: &str,
        model_policy: ModelPolicy,
    ) -> Result<(), BrowserError> {
        self.to_platform_policy()
            .check_origin(origin, model_policy)
            .map_err(map_egress_error)
    }

    fn to_platform_policy(&self) -> PlatformEgressPolicy {
        PlatformEgressPolicy {
            allowed_origins: self.allowed_origins.clone(),
            allowed_host_ports: BTreeSet::new(),
            model_canary_origins: self.model_canary_origins.clone(),
            block_redirects_outside_mandate: self.block_redirects_outside_mandate,
            allow_explicit_loopback_origins: true,
        }
    }
}

/// Normalise une URL vers sa forme canonique d'origine `scheme://host:port`.
///
/// Refuse tout schéma autre que `http`/`https` (`file:`, `javascript:`, `data:`) ainsi que
/// les identifiants intégrés dans l'URL (`user:pass@`).
///
/// # Errors
/// - [`BrowserError::EgressBlocked`] si le schéma est refusé ou que des identifiants sont présents.
/// - [`BrowserError::InvalidConfiguration`] si l'hôte est absent.
pub fn normalize_origin(url: &Url) -> Result<String, BrowserError> {
    platform_normalize_origin(url).map_err(map_egress_error)
}

/// Serveur proxy HTTP/1.1 loopback lié à un mandat d'exécution navigateur.
#[derive(Debug)]
pub struct EgressProxy(PlatformEgressProxy);

impl EgressProxy {
    /// Démarre un [`EgressProxy`] sur `127.0.0.1:0` pour le mandat indiqué.
    ///
    /// # Errors
    /// - [`BrowserError::InvalidConfiguration`] si le bind loopback échoue.
    pub async fn start(
        run_id: RunId,
        lease_id: LeaseId,
        model_policy: ModelPolicy,
        policy: EgressPolicy,
    ) -> Result<Self, BrowserError> {
        let proxy =
            PlatformEgressProxy::start(run_id, lease_id, model_policy, policy.to_platform_policy())
                .await
                .map_err(map_egress_error)?;
        Ok(Self(proxy))
    }

    /// Adresse socket loopback sur laquelle le proxy écoute.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.0.addr()
    }

    /// Retourne une preuve vérifiable de liaison active de ce proxy loopback.
    #[must_use]
    pub fn binding_proof(&self) -> EgressProxyBinding {
        self.0.binding_proof()
    }

    /// URL HTTP du proxy à passer aux capacités `WebDriver` (`http://127.0.0.1:<port>`).
    #[must_use]
    pub fn proxy_url_string(&self) -> String {
        self.0.proxy_url_string()
    }

    /// Drapeaux de ligne de commande `Chrome for Testing` forçant le trafic (y compris loopback)
    /// via le proxy d'egress et désactivant `QUIC` / `UDP` `WebRTC` non proxifié.
    #[must_use]
    pub fn chrome_proxy_flags(&self) -> Vec<String> {
        self.0.chrome_proxy_flags()
    }

    /// Révoque immédiatement le mandat : toute requête suivante est bloquée (`403 Forbidden`).
    pub fn revoke(&self) {
        self.0.revoke();
    }

    /// Nombre total de requêtes ou redirections bloquées depuis le démarrage.
    #[must_use]
    pub fn blocked_count(&self) -> u64 {
        self.0.blocked_count()
    }

    /// Retourne une copie des événements d'audit capturés.
    #[must_use]
    pub fn audit_events(&self) -> Vec<EgressAuditEvent> {
        self.0.audit_events()
    }

    /// Arrête proprement le serveur proxy ainsi que toutes les connexions et tunnels actifs.
    pub async fn shutdown(self) {
        self.0.shutdown().await;
    }
}

fn map_egress_error(err: EgressError) -> BrowserError {
    match err {
        EgressError::EgressBlocked { origin, reason } => {
            BrowserError::EgressBlocked { origin, reason }
        }
        EgressError::InvalidConfiguration { reason } => {
            BrowserError::InvalidConfiguration { reason }
        }
        other => BrowserError::InvalidConfiguration {
            reason: other.to_string(),
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http::{Method, Request, StatusCode};
    use http_body_util::Empty;
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinSet;

    #[test]
    fn origin_normalization_rejects_non_http_and_userinfo() {
        let plain_url = Url::parse("http://EXAMPLE.com/cart").unwrap();
        assert_eq!(
            normalize_origin(&plain_url).unwrap(),
            "http://example.com:80"
        );

        let tls_url = Url::parse("https://127.0.0.1:8443/pay").unwrap();
        assert_eq!(
            normalize_origin(&tls_url).unwrap(),
            "https://127.0.0.1:8443"
        );

        let file_url = Url::parse("file:///etc/passwd").unwrap();
        assert!(matches!(
            normalize_origin(&file_url),
            Err(BrowserError::EgressBlocked { .. })
        ));

        let userinfo = Url::parse("http://user:secret@example.com/").unwrap();
        assert!(matches!(
            normalize_origin(&userinfo),
            Err(BrowserError::EgressBlocked { .. })
        ));
    }

    #[tokio::test]
    async fn proxy_connect_tunnel_runs_and_shuts_down_cleanly() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let mut upstream_set = JoinSet::new();
        upstream_set.spawn(async move {
            if let Ok((mut sock, _)) = upstream.accept().await {
                let mut buf = [0_u8; 4];
                if sock.read_exact(&mut buf).await.is_ok() {
                    let _ = sock.write_all(&buf).await;
                }
            }
        });

        let origin_url = format!("https://{upstream_addr}");
        let policy = EgressPolicy::from_urls(&[&origin_url]).unwrap();
        let proxy = EgressProxy::start(
            RunId::from_u128(99),
            LeaseId::from_u128(199),
            ModelPolicy::Forbidden,
            policy,
        )
        .await
        .unwrap();

        let stream = TcpStream::connect(proxy.addr()).await.unwrap();
        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
        let mut conn_set = JoinSet::new();
        conn_set.spawn(async move {
            let _ = conn.with_upgrades().await;
        });

        let req = Request::builder()
            .method(Method::CONNECT)
            .uri(upstream_addr.to_string())
            .body(Empty::<Bytes>::new())
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let upgraded = hyper::upgrade::on(resp).await.unwrap();
        let mut tunnel_io = TokioIo::new(upgraded);
        tunnel_io.write_all(b"ping").await.unwrap();
        let mut echoed = [0_u8; 4];
        tunnel_io.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"ping");
        drop(tunnel_io);
        drop(sender);

        assert!(
            proxy
                .audit_events()
                .iter()
                .any(|ev| ev.allowed && ev.reason == "allowed_connect")
        );
        let binding: EgressProxyBinding = proxy.binding_proof();
        assert!(binding.is_active());
        proxy.shutdown().await;
        assert!(!binding.is_active());
        upstream_set.shutdown().await;
        conn_set.shutdown().await;
    }

    #[test]
    fn browser_egress_policy_denies_unknown_fields_and_redacts_canary_errors() {
        let json = r#"{
            "allowed_origins": [],
            "model_canary_origins": [],
            "block_redirects_outside_mandate": true,
            "unknown_field": 1
        }"#;
        assert!(serde_json::from_str::<EgressPolicy>(json).is_err());

        let mut policy = EgressPolicy::default();
        let err = policy
            .add_model_canary_url("notaurl://user:secret_can@bad/p?tok=leak")
            .unwrap_err();
        assert!(!err.to_string().contains("secret_can"));
        assert!(!err.to_string().contains("leak"));
    }

    #[test]
    fn policy_blocks_canary_under_forbidden_and_ssrf_metadata() {
        let mut policy = EgressPolicy::from_urls(&["http://127.0.0.1:8080"]).unwrap();
        policy
            .add_model_canary_url("http://127.0.0.1:9090/v1/chat")
            .unwrap();

        assert!(
            policy
                .check_origin("http://127.0.0.1:8080", ModelPolicy::Forbidden)
                .is_ok()
        );
        assert!(matches!(
            policy.check_origin("http://127.0.0.1:9090", ModelPolicy::Forbidden),
            Err(BrowserError::EgressBlocked { reason, .. }) if reason == "model_policy_forbidden"
        ));
        assert!(matches!(
            EgressPolicy::from_urls(&["http://169.254.169.254/latest"]),
            Err(BrowserError::EgressBlocked { .. })
        ));
    }
}

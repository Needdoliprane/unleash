// SPDX-License-Identifier: Apache-2.0
//! Transport HTTP/TLS durci (`rustls`), CA privée PEM, mTLS client et souveraineté (ADR-28).
//!
//! - HTTPS obligatoire hors loopback qualifié (`PlacementClass::SelfHostedPrivate` et
//!   `PlacementClass::ExternalCloud` refusent tout schéma `http://`).
//! - Zéro désactivation TLS (`danger_accept_invalid_certs` n'existe pas dans ce module).
//! - Supporte `ca_cert_file` (bundle PEM d'AC privée, ex. PKI interne ou `ovtp-ops`) et mTLS
//!   client optionnel (`client_cert_file` + `client_key_file`) avec vérification stricte des
//!   permissions POSIX `0600`/`0400` sur la clé privée avant toute lecture (`INV-052`).
//! - Résolution DNS consciente du placement (`LocalLoopback` = loopback seul anti-faux-local,
//!   `SelfHostedPrivate` = RFC 1918/CGNAT/ULA seulement, résolues ou littérales, sans IMDS ;
//!   `ExternalCloud` = sans loopback/IMDS ni exigence de classe d'adresse (PrivateLink admis)),
//!   zéro proxy implicite (`no_proxy()`) et zéro redirection (`Policy::none()`).
//! - Garde-fous de souveraineté (`validate_fallback_sovereignty`) et découverte d'inventaire
//!   passive (`/v1/models`, `/v1beta/models`) sans chargement silencieux de poids.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderName, HeaderValue};
use reqwest::{Certificate, Client, Identity, Url};
use thiserror::Error;
use unleash_domain::ModelPolicy;
use unleash_protocol::provider_inventory::{
    GeminiModelsInventory, MAX_INVENTORY_LIST_BYTES, OpenAiModelsInventory,
};
use unleash_protocol::{
    PlacementClass, ProviderTlsConfig, is_forbidden_remote_ip, is_loopback_ip,
    is_private_network_ip,
};
use zeroize::Zeroizing;

/// Taille maximale autorisée pour un fichier PEM (CA ou certificat/clé mTLS : 256 Kio).
pub const MAX_TLS_PEM_FILE_BYTES: u64 = 256 * 1024;

/// Erreur de configuration ou d'établissement du transport TLS/mTLS (fail-closed).
#[derive(Debug, Error)]
pub enum TlsTransportError {
    /// Schéma HTTP clair interdit hors loopback qualifié.
    #[error("HTTPS obligatoire pour la classe de placement `{placement}`")]
    HttpsRequired {
        /// Classe de placement ayant exigé HTTPS.
        placement: &'static str,
    },
    /// URL mal formée ou portant des informations interdites (`?key=`, userinfo, fragment).
    #[error("URL de transport invalide : {reason}")]
    InvalidUrl {
        /// Motif sûr sans secret.
        reason: String,
    },
    /// Fichier PEM absent, illisible, trop grand ou non régulier.
    #[error("fichier TLS invalide ({role}) : {reason}")]
    InvalidPemFile {
        /// Rôle du fichier (`ca_cert_file`, `client_cert_file`, `client_key_file`).
        role: &'static str,
        /// Motif sûr sans contenu de fichier.
        reason: String,
    },
    /// Clé privée mTLS exposée à d'autres utilisateurs/groupes (`mode & 0o077 != 0`).
    #[error("permissions de clé privée mTLS trop permissives (attendu 0600 ou 0400)")]
    InsecureKeyPermissions,
    /// Paire mTLS incomplète (certificat sans clé ou inversement).
    #[error("configuration mTLS incomplète : client_cert_file et client_key_file requis ensemble")]
    IncompleteMtlsPair,
    /// En-tête HTTP non-secret invalide ou portant un nom réservé aux secrets.
    #[error("en-tête supplémentaire refusé : {reason}")]
    InvalidHeader {
        /// Motif sûr sans valeur.
        reason: String,
    },
    /// Échec de construction du client `reqwest` / `rustls`.
    #[error("impossible de construire le client HTTP/TLS durci")]
    ClientBuildFailed,
    /// Échec réseau ou TLS lors d'un échange passif d'inventaire.
    #[error("échange réseau/TLS refusé ou indisponible")]
    NetworkFailed,
    /// Réponse HTTP non-2xx ou corps d'inventaire invalide/hors plafond.
    #[error("réponse d'inventaire refusée (HTTP {status})")]
    InventoryRejected {
        /// Statut HTTP observé (0 si dépassement de taille ou JSON invalide).
        status: u16,
    },
}

/// Violation de souveraineté ou de politique modèle avant tout dispatch (ADR-28).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SovereigntyError {
    /// `model_policy = forbidden` interdit toute inférence (locale, auto-hébergée, cloud, probe, embedding).
    #[error("inférence strictement interdite par model_policy=forbidden")]
    ModelPolicyForbidden,
    /// Repli interdit entre classes de placement (ex. `local_loopback` -> `self_hosted_private`/`external_cloud`,
    /// ou `self_hosted_private` -> `external_cloud`).
    #[error("repli souverain refusé de `{primary}` vers `{target}`")]
    ForbiddenPlacementFallback {
        /// Classe de placement primaire.
        primary: &'static str,
        /// Classe de placement de repli refusée.
        target: &'static str,
    },
}

/// Vérifie la souveraineté avant tout appel ou repli vers un profil cible (ADR-28).
///
/// # Errors
/// Retourne [`SovereigntyError::ModelPolicyForbidden`] si `model_policy == ModelPolicy::Forbidden`,
/// ou [`SovereigntyError::ForbiddenPlacementFallback`] si le repli élargit le périmètre de données.
pub const fn validate_fallback_sovereignty(
    primary: PlacementClass,
    target: PlacementClass,
    model_policy: ModelPolicy,
) -> Result<(), SovereigntyError> {
    if matches!(model_policy, ModelPolicy::Forbidden) {
        return Err(SovereigntyError::ModelPolicyForbidden);
    }
    if !primary.allows_fallback_to(target) {
        return Err(SovereigntyError::ForbiddenPlacementFallback {
            primary: primary.as_str(),
            target: target.as_str(),
        });
    }
    Ok(())
}

/// Paramètres de sécurité transport d'un profil fournisseur (ADR-28).
#[derive(Debug, Clone)]
pub struct ProviderTransportSecurity {
    /// Classe de placement effective du profil.
    pub placement: PlacementClass,
    /// Configuration TLS/mTLS optionnelle (CA privée PEM et/ou identité client).
    pub tls: Option<ProviderTlsConfig>,
    /// Délai maximal de connexion TCP/TLS.
    pub connect_timeout: Duration,
    /// Délai maximal de l'échange HTTP complet.
    pub request_timeout: Duration,
    /// En-têtes HTTP non-secrets optionnels (ex. `HTTP-Referer`, `X-Title`).
    pub extra_headers: BTreeMap<String, String>,
    /// Autorise explicitement les adresses loopback sur `SelfHostedPrivate`/`ExternalCloud`
    /// pour les fixtures et tests sur serveur `rustls` éphémère local.
    pub allow_loopback_for_tests: bool,
}

impl ProviderTransportSecurity {
    /// Crée une politique transport par défaut pour une classe de placement donnée.
    #[must_use]
    pub const fn new(
        placement: PlacementClass,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Self {
        Self {
            placement,
            tls: None,
            connect_timeout,
            request_timeout,
            extra_headers: BTreeMap::new(),
            allow_loopback_for_tests: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PlacementAwareDnsResolver {
    pub(crate) placement: PlacementClass,
    pub(crate) allow_loopback_for_tests: bool,
}

impl PlacementAwareDnsResolver {
    fn allows_ip(self, ip: IpAddr) -> bool {
        if is_forbidden_remote_ip(ip) {
            return false;
        }
        match self.placement {
            PlacementClass::LocalLoopback => is_loopback_ip(ip),
            PlacementClass::SelfHostedPrivate => {
                is_private_network_ip(ip) || (self.allow_loopback_for_tests && is_loopback_ip(ip))
            }
            // D2 : PrivateLink / Private Endpoint résolvent en RFC 1918.
            PlacementClass::ExternalCloud => self.allow_loopback_for_tests || !is_loopback_ip(ip),
            _ => false,
        }
    }
}

impl reqwest::dns::Resolve for PlacementAwareDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let policy = *self;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let trimmed = host.trim_start_matches('[').trim_end_matches(']');
            let candidates: Vec<std::net::SocketAddr> = if let Ok(ip) = trimmed.parse::<IpAddr>() {
                vec![std::net::SocketAddr::new(ip, 0)]
            } else {
                tokio::net::lookup_host((trimmed, 0)).await?.collect()
            };
            // En mode LocalLoopback, TOUTES les adresses résolues doivent être loopback (anti-faux-local).
            if policy.placement == PlacementClass::LocalLoopback
                && (candidates.is_empty()
                    || candidates.iter().any(|addr| !policy.allows_ip(addr.ip())))
            {
                let err: Box<dyn std::error::Error + Send + Sync> = Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "local_loopback endpoint resolved to a non-loopback address (anti-false-local)",
                ));
                return Err(err);
            }
            let allowed: Vec<std::net::SocketAddr> = candidates
                .into_iter()
                .filter(|addr| policy.allows_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                let err: Box<dyn std::error::Error + Send + Sync> = Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "resolved provider endpoint IP rejected by placement/SSRF policy",
                ));
                return Err(err);
            }
            let addrs: reqwest::dns::Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

/// `reqwest` ne consulte pas le résolveur pour une IP littérale : ce garde lui applique la même
/// politique de placement avant toute connexion (`OPUS-191`).
pub(crate) fn url_literal_ip_allowed(
    url: &Url,
    placement: PlacementClass,
    allow_loopback_for_tests: bool,
) -> bool {
    url.host_str()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|bare| bare.parse::<IpAddr>().ok())
        .is_none_or(|ip| {
            PlacementAwareDnsResolver {
                placement,
                allow_loopback_for_tests,
            }
            .allows_ip(ip)
        })
}

fn read_bounded_pem_file(
    path_str: &str,
    role: &'static str,
    require_private_key_mode: bool,
) -> Result<Zeroizing<Vec<u8>>, TlsTransportError> {
    let path = Path::new(path_str);
    if path.components().any(|comp| {
        matches!(comp, std::path::Component::ParentDir)
            || matches!(comp, std::path::Component::Normal(seg) if seg == ".claude")
    }) {
        return Err(TlsTransportError::InvalidPemFile {
            role,
            reason: String::from("chemin PEM avec traversée '..' ou '.claude' interdit"),
        });
    }
    let meta = fs::metadata(path).map_err(|_| TlsTransportError::InvalidPemFile {
        role,
        reason: String::from("fichier introuvable ou inaccessible"),
    })?;
    if !meta.is_file() {
        return Err(TlsTransportError::InvalidPemFile {
            role,
            reason: String::from("doit être un fichier régulier"),
        });
    }
    if meta.len() == 0 || meta.len() > MAX_TLS_PEM_FILE_BYTES {
        return Err(TlsTransportError::InvalidPemFile {
            role,
            reason: String::from("taille vide ou supérieure à 256 Kio"),
        });
    }
    if require_private_key_mode {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = meta.permissions().mode() & 0o777;
            if (mode & 0o077) != 0 {
                return Err(TlsTransportError::InsecureKeyPermissions);
            }
        }
    }
    let bytes = fs::read(path).map_err(|_| TlsTransportError::InvalidPemFile {
        role,
        reason: String::from("lecture impossible"),
    })?;
    Ok(Zeroizing::new(bytes))
}

fn is_url_host_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    trimmed.parse::<IpAddr>().is_ok_and(is_loopback_ip)
}

/// Valide une URL de destination vis-à-vis de la classe de placement (HTTPS obligatoire hors loopback,
/// aucun secret `?key=` dans la query string, aucune redirection implicite).
///
/// # Errors
/// Retourne [`TlsTransportError::HttpsRequired`] ou [`TlsTransportError::InvalidUrl`].
pub fn validate_endpoint_url_for_placement(
    raw_url: &str,
    placement: PlacementClass,
) -> Result<Url, TlsTransportError> {
    validate_endpoint_url_for_placement_checked(raw_url, placement, false)
}

pub(crate) fn validate_endpoint_url_for_placement_checked(
    raw_url: &str,
    placement: PlacementClass,
    allow_loopback: bool,
) -> Result<Url, TlsTransportError> {
    let url = Url::parse(raw_url.trim()).map_err(|_| TlsTransportError::InvalidUrl {
        reason: String::from("URL mal formée"),
    })?;
    if url.cannot_be_a_base()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(TlsTransportError::InvalidUrl {
            reason: String::from("userinfo ou fragment interdit dans l'endpoint"),
        });
    }
    if url.query_pairs().any(|(k, _)| {
        k.eq_ignore_ascii_case("key")
            || k.eq_ignore_ascii_case("api_key")
            || k.eq_ignore_ascii_case("access_token")
            || k.eq_ignore_ascii_case("token")
            || k.eq_ignore_ascii_case("secret")
            || k.eq_ignore_ascii_case("x-goog-api-key")
    }) {
        return Err(TlsTransportError::InvalidUrl {
            reason: String::from(
                "paramètre secret (?key= / ?api_key= / ?token= / ?access_token=) interdit dans l'URL (INV-052)",
            ),
        });
    }
    if url.port() == Some(0) || url.port_or_known_default().is_none_or(|p| p == 0) {
        return Err(TlsTransportError::InvalidUrl {
            reason: String::from("port 0 interdit dans l'endpoint"),
        });
    }
    if let Some(host) = url.host_str() {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = bare.parse::<IpAddr>() {
            if is_forbidden_remote_ip(ip) {
                return Err(TlsTransportError::InvalidUrl {
                    reason: String::from(
                        "adresse IP IMDS, link-local, non spécifiée, broadcast ou multicast interdite",
                    ),
                });
            }
            if placement != PlacementClass::LocalLoopback && !allow_loopback && is_loopback_ip(ip) {
                return Err(TlsTransportError::InvalidUrl {
                    reason: String::from(
                        "adresse IP loopback littérale interdite pour cette classe de placement",
                    ),
                });
            }
            if placement == PlacementClass::SelfHostedPrivate
                && !url_literal_ip_allowed(&url, placement, allow_loopback)
            {
                return Err(TlsTransportError::InvalidUrl {
                    reason: String::from(
                        "self_hosted_private exige une IP privée (RFC 1918, CGNAT ou ULA)",
                    ),
                });
            }
        }
    }
    match url.scheme() {
        "https" => {
            if placement == PlacementClass::LocalLoopback && !is_url_host_loopback(&url) {
                return Err(TlsTransportError::InvalidUrl {
                    reason: String::from("local_loopback interdit tout hôte non loopback"),
                });
            }
            Ok(url)
        }
        "http" => {
            if placement != PlacementClass::LocalLoopback || !is_url_host_loopback(&url) {
                return Err(TlsTransportError::HttpsRequired {
                    placement: placement.as_str(),
                });
            }
            Ok(url)
        }
        _ => Err(TlsTransportError::InvalidUrl {
            reason: String::from("schéma autorisé : https (ou http loopback qualifié)"),
        }),
    }
}

/// Construit un client HTTP/TLS durci (`reqwest` + `rustls`) selon [`ProviderTransportSecurity`].
///
/// - Si `ca_cert_file` est fourni, épingle strictement le bundle PEM d'AC privée (`tls_certs_only`),
///   garantissant le refus fail-closed si le serveur présente un certificat non signé par cette AC.
/// - Si `client_cert_file` + `client_key_file` sont fournis, vérifie le mode `0600`/`0400` de la clé
///   et configure l'identité mTLS client (`rustls`).
/// - Ne désactive jamais la vérification TLS (`danger_accept_invalid_certs` absent).
///
/// # Errors
/// Retourne [`TlsTransportError`] si les fichiers PEM, permissions ou bornes sont invalides.
pub fn build_provider_http_client(
    security: &ProviderTransportSecurity,
) -> Result<Client, TlsTransportError> {
    build_provider_http_client_with_fixture_roots(security, &[])
}

pub(crate) fn build_provider_http_client_with_fixture_roots(
    security: &ProviderTransportSecurity,
    fixture_roots: &[Certificate],
) -> Result<Client, TlsTransportError> {
    let https_only = security.placement != PlacementClass::LocalLoopback;
    let mut builder = Client::builder()
        .tls_backend_rustls()
        .https_only(https_only)
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .dns_resolver(Arc::new(PlacementAwareDnsResolver {
            placement: security.placement,
            allow_loopback_for_tests: security.allow_loopback_for_tests,
        }))
        .connect_timeout(security.connect_timeout)
        .timeout(security.request_timeout);

    let has_private_ca = security
        .tls
        .as_ref()
        .and_then(|cfg| cfg.ca_cert_file.as_ref())
        .is_some();
    if !has_private_ca && !fixture_roots.is_empty() {
        builder = builder.tls_certs_only(fixture_roots.iter().cloned());
    }
    if let Some(tls) = &security.tls {
        builder = apply_provider_tls_to_builder(builder, tls)?;
    }

    if !security.extra_headers.is_empty() {
        let mut headers = reqwest::header::HeaderMap::new();
        for (raw_name, raw_val) in &security.extra_headers {
            if unleash_protocol::is_forbidden_extra_header_name(raw_name) {
                return Err(TlsTransportError::InvalidHeader {
                    reason: String::from(
                        "en-tête interdit (secret, framing, hop-by-hop ou spoofing proxy) dans extra_headers",
                    ),
                });
            }
            let name = HeaderName::from_bytes(raw_name.as_bytes()).map_err(|_| {
                TlsTransportError::InvalidHeader {
                    reason: String::from("nom d'en-tête HTTP invalide"),
                }
            })?;
            let val =
                HeaderValue::from_str(raw_val).map_err(|_| TlsTransportError::InvalidHeader {
                    reason: String::from("valeur d'en-tête HTTP invalide"),
                })?;
            headers.insert(name, val);
        }
        builder = builder.default_headers(headers);
    }

    builder
        .build()
        .map_err(|_| TlsTransportError::ClientBuildFailed)
}

/// Applique la configuration PEM (AC privée épinglée + identité mTLS `0600`/`0400`) à un
/// [`reqwest::ClientBuilder`] sans jamais désactiver la vérification TLS.
pub(crate) fn apply_provider_tls_to_builder(
    mut builder: reqwest::ClientBuilder,
    tls: &ProviderTlsConfig,
) -> Result<reqwest::ClientBuilder, TlsTransportError> {
    if let Some(ca_path) = &tls.ca_cert_file {
        let ca_pem = read_bounded_pem_file(ca_path, "ca_cert_file", false)?;
        let certs = Certificate::from_pem_bundle(&ca_pem).map_err(|_| {
            TlsTransportError::InvalidPemFile {
                role: "ca_cert_file",
                reason: String::from("bundle PEM de certificats invalide"),
            }
        })?;
        if certs.is_empty() {
            return Err(TlsTransportError::InvalidPemFile {
                role: "ca_cert_file",
                reason: String::from("aucun certificat trouvé dans le bundle PEM"),
            });
        }
        builder = builder.tls_certs_only(certs);
    }
    match (&tls.client_cert_file, &tls.client_key_file) {
        (Some(cert_path), Some(key_path)) => {
            let cert_pem = read_bounded_pem_file(cert_path, "client_cert_file", false)?;
            let key_pem = read_bounded_pem_file(key_path, "client_key_file", true)?;
            let mut combined = Zeroizing::new(Vec::with_capacity(
                cert_pem
                    .len()
                    .saturating_add(key_pem.len())
                    .saturating_add(2),
            ));
            combined.extend_from_slice(&cert_pem);
            if !combined.ends_with(b"\n") {
                combined.push(b'\n');
            }
            combined.extend_from_slice(&key_pem);
            let identity =
                Identity::from_pem(&combined).map_err(|_| TlsTransportError::InvalidPemFile {
                    role: "client_cert_file+client_key_file",
                    reason: String::from("paire PEM certificat/clé mTLS invalide"),
                })?;
            builder = builder.identity(identity);
        }
        (None, None) => {}
        (Some(_), None) | (None, Some(_)) => {
            return Err(TlsTransportError::IncompleteMtlsPair);
        }
    }
    Ok(builder)
}

async fn read_bounded_body(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, TlsTransportError> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(TlsTransportError::InventoryRejected { status: 0 });
    }
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| TlsTransportError::NetworkFailed)?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(TlsTransportError::InventoryRejected { status: 0 });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Découverte passive `GET /v1/models` pour serveurs compatibles `OpenAI` (locaux et auto-hébergés :
/// LM Studio, llama.cpp, MLX, vLLM, `SGLang`, TGI, `LiteLLM`, `OpenRouter`, Mistral, `RamaLama`, `LocalAI`, Jan).
///
/// Ne déclenche aucun chargement de poids ni aucune génération.
///
/// # Errors
/// Retourne [`TlsTransportError`] si la validation TLS/URL échoue ou si la réponse est rejetée.
pub async fn discover_openai_models(
    models_url: &str,
    security: &ProviderTransportSecurity,
    bearer_token: Option<&str>,
) -> Result<OpenAiModelsInventory, TlsTransportError> {
    let url = validate_endpoint_url_for_placement_checked(
        models_url,
        security.placement,
        security.allow_loopback_for_tests,
    )?;
    if security.placement != PlacementClass::LocalLoopback
        && !security.allow_loopback_for_tests
        && is_url_host_loopback(&url)
    {
        return Err(TlsTransportError::InvalidUrl {
            reason: String::from("hôte loopback littéral interdit pour cette classe de placement"),
        });
    }
    let client = build_provider_http_client(security)?;
    let mut req = client.get(url).header(ACCEPT, "application/json");
    if let Some(token) = bearer_token {
        let bearer = Zeroizing::new(format!("Bearer {token}"));
        let mut hv = HeaderValue::from_str(bearer.as_str()).map_err(|_| {
            TlsTransportError::InvalidHeader {
                reason: String::from("jeton Bearer invalide"),
            }
        })?;
        hv.set_sensitive(true);
        req = req.header(AUTHORIZATION, hv);
    }
    let resp = req
        .send()
        .await
        .map_err(|_| TlsTransportError::NetworkFailed)?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        return Err(TlsTransportError::InventoryRejected { status });
    }
    let bytes = read_bounded_body(resp, MAX_INVENTORY_LIST_BYTES).await?;
    serde_json::from_slice(&bytes).map_err(|_| TlsTransportError::InventoryRejected { status: 0 })
}

/// Mode d'authentification d'inventaire Google Gemini (`x-goog-api-key` ou `Bearer` Vertex, jamais `?key=`).
#[derive(Clone, Copy)]
pub enum GeminiInventoryAuth<'a> {
    /// Clé API Google AI Studio transmise exclusivement par en-tête `x-goog-api-key`.
    GoogleApiKey(&'a str),
    /// Jeton `OAuth2` / Vertex AI transmis par `Authorization: Bearer`.
    VertexBearer(&'a str),
}

/// Découverte passive `GET /v1beta/models` Google Gemini / Vertex AI (zéro `?key=` dans l'URL).
///
/// # Errors
/// Retourne [`TlsTransportError`] si la validation TLS/URL échoue ou si la réponse est rejetée.
pub async fn discover_gemini_models(
    models_url: &str,
    security: &ProviderTransportSecurity,
    auth: GeminiInventoryAuth<'_>,
) -> Result<GeminiModelsInventory, TlsTransportError> {
    let url = validate_endpoint_url_for_placement_checked(
        models_url,
        security.placement,
        security.allow_loopback_for_tests,
    )?;
    if security.placement != PlacementClass::LocalLoopback
        && !security.allow_loopback_for_tests
        && is_url_host_loopback(&url)
    {
        return Err(TlsTransportError::InvalidUrl {
            reason: String::from("hôte loopback littéral interdit pour cette classe de placement"),
        });
    }
    if url.query().is_some() {
        return Err(TlsTransportError::InvalidUrl {
            reason: String::from(
                "chaîne de requête interdite sur l'inventaire Google Gemini (INV-052)",
            ),
        });
    }
    let client = build_provider_http_client(security)?;
    let mut req = client.get(url).header(ACCEPT, "application/json");
    match auth {
        GeminiInventoryAuth::GoogleApiKey(key) => {
            let mut hv =
                HeaderValue::from_str(key).map_err(|_| TlsTransportError::InvalidHeader {
                    reason: String::from("clé x-goog-api-key invalide"),
                })?;
            hv.set_sensitive(true);
            req = req.header("x-goog-api-key", hv);
        }
        GeminiInventoryAuth::VertexBearer(token) => {
            let bearer = Zeroizing::new(format!("Bearer {token}"));
            let mut hv = HeaderValue::from_str(bearer.as_str()).map_err(|_| {
                TlsTransportError::InvalidHeader {
                    reason: String::from("jeton Bearer Vertex invalide"),
                }
            })?;
            hv.set_sensitive(true);
            req = req.header(AUTHORIZATION, hv);
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|_| TlsTransportError::NetworkFailed)?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        return Err(TlsTransportError::InventoryRejected { status });
    }
    let bytes = read_bounded_body(resp, MAX_INVENTORY_LIST_BYTES).await?;
    serde_json::from_slice(&bytes).map_err(|_| TlsTransportError::InventoryRejected { status: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_endpoint_url_blocks_all_secret_query_parameters_case_insensitively() {
        for bad in [
            "https://generativelanguage.googleapis.com/v1beta/models?key=AIzaFake",
            "https://generativelanguage.googleapis.com/v1beta/models?KEY=AIzaFake",
            "https://api.example.com/v1/models?api_key=sk-test",
            "https://api.example.com/v1/models?access_token=ya29.fake",
            "https://api.example.com/v1/models?TOKEN=secret",
            "https://api.example.com/v1/models?secret=topsecret",
            "https://generativelanguage.googleapis.com/v1beta/models?x-goog-api-key=AIzaFake",
        ] {
            assert!(
                validate_endpoint_url_for_placement(bad, PlacementClass::ExternalCloud).is_err(),
                "secret-bearing query URL MUST be rejected: {bad}"
            );
        }
    }

    #[test]
    fn opus_190_validate_endpoint_url_rejects_nat64_and_ipv6_imds_literals() {
        for bad in [
            "https://[64:ff9b::a9fe:a9fe]/v1/chat/completions",
            "https://[64:ff9b:1::a9fe:a9fe]/v1/chat/completions",
            "https://[fd00:ec2::254]/latest/meta-data",
            "https://[fd20:ce::254]/v1/models",
            "https://100.100.100.200/v1/models",
        ] {
            assert!(
                validate_endpoint_url_for_placement(bad, PlacementClass::SelfHostedPrivate)
                    .is_err(),
                "OPUS-190 : endpoint IMDS/NAT64 interdit doit être refusé : {bad}"
            );
        }
    }

    #[test]
    fn opus_191_self_hosted_private_resolver_requires_private_network() {
        let shp = PlacementAwareDnsResolver {
            placement: PlacementClass::SelfHostedPrivate,
            allow_loopback_for_tests: false,
        };
        for public in [
            "8.8.8.8",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "fd00:ec2::254",
            "100.100.100.200",
        ] {
            assert!(
                !shp.allows_ip(public.parse().unwrap()),
                "SelfHostedPrivate admet {public}"
            );
        }
        for private in [
            "10.0.0.5",
            "172.16.0.1",
            "192.168.1.10",
            "100.64.0.1",
            "fd12:3456::1",
            "::ffff:10.0.0.5",
        ] {
            assert!(
                shp.allows_ip(private.parse().unwrap()),
                "SelfHostedPrivate refuse {private}"
            );
        }
        assert!(!shp.allows_ip("127.0.0.1".parse().unwrap()));
        let fixture = PlacementAwareDnsResolver {
            allow_loopback_for_tests: true,
            ..shp
        };
        assert!(fixture.allows_ip("127.0.0.1".parse().unwrap()));
        assert!(!fixture.allows_ip("8.8.8.8".parse().unwrap()));
        // D2 : ExternalCloud sans exigence de classe d'adresse (PrivateLink / Private Endpoint).
        let ext = PlacementAwareDnsResolver {
            placement: PlacementClass::ExternalCloud,
            allow_loopback_for_tests: false,
        };
        assert!(ext.allows_ip("10.0.0.5".parse().unwrap()));
        assert!(ext.allows_ip("8.8.8.8".parse().unwrap()));
    }

    #[tokio::test]
    async fn opus_191_self_hosted_private_resolution_rejects_public_address() {
        use reqwest::dns::Resolve as _;
        let shp = PlacementAwareDnsResolver {
            placement: PlacementClass::SelfHostedPrivate,
            allow_loopback_for_tests: false,
        };
        let public = "8.8.8.8".parse::<reqwest::dns::Name>().unwrap();
        assert!(
            shp.resolve(public).await.is_err(),
            "aucune adresse publique ne doit sortir du résolveur"
        );
        let private = "10.0.0.5".parse::<reqwest::dns::Name>().unwrap();
        assert!(shp.resolve(private).await.is_ok());
    }

    #[test]
    fn opus_191_self_hosted_private_rejects_public_ip_literal_before_network() {
        for bad in [
            "https://8.8.8.8/v1/models",
            "https://[2606:4700::1111]/v1/models",
        ] {
            assert!(
                validate_endpoint_url_for_placement(bad, PlacementClass::SelfHostedPrivate)
                    .is_err(),
                "IP littérale publique admise en self_hosted_private : {bad}"
            );
        }
        assert!(
            validate_endpoint_url_for_placement(
                "https://10.0.0.5/v1/models",
                PlacementClass::SelfHostedPrivate,
            )
            .is_ok()
        );
        assert!(
            validate_endpoint_url_for_placement(
                "https://10.0.0.5/v1/models",
                PlacementClass::ExternalCloud,
            )
            .is_ok()
        );
    }
}

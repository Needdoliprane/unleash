// SPDX-License-Identifier: Apache-2.0
//! Configuration fermée `[web]` et validation fail-closed au démarrage (`ADR-27`).
//!
//! Tous les schémas TOML imposent `#[serde(deny_unknown_fields)]`, rejettent tout chemin sous
//! `.claude/` (`INV-046`), refusent l'exposition distante non authentifiée ou en HTTP clair sans
//! opt-in explicite, et chargent les fichiers secrets par lecture confinée (`mode & 0o037 == 0`,
//! prise en charge des liens symboliques confinés `..data/` Kubernetes, tampon `Zeroizing`).

use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use argon2::{Algorithm, PasswordHash};
use http::header::HeaderName;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use unleash_platform::assert_not_under_claude;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::WebError;

/// Adresse d'écoute par défaut (loopback strict `127.0.0.1:7432`).
pub const DEFAULT_LISTEN_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7432);

/// Durée de vie maximale absolue d'une session par défaut (8 heures).
pub const DEFAULT_SESSION_TTL_SECS: u64 = 28_800;

/// Borne minimale autorisée pour `session_ttl_secs` (60 secondes).
pub const MIN_SESSION_TTL_SECS: u64 = 60;

/// Borne maximale autorisée pour `session_ttl_secs` (7 jours).
pub const MAX_SESSION_TTL_SECS: u64 = 604_800;

/// Délai maximal d'inactivité par défaut (1 heure).
pub const DEFAULT_SESSION_IDLE_TIMEOUT_SECS: u64 = 3_600;

/// Borne minimale autorisée pour `session_idle_timeout_secs` (60 secondes).
pub const MIN_SESSION_IDLE_TIMEOUT_SECS: u64 = 60;

/// Plafond par défaut de flux SSE simultanés par session authentifiée.
pub const DEFAULT_MAX_CONCURRENT_SSE_PER_SESSION: usize = 8;

/// Borne maximale autorisée pour `max_concurrent_sse_per_session`.
pub const MAX_CONCURRENT_SSE_PER_SESSION_LIMIT: usize = 64;

/// Plafond global par défaut de flux SSE simultanés sur l'instance.
pub const DEFAULT_MAX_CONCURRENT_SSE_GLOBAL: usize = 64;

/// Borne maximale autorisée pour `max_concurrent_sse_global`.
pub const MAX_CONCURRENT_SSE_GLOBAL_LIMIT: usize = 1_024;

/// Durée de validité par défaut d'un code unique `one_time_code` (5 minutes).
pub const DEFAULT_ONE_TIME_CODE_TTL_SECS: u64 = 300;

/// Plafond de lecture d'un fichier de configuration TOML (`256 KiB`).
pub const MAX_CONFIG_FILE_BYTES: usize = 256 * 1024;

/// Plafond de lecture d'un fichier secret (`64 KiB`).
pub const MAX_SECRET_FILE_BYTES: usize = 64 * 1024;

/// Plafond de lecture d'un certificat ou bundle PEM public (`1 MiB`).
pub const MAX_PUBLIC_PEM_FILE_BYTES: usize = 1024 * 1024;

/// Variable d'environnement prioritaire désignant le fichier contenant le secret client OIDC
/// (compatible montage Kubernetes `Secret` / rotation à chaud ESO `..data`, M189).
pub const ENV_OIDC_CLIENT_SECRET_FILE: &str = "OIDC_CLIENT_SECRET_FILE";

/// Alias compatible Unleash de [`ENV_OIDC_CLIENT_SECRET_FILE`].
pub const ENV_UNLEASH_OIDC_CLIENT_SECRET_FILE: &str = "UNLEASH_OIDC_CLIENT_SECRET_FILE";

/// Variables d'environnement secrètes LLM Cloud strictement interdites en mode Airgap (`ARB-2`, M189).
const AIRGAP_FORBIDDEN_CLOUD_LLM_ENV_NAMES: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "OPENROUTER_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "COHERE_API_KEY",
    "GROQ_API_KEY",
    "TOGETHER_API_KEY",
    "XAI_API_KEY",
    "DEEPSEEK_API_KEY",
    "UNLEASH_DEV_OPENAI_API_KEY",
    "UNLEASH_DEV_ANTHROPIC_API_KEY",
    "UNLEASH_LLM_PROVIDERS_DIR",
    "UNLEASH_LLM_PROVIDERS_FILE",
    "LLM_PROVIDERS_SECRET_DIR",
    "LLM_PROVIDERS_SECRET_FILE",
];

/// Résout le chemin effectif du fichier secret client OIDC (`OIDC_CLIENT_SECRET_FILE` ->
/// `UNLEASH_OIDC_CLIENT_SECRET_FILE` -> valeur TOML `client_secret_file`).
///
/// Échoue en mode fail-closed si une variable d'environnement est définie mais vide/blanche
/// afin d'empêcher tout déclassement silencieux d'un client confidentiel en client public.
///
/// # Errors
/// Retourne [`WebError::SecretFile`] si une variable d'environnement configurée est vide.
pub fn resolve_oidc_client_secret_file_from_lookup<F>(
    configured: Option<&Path>,
    lookup: F,
) -> Result<Option<PathBuf>, WebError>
where
    F: Fn(&str) -> Option<String>,
{
    for (env_name, field) in [
        (ENV_OIDC_CLIENT_SECRET_FILE, "OIDC_CLIENT_SECRET_FILE"),
        (
            ENV_UNLEASH_OIDC_CLIENT_SECRET_FILE,
            "UNLEASH_OIDC_CLIENT_SECRET_FILE",
        ),
    ] {
        if let Some(raw) = lookup(env_name) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(WebError::SecretFile {
                    field,
                    reason: String::from(
                        "variable d'environnement définie mais vide (refus fail-closed)",
                    ),
                });
            }
            return Ok(Some(PathBuf::from(trimmed)));
        }
    }
    Ok(configured.map(Path::to_path_buf))
}

fn origin_host_is_airgap(origin: &NormalizedOrigin) -> bool {
    origin.host.split('.').any(|label| {
        label
            .split(['-', '_'])
            .any(|token| token.eq_ignore_ascii_case("airgap"))
    })
}

/// Garde Airgap `ARB-2` côté `unleash-web` : lorsque le mode Airgap / `local_only` est actif
/// (par variables d'environnement ou origine publique Airgap), interdit toute clé API LLM Cloud
/// ou variable de montage `llm-providers` dans l'environnement.
///
/// # Errors
/// Retourne [`WebError::Config`] en ne citant que le nom de la variable fautive (jamais sa valeur).
pub fn enforce_web_airgap_zero_cloud_llm_env<I, K, V>(
    vars: I,
    force_airgap: bool,
) -> Result<(), WebError>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let collected: Vec<(String, String)> = vars
        .into_iter()
        .map(|(k, v)| (k.as_ref().to_owned(), v.as_ref().to_owned()))
        .collect();
    let mut airgap = force_airgap;
    for (k, v) in &collected {
        let val = v.trim();
        let is_airgap_var = (k == "OVPT_STACK" && val.eq_ignore_ascii_case("airgap"))
            || (matches!(
                k.as_str(),
                "AIFM_ALLOW_EXTERNAL" | "AIFM_EGRESS_CLOUD_ALLOWED"
            ) && matches!(
                val.to_ascii_lowercase().as_str(),
                "false" | "0" | "no" | "off"
            ));
        if is_airgap_var {
            airgap = true;
        }
    }
    if !airgap {
        return Ok(());
    }
    for (name, value) in &collected {
        if value.trim().is_empty() {
            continue;
        }
        let upper = name.trim().to_ascii_uppercase();
        let forbidden = AIRGAP_FORBIDDEN_CLOUD_LLM_ENV_NAMES.contains(&upper.as_str())
            || upper.ends_with("_LLM_API_KEY")
            || upper.starts_with("UNLEASH_LLM_PROVIDERS_");
        if forbidden {
            return Err(WebError::Config(format!(
                "invariant Airgap ARB-2 violé : variable LLM Cloud interdite en mode Airgap ({name})"
            )));
        }
    }
    Ok(())
}

/// Profil d'authentification configuré sur `unleash-web` (`ADR-27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Aucune authentification applicative (loopback local par défaut, ou distant opt-in explicite).
    #[default]
    None,
    /// Code unique à haute entropie (`>= 128 bits`) généré au démarrage.
    OneTimeCode,
    /// Identifiant et mot de passe vérifié par hash Argon2id en temps constant.
    Password,
    /// SSO OIDC Authorization Code + PKCE S256 (ex. Keycloak, mode BFF).
    Oidc,
    /// Identité déléguée par un reverse proxy appartenant à `trusted_proxies`.
    TrustedProxy,
    /// Mode opt-in worker persistant confiné derrière la passerelle signée `ai-guard` (`Mandat 42`).
    PersistentConfinedUi,
}

impl AuthMode {
    /// Retourne la représentation canonique `snake_case` échangée sur `/api/v1/auth/status`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OneTimeCode => "one_time_code",
            Self::Password => "password",
            Self::Oidc => "oidc",
            Self::TrustedProxy => "trusted_proxy",
            Self::PersistentConfinedUi => "persistent_confined_ui",
        }
    }
}

impl fmt::Display for AuthMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AuthMode {
    type Err = WebError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "none" => Ok(Self::None),
            "one_time_code" => Ok(Self::OneTimeCode),
            "password" => Ok(Self::Password),
            "oidc" => Ok(Self::Oidc),
            "trusted_proxy" => Ok(Self::TrustedProxy),
            "persistent_confined_ui" => Ok(Self::PersistentConfinedUi),
            other => Err(WebError::Config(format!(
                "auth_mode inconnu `{other}` (attendu : none, one_time_code, password, oidc, trusted_proxy, persistent_confined_ui)"
            ))),
        }
    }
}

/// Enveloppe racine du fichier TOML (`[web]`), alignée sur `deploy/web/unleash-web.example.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfigFile {
    /// Section `[web]` unique.
    pub web: WebConfig,
}

/// Configuration principale de l'hôte Web distant `unleash-web`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfig {
    /// Adresse d'écoute TCP (défaut : `127.0.0.1:7432`).
    #[serde(default = "default_listen_addr")]
    pub listen_addr: SocketAddr,
    /// Origine publique canonique (`https://hote[:port]`, obligatoire hors loopback).
    #[serde(default)]
    pub public_origin: Option<String>,
    /// Préfixe inverse-proxy optionnel (ex. `/ui-proxy/workspaces/<uuid>`, sans `/` final).
    #[serde(default)]
    pub base_path: Option<String>,
    /// Répertoire des assets compilés `apps/gui-renderer/dist`.
    #[serde(default)]
    pub dist_dir: Option<PathBuf>,
    /// Profil d'authentification actif (défaut : `none`).
    #[serde(default)]
    pub auth_mode: AuthMode,
    /// Opt-in explicite requis si `auth_mode = "none"` hors loopback.
    #[serde(default)]
    pub allow_unauthenticated_remote: bool,
    /// Opt-in explicite autorisant HTTP clair hors loopback (désactivé par défaut).
    #[serde(default)]
    pub allow_insecure_http_remote: bool,
    /// Opt-in explicite activant `/api/v1/secrets/import-write-only` (HTTPS + `oidc`/`password` uniquement).
    #[serde(default)]
    pub allow_web_secret_write_only: bool,
    /// Plages CIDR des reverse proxies approuvés (`X-Forwarded-*`).
    #[serde(default = "default_trusted_proxies")]
    pub trusted_proxies: Vec<IpNet>,
    /// Durée de vie maximale absolue d'une session authentifiée (`60..=604800`, défaut `28800`).
    #[serde(default = "default_session_ttl_secs")]
    pub session_ttl_secs: u64,
    /// Délai maximal d'inactivité d'une session (`60..=session_ttl_secs`, défaut `3600`).
    #[serde(default = "default_session_idle_timeout_secs")]
    pub session_idle_timeout_secs: u64,
    /// Chemin optionnel vers une clé partagée HMAC-SHA256 hexadécimale (`>= 32` octets, mode `0400`/`0600`)
    /// activant les cookies de session signés multi-Pod (`HA-Active`, `replicas >= 2`).
    /// Lorsque omis (`None`), les sessions restent purement opaques en mémoire locale.
    #[serde(default)]
    pub session_signing_key_file: Option<PathBuf>,
    /// Chemin optionnel d'un registre partagé (`0600`, atomique) des identifiants `session_id`
    /// révoqués entre réplicas `unleash-web` (`HYP-UNL-037`). Exige `session_signing_key_file`.
    #[serde(default)]
    pub session_revocation_file: Option<PathBuf>,
    /// Plafond de flux SSE simultanés par session (`1..=64`, défaut `8`).
    #[serde(default = "default_max_concurrent_sse_per_session")]
    pub max_concurrent_sse_per_session: usize,
    /// Plafond global de flux SSE simultanés (`1..=1024`, défaut `64`).
    #[serde(default = "default_max_concurrent_sse_global")]
    pub max_concurrent_sse_global: usize,
    /// Configuration TLS native optionnelle (`rustls`).
    #[serde(default)]
    pub tls: Option<WebTlsConfig>,
    /// Sous-sections d'authentification (`[web.auth.*]`).
    #[serde(default)]
    pub auth: WebAuthConfig,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            listen_addr: default_listen_addr(),
            public_origin: None,
            base_path: None,
            dist_dir: None,
            auth_mode: AuthMode::None,
            allow_unauthenticated_remote: false,
            allow_insecure_http_remote: false,
            allow_web_secret_write_only: false,
            trusted_proxies: default_trusted_proxies(),
            session_ttl_secs: default_session_ttl_secs(),
            session_idle_timeout_secs: default_session_idle_timeout_secs(),
            session_signing_key_file: None,
            session_revocation_file: None,
            max_concurrent_sse_per_session: default_max_concurrent_sse_per_session(),
            max_concurrent_sse_global: default_max_concurrent_sse_global(),
            tls: None,
            auth: WebAuthConfig::default(),
        }
    }
}

/// Configuration TLS native (`[web.tls]`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebTlsConfig {
    /// Chemin du certificat feuille + chaîne PEM.
    pub cert_file: PathBuf,
    /// Chemin de la clé privée PEM (permissions restrictives `0600`/`0400`/`0440`).
    pub key_file: PathBuf,
}

impl fmt::Debug for WebTlsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebTlsConfig")
            .field("cert_file", &self.cert_file)
            .field("key_file", &"<REDACTED_PATH>")
            .finish()
    }
}

/// Sous-sections d'authentification (`[web.auth]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebAuthConfig {
    /// Profil OIDC / SSO Keycloak (`[web.auth.oidc]`).
    #[serde(default)]
    pub oidc: Option<OidcAuthConfig>,
    /// Profil mot de passe Argon2id (`[web.auth.password]`).
    #[serde(default)]
    pub password: Option<PasswordAuthConfig>,
    /// Profil code unique (`[web.auth.one_time_code]`).
    #[serde(default)]
    pub one_time_code: Option<OneTimeCodeConfig>,
    /// Profil reverse proxy authentifiant (`[web.auth.trusted_proxy]`).
    #[serde(default)]
    pub trusted_proxy: Option<TrustedProxyConfig>,
    /// Profil worker persistant confiné `ai-guard` (`[web.auth.persistent_confined_ui]`).
    #[serde(default)]
    pub persistent_confined_ui: Option<PersistentConfinedUiConfig>,
}

/// Configuration du profil OIDC (`[web.auth.oidc]`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcAuthConfig {
    /// URL exacte de l'issuer OIDC (`https://...`).
    pub issuer_url: String,
    /// Identifiant du client OIDC (`client_id`).
    pub client_id: String,
    /// Chemin optionnel vers le secret client (permissions restrictives ; omis si client public PKCE).
    #[serde(default)]
    pub client_secret_file: Option<PathBuf>,
    /// Bundle PEM optionnel d'AC publique pour PKI interne.
    #[serde(default)]
    pub ca_cert_file: Option<PathBuf>,
    /// Scopes OIDC demandés (défaut : `["openid", "profile", "email"]`).
    #[serde(default = "default_oidc_scopes")]
    pub scopes: Vec<String>,
    /// Liste blanche obligatoire de rôles/groupes autorisés (liste vide refusée au démarrage, fail-closed).
    #[serde(default)]
    pub allowed_roles: Vec<String>,
    /// Rôles OIDC explicitement cantonnés à la lecture seule (en plus des rôles viewer standards, `CDX-UNL-008`).
    #[serde(default)]
    pub read_only_roles: Vec<String>,
    /// Liste blanche optionnelle de sujets (`sub` ou `email` vérifié, fail-closed si non vide).
    #[serde(default)]
    pub allowed_subjects: Vec<String>,
    /// Chemins de claims OIDC inspectés dans l'ordre pour résoudre les workspaces autorisés
    /// (défaut : `["groups", "affectation"]`, `ovpt.workspaces.v1`, Mandat 55).
    #[serde(default = "default_oidc_workspace_claim_paths")]
    pub workspace_claim_paths: Vec<String>,
    /// Délimiteur optionnel si un claim workspace est une chaîne concaténée (ex. `","` ou `";"`).
    #[serde(default)]
    pub workspace_value_delimiter: Option<String>,
    /// Préfixe optionnel filtrant les valeurs de workspace (ex. `"ws-"` ou `"/workspaces/"`).
    #[serde(default)]
    pub workspace_prefix_filter: Option<String>,
    /// Motifs d'exclusion (préfixes ou valeurs exactes, ex. `"offline_access"`).
    #[serde(default)]
    pub workspace_deny_patterns: Vec<String>,
    /// Liste blanche optionnelle de slugs de workspaces autorisés.
    #[serde(default)]
    pub workspace_allow_patterns: Vec<String>,
}

impl Default for OidcAuthConfig {
    fn default() -> Self {
        Self {
            issuer_url: String::new(),
            client_id: String::new(),
            client_secret_file: None,
            ca_cert_file: None,
            scopes: default_oidc_scopes(),
            allowed_roles: Vec::new(),
            read_only_roles: Vec::new(),
            allowed_subjects: Vec::new(),
            workspace_claim_paths: default_oidc_workspace_claim_paths(),
            workspace_value_delimiter: None,
            workspace_prefix_filter: None,
            workspace_deny_patterns: Vec::new(),
            workspace_allow_patterns: Vec::new(),
        }
    }
}

impl fmt::Debug for OidcAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcAuthConfig")
            .field("issuer_url", &self.issuer_url)
            .field("client_id", &self.client_id)
            .field(
                "client_secret_file",
                &self.client_secret_file.as_ref().map(|_| "<REDACTED_PATH>"),
            )
            .field("ca_cert_file", &self.ca_cert_file)
            .field("scopes", &self.scopes)
            .field("allowed_roles", &self.allowed_roles)
            .field("read_only_roles", &self.read_only_roles)
            .field("allowed_subjects", &self.allowed_subjects)
            .field("workspace_claim_paths", &self.workspace_claim_paths)
            .field("workspace_value_delimiter", &self.workspace_value_delimiter)
            .field("workspace_prefix_filter", &self.workspace_prefix_filter)
            .field("workspace_deny_patterns", &self.workspace_deny_patterns)
            .field("workspace_allow_patterns", &self.workspace_allow_patterns)
            .finish()
    }
}

/// Configuration du profil mot de passe Argon2id (`[web.auth.password]`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordAuthConfig {
    /// Nom d'utilisateur attendu (jamais de mot de passe en clair dans la configuration).
    pub username: String,
    /// Fichier confiné contenant exclusivement la chaîne PHC Argon2id (`$argon2id$...`).
    pub password_hash_file: PathBuf,
}

impl fmt::Debug for PasswordAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordAuthConfig")
            .field("username", &self.username)
            .field("password_hash_file", &"<REDACTED_PATH>")
            .finish()
    }
}

/// Configuration du profil code unique (`[web.auth.one_time_code]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OneTimeCodeConfig {
    /// Durée de validité du code unique en secondes (défaut : `300`).
    #[serde(default = "default_one_time_code_ttl_secs")]
    pub code_ttl_secs: u64,
    /// Invalide immédiatement le code après un premier échange réussi (défaut : `true`).
    #[serde(default = "default_true")]
    pub single_use: bool,
    /// Fichier optionnel écrit en mode `0600` pour transmettre le code unique hors logs.
    #[serde(default)]
    pub output_file: Option<PathBuf>,
}

impl Default for OneTimeCodeConfig {
    fn default() -> Self {
        Self {
            code_ttl_secs: default_one_time_code_ttl_secs(),
            single_use: true,
            output_file: None,
        }
    }
}

/// Configuration du profil reverse proxy authentifiant (`[web.auth.trusted_proxy]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedProxyConfig {
    /// En-tête HTTP portant l'utilisateur authentifié par le frontal (défaut : `X-Forwarded-User`).
    #[serde(default = "default_user_header")]
    pub user_header: String,
    /// En-tête HTTP optionnel portant la liste des groupes (défaut : `X-Forwarded-Groups`).
    #[serde(default = "default_groups_header")]
    pub groups_header: Option<String>,
    /// Groupe obligatoire si configuré (fail-closed).
    #[serde(default)]
    pub required_group: Option<String>,
}

impl Default for TrustedProxyConfig {
    fn default() -> Self {
        Self {
            user_header: default_user_header(),
            groups_header: default_groups_header(),
            required_group: None,
        }
    }
}

/// Durée maximale par défaut de dérive d'horloge acceptée pour `x-aiguard-auth-ts` (5 minutes).
pub const DEFAULT_AIGUARD_PROXY_MAX_CLOCK_SKEW_SECS: u64 = 300;

/// Configuration du profil `persistent_confined_ui` (`Mandat 42` / `aifm.persistent-workspace.v1`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentConfinedUiConfig {
    /// Identifiant UUID du workspace persistant épinglé au démarrage (`AIGUARD_WORKSPACE_ID`).
    pub workspace_id: Uuid,
    /// Identifiant UUID du tenant épinglé au démarrage (`AIGUARD_TENANT_ID`).
    pub tenant_id: Uuid,
    /// Identifiant principal du propriétaire exclusif autorisé (`AIGUARD_OWNER_PRINCIPAL_ID`).
    pub owner_principal_id: String,
    /// Fichier secret confiné (`0400`/`0600`) contenant la clé HMAC-SHA256 hexadécimale (`AIGUARD_PROXY_AUTH_KEY_FILE`).
    pub proxy_auth_key_file: PathBuf,
    /// Libellé humain optionnel du workspace affiché dans le bandeau UI.
    #[serde(default)]
    pub workspace_label: Option<String>,
    /// URL de retour strictement `https://` vers Hector / AIFM (`UNLEASH_RETURN_URL`).
    #[serde(default)]
    pub return_url: Option<String>,
    /// Profil modèle Relais LLM AIFM C14 actif (`UNLEASH_MODEL_PROFILE`).
    #[serde(default)]
    pub model_profile_id: Option<String>,
    /// Indique que le relais LLM AIFM C14 Zero-Secret est configuré (`UNLEASH_C14_RELAY_URL`).
    #[serde(default = "default_true")]
    pub c14_relay_configured: bool,
    /// Indique si la saisie de clés API locales est autorisée (toujours `false` par défaut en mode confiné).
    #[serde(default)]
    pub allow_local_api_keys: bool,
    /// Fenêtre maximale d'écart d'horloge acceptée sur `x-aiguard-auth-ts` (`5..=3600`, défaut `300`).
    #[serde(default = "default_aiguard_proxy_max_clock_skew_secs")]
    pub max_clock_skew_secs: u64,
    /// Identifiant UUID optionnel du workspace métier/données épinglé au démarrage
    /// (`AIGUARD_DATA_WORKSPACE_ID` / `AIFM_DATA_WORKSPACE_ID`, `ovpt.workspaces.v1`, Mandat 55).
    /// Distinct de `workspace_id` (`AIGUARD_WORKSPACE_ID`, identifiant de l'Atelier persistant).
    #[serde(default)]
    pub data_workspace_id: Option<Uuid>,
    /// Slug canonique ASCII optionnel du workspace métier/données (`ws-rh`, etc.).
    #[serde(default)]
    pub data_workspace_slug: Option<String>,
    /// Libellé humain lisible du workspace métier/données affiché dans l'UI (jamais un UUID brut).
    #[serde(default)]
    pub data_workspace_label: Option<String>,
    /// Indique si la lecture seule du workspace commun `public` est autorisée par la politique C12.
    #[serde(default)]
    pub allow_public_workspace_read: bool,
}

impl fmt::Debug for PersistentConfinedUiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersistentConfinedUiConfig")
            .field("workspace_id", &self.workspace_id)
            .field("tenant_id", &self.tenant_id)
            .field("owner_principal_id", &self.owner_principal_id)
            .field("proxy_auth_key_file", &"<REDACTED_PATH>")
            .field("workspace_label", &self.workspace_label)
            .field("return_url", &self.return_url)
            .field("model_profile_id", &self.model_profile_id)
            .field("c14_relay_configured", &self.c14_relay_configured)
            .field("allow_local_api_keys", &self.allow_local_api_keys)
            .field("max_clock_skew_secs", &self.max_clock_skew_secs)
            .field("data_workspace_id", &self.data_workspace_id)
            .field("data_workspace_slug", &self.data_workspace_slug)
            .field("data_workspace_label", &self.data_workspace_label)
            .field(
                "allow_public_workspace_read",
                &self.allow_public_workspace_read,
            )
            .finish()
    }
}

/// Origine HTTP/HTTPS normalisée et validée (sans userinfo, chemin, query ni fragment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedOrigin {
    /// Schéma (`"https"` ou `"http"`).
    pub scheme: String,
    /// Hôte en minuscules (IPv6 entre crochets tels que retournés par `url::Url::host_str`).
    pub host: String,
    /// Port effectif (`443` pour `https`, `80` pour `http`, ou port explicite).
    pub port: u16,
    /// Représentation canonique `<scheme>://<host>[:<port_non_defaut>]`.
    pub serialized: String,
}

impl NormalizedOrigin {
    /// Parse et valide une origine stricte (`scheme://host[:port]` sans chemin/query/fragment/userinfo).
    ///
    /// # Errors
    /// Retourne [`WebError::Config`] si l'origine est malformée ou enfreint la politique schéma.
    pub fn parse(raw: &str, allow_http: bool) -> Result<Self, WebError> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.ends_with('/')
            || trimmed.chars().any(char::is_control)
            || trimmed.contains(['?', '#'])
        {
            return Err(WebError::Config(format!(
                "public_origin invalide `{trimmed}` (attendu scheme://hote[:port] sans slash final, chemin, query ni fragment)"
            )));
        }
        let parsed = Url::parse(trimmed).map_err(|err| {
            WebError::Config(format!("public_origin invalide `{trimmed}` : {err}"))
        })?;
        let scheme = parsed.scheme();
        if scheme != "https" && !(allow_http && scheme == "http") {
            return Err(WebError::Config(format!(
                "public_origin `{trimmed}` doit utiliser https://"
            )));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(WebError::Config(String::from(
                "public_origin ne doit jamais contenir d'identifiants (userinfo)",
            )));
        }
        if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(WebError::Config(format!(
                "public_origin `{trimmed}` ne doit contenir ni chemin, ni query, ni fragment"
            )));
        }
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| WebError::Config(format!("public_origin `{trimmed}` sans hôte valide")))?
            .to_ascii_lowercase();
        let port = parsed.port_or_known_default().ok_or_else(|| {
            WebError::Config(format!("public_origin `{trimmed}` sans port résoluble"))
        })?;
        let default_port = if scheme == "https" { 443 } else { 80 };
        let serialized = if port == default_port {
            format!("{scheme}://{host}")
        } else {
            format!("{scheme}://{host}:{port}")
        };
        Ok(Self {
            scheme: scheme.to_owned(),
            host,
            port,
            serialized,
        })
    }

    /// Indique si l'origine utilise le schéma `https`.
    #[must_use]
    pub fn is_https(&self) -> bool {
        self.scheme == "https"
    }

    /// Vérifie si une valeur d'en-tête HTTP `Host` correspond exactement à cette origine.
    #[must_use]
    pub fn matches_host_header(&self, host_header: &str) -> bool {
        let trimmed = host_header.trim();
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        let with_port = format!("{}:{}", self.host, self.port);
        if trimmed.eq_ignore_ascii_case(&with_port) {
            return true;
        }
        self.port == default_port && trimmed.eq_ignore_ascii_case(&self.host)
    }
}

/// Secrets et matériels validés et chargés en mémoire protégée au démarrage.
pub struct ValidatedConfig {
    /// Configuration validée.
    pub config: WebConfig,
    /// Origine publique normalisée lorsqu'elle est fournie.
    pub public_origin: Option<NormalizedOrigin>,
    /// Préfixe de chemin inverse-proxy normalisé (ex. `/ui-proxy/workspaces/<uuid>`, sans `/` final).
    pub base_path: Option<String>,
    /// Répertoire d'assets statiques résolu (si existant ou configuré explicitement).
    pub dist_dir: Option<PathBuf>,
    /// Indique si le serveur est exposé hors loopback ou configuré avec une origine publique distante.
    pub remote_mode: bool,
    /// Indique si HTTPS est obligatoire pour les requêtes API et cookies de session.
    pub https_required: bool,
    /// Matériel TLS chargé si `[web.tls]` est configuré.
    pub tls_material: Option<LoadedTlsMaterial>,
    /// Hash Argon2id chargé et validé si `auth_mode == AuthMode::Password`.
    pub password_hash: Option<Zeroizing<String>>,
    /// Secret client OIDC chargé si `auth_mode == AuthMode::Oidc` et `client_secret_file` renseigné.
    pub oidc_client_secret: Option<Zeroizing<String>>,
    /// Bundle CA PEM OIDC chargé si `auth_mode == AuthMode::Oidc` et `ca_cert_file` renseigné.
    pub oidc_ca_pem: Option<Vec<u8>>,
    /// Clé HMAC-SHA256 `ai-guard` décodée (`>= 32` octets) si `auth_mode == AuthMode::PersistentConfinedUi`.
    pub aiguard_proxy_hmac_key: Option<Zeroizing<Vec<u8>>>,
    /// Clé partagée HMAC-SHA256 multi-Pod (`>= 32` octets) si `session_signing_key_file` est configuré.
    pub session_signing_key: Option<Zeroizing<Vec<u8>>>,
}

impl fmt::Debug for ValidatedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedConfig")
            .field("config", &self.config)
            .field("public_origin", &self.public_origin)
            .field("base_path", &self.base_path)
            .field("dist_dir", &self.dist_dir)
            .field("remote_mode", &self.remote_mode)
            .field("https_required", &self.https_required)
            .field("tls_configured", &self.tls_material.is_some())
            .field(
                "password_hash",
                &self.password_hash.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "oidc_client_secret",
                &self.oidc_client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("oidc_ca_configured", &self.oidc_ca_pem.is_some())
            .field(
                "aiguard_proxy_hmac_key",
                &self.aiguard_proxy_hmac_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "session_signing_key",
                &self.session_signing_key.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Certificat et clé privée TLS chargés en mémoire protégée.
pub struct LoadedTlsMaterial {
    /// Chaîne de certificats PEM.
    pub cert_pem: Vec<u8>,
    /// Clé privée PEM dans un tampon zéroïsé.
    pub key_pem: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for LoadedTlsMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedTlsMaterial")
            .field("cert_pem_len", &self.cert_pem.len())
            .field("key_pem", &"[REDACTED]")
            .finish()
    }
}

impl WebConfig {
    /// Charge et désérialise strictement un fichier TOML `[web]` (refuse `.claude/` et tout champ inconnu).
    ///
    /// # Errors
    /// Retourne [`WebError::Platform`] ou [`WebError::Config`] si le fichier est interdit, trop
    /// volumineux, illisible ou non conforme au schéma fermé `[web]`.
    pub fn load_from_file(path: &Path) -> Result<Self, WebError> {
        assert_not_under_claude(path)?;
        let raw = read_bounded_public_bytes(path, MAX_CONFIG_FILE_BYTES, "config")?;
        let text = String::from_utf8(raw).map_err(|_| {
            WebError::Config(String::from(
                "le fichier de configuration TOML n'est pas en UTF-8 valide",
            ))
        })?;
        let parsed: WebConfigFile = toml::from_str(&text)
            .map_err(|err| WebError::Config(format!("TOML [web] invalide : {err}")))?;
        Ok(parsed.web)
    }

    /// Valide la configuration en mode fail-closed et charge en mémoire protégée les matériels requis.
    ///
    /// Applique les surcharges d'environnement sécurisées (`OIDC_CLIENT_SECRET_FILE` /
    /// `UNLEASH_OIDC_CLIENT_SECRET_FILE`) ainsi que le garde Airgap `ARB-2`.
    ///
    /// # Errors
    /// Retourne [`WebError`] dès qu'une règle de sécurité, borne ou permission échoue.
    pub fn validate(self) -> Result<ValidatedConfig, WebError> {
        let env_pairs: Vec<(String, String)> = std::env::vars().collect();
        self.validate_with_env_vars(&env_pairs)
    }

    /// Variante testable de [`Self::validate`] avec environnement injecté sans muter le processus.
    ///
    /// # Errors
    /// Retourne [`WebError`] dès qu'une règle de sécurité, borne, permission ou garde Airgap échoue.
    #[expect(
        clippy::too_many_lines,
        reason = "Validation séquentielle fail-closed complète de WebConfig (ADR-27 + Mandat 42 + M189)"
    )]
    pub fn validate_with_env_vars(
        mut self,
        env_vars: &[(String, String)],
    ) -> Result<ValidatedConfig, WebError> {
        if self.auth_mode == AuthMode::Oidc
            && let Some(ref mut oidc) = self.auth.oidc
        {
            let resolved = resolve_oidc_client_secret_file_from_lookup(
                oidc.client_secret_file.as_deref(),
                |key| {
                    env_vars
                        .iter()
                        .rev()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| v.clone())
                },
            )?;
            oidc.client_secret_file = resolved;
        }
        self.validate_no_claude_paths()?;
        self.validate_numeric_bounds()?;

        let is_loopback_bind = self.listen_addr.ip().is_loopback();
        let is_persistent_confined = self.auth_mode == AuthMode::PersistentConfinedUi;

        // 0. Validation du préfixe de chemin optionnel (`UNLEASH_WEB_BASE_PATH`).
        let base_path = match &self.base_path {
            Some(raw) => Some(validate_web_base_path(raw)?),
            None => None,
        };

        // 1. Validation de `public_origin` (obligatoire hors loopback sauf en mode
        //    `persistent_confined_ui` derrière la passerelle interne signée `ai-guard`).
        let public_origin = if let Some(raw) = &self.public_origin {
            let parsed = NormalizedOrigin::parse(raw, true)?;
            if !parsed.is_https()
                && (!is_loopback_bind || !is_loopback_host(&parsed.host))
                && !self.allow_insecure_http_remote
            {
                return Err(WebError::Config(format!(
                    "public_origin `{}` doit utiliser https:// pour une exposition distante (sauf allow_insecure_http_remote = true)",
                    parsed.serialized
                )));
            }
            Some(parsed)
        } else {
            if !is_loopback_bind && !is_persistent_confined {
                return Err(WebError::Config(String::from(
                    "public_origin (https://...) est obligatoire lors d'une exposition hors loopback",
                )));
            }
            None
        };

        let remote_mode = is_persistent_confined
            || !is_loopback_bind
            || public_origin
                .as_ref()
                .is_some_and(|o| !is_loopback_host(&o.host));

        // 2. Garde Airgap ARB-2 : zéro clé API LLM Cloud si Airgap actif par environnement ou origine.
        let airgap_origin = public_origin.as_ref().is_some_and(origin_host_is_airgap);
        enforce_web_airgap_zero_cloud_llm_env(
            env_vars.iter().map(|(k, v)| (k.as_str(), v.as_str())),
            airgap_origin,
        )?;

        // 2bis. Politique `auth_mode == None` en mode distant (écoute non loopback ou `public_origin` distant).
        if remote_mode && self.auth_mode == AuthMode::None && !self.allow_unauthenticated_remote {
            return Err(WebError::Config(String::from(
                "auth_mode = \"none\" est refusé en mode distant sans allow_unauthenticated_remote = true",
            )));
        }

        // 3. Transport HTTPS requis en mode distant sauf opt-in explicite ou liaison interne
        //    confinée `persistent_confined_ui` (TLS externe terminé par `ai-guard`, auth HMAC).
        let has_https_transport = self.tls.is_some() || !self.trusted_proxies.is_empty();
        if remote_mode
            && !is_persistent_confined
            && !has_https_transport
            && !self.allow_insecure_http_remote
        {
            return Err(WebError::Config(String::from(
                "exposition distante refusée sans [web.tls] ni trusted_proxies configurés (HTTPS obligatoire)",
            )));
        }

        let https_required = if is_persistent_confined {
            self.tls.is_some()
        } else {
            (remote_mode && !self.allow_insecure_http_remote)
                || self.tls.is_some()
                || public_origin
                    .as_ref()
                    .is_some_and(|o| o.is_https() && !self.allow_insecure_http_remote)
        };

        // 4. Politique `allow_web_secret_write_only` (HTTPS + auth forte OIDC ou Password uniquement).
        if self.allow_web_secret_write_only {
            if !matches!(self.auth_mode, AuthMode::Oidc | AuthMode::Password) {
                return Err(WebError::Config(String::from(
                    "allow_web_secret_write_only = true exige une authentification forte (oidc ou password)",
                )));
            }
            let https_guaranteed = !self.allow_insecure_http_remote
                && (self.tls.is_some()
                    || (!self.trusted_proxies.is_empty()
                        && public_origin
                            .as_ref()
                            .is_some_and(NormalizedOrigin::is_https)));
            if !https_guaranteed {
                return Err(WebError::Config(String::from(
                    "allow_web_secret_write_only = true exige HTTPS obligatoire ([web.tls] ou public_origin https:// derrière trusted_proxies, sans allow_insecure_http_remote)",
                )));
            }
        }

        // 5. Validation et chargement du matériel TLS natif si configuré.
        let tls_material = if let Some(ref tls) = self.tls {
            let cert_pem = read_bounded_public_bytes(
                &tls.cert_file,
                MAX_PUBLIC_PEM_FILE_BYTES,
                "tls.cert_file",
            )?;
            let key_pem =
                read_confined_secret_bytes(&tls.key_file, "tls.key_file", MAX_SECRET_FILE_BYTES)?;
            Some(LoadedTlsMaterial { cert_pem, key_pem })
        } else {
            None
        };

        // 6. Validation du mode d'authentification actif et lecture des secrets requis.
        let auth_secrets = self.validate_active_auth()?;

        // 6b. Lecture optionnelle de la clé de signature de session multi-Pod (`HA-Active`).
        let session_signing_key = if let Some(ref key_path) = self.session_signing_key_file {
            let raw_hex = read_confined_secret_string(key_path, "web.session_signing_key_file")?;
            let decoded = hex::decode(raw_hex.trim()).map_err(|_| WebError::SecretFile {
                field: "web.session_signing_key_file",
                reason: String::from("clé HMAC hexadécimale invalide"),
            })?;
            if decoded.len() < 32 {
                return Err(WebError::SecretFile {
                    field: "web.session_signing_key_file",
                    reason: String::from("clé HMAC trop courte (attendu >= 32 octets / 64 hex)"),
                });
            }
            Some(Zeroizing::new(decoded))
        } else {
            None
        };
        if self.session_revocation_file.is_some() && session_signing_key.is_none() {
            return Err(WebError::Config(String::from(
                "web.session_revocation_file exige web.session_signing_key_file",
            )));
        }

        // 7. Résolution de `dist_dir` (défaut `./apps/gui-renderer/dist` si présent).
        let dist_dir = if let Some(path) = &self.dist_dir {
            Some(path.clone())
        } else {
            let candidate = PathBuf::from("apps/gui-renderer/dist");
            candidate.is_dir().then_some(candidate)
        };

        Ok(ValidatedConfig {
            config: self,
            public_origin,
            base_path,
            dist_dir,
            remote_mode,
            https_required,
            tls_material,
            password_hash: auth_secrets.password_hash,
            oidc_client_secret: auth_secrets.oidc_client_secret,
            oidc_ca_pem: auth_secrets.oidc_ca_pem,
            aiguard_proxy_hmac_key: auth_secrets.aiguard_proxy_hmac_key,
            session_signing_key,
        })
    }

    fn validate_no_claude_paths(&self) -> Result<(), WebError> {
        if let Some(ref p) = self.dist_dir {
            assert_not_under_claude(p)?;
        }
        if let Some(ref p) = self.session_signing_key_file {
            assert_not_under_claude(p)?;
        }
        if let Some(ref p) = self.session_revocation_file {
            assert_not_under_claude(p)?;
        }
        if let Some(ref tls) = self.tls {
            assert_not_under_claude(&tls.cert_file)?;
            assert_not_under_claude(&tls.key_file)?;
        }
        if let Some(ref pw) = self.auth.password {
            assert_not_under_claude(&pw.password_hash_file)?;
        }
        if let Some(ref oidc) = self.auth.oidc {
            if let Some(ref secret) = oidc.client_secret_file {
                assert_not_under_claude(secret)?;
            }
            if let Some(ref ca) = oidc.ca_cert_file {
                assert_not_under_claude(ca)?;
            }
        }
        if let Some(ref otp) = self.auth.one_time_code
            && let Some(ref out) = otp.output_file
        {
            assert_not_under_claude(out)?;
        }
        if let Some(ref pc) = self.auth.persistent_confined_ui {
            assert_not_under_claude(&pc.proxy_auth_key_file)?;
        }
        Ok(())
    }

    fn validate_numeric_bounds(&self) -> Result<(), WebError> {
        if !(MIN_SESSION_TTL_SECS..=MAX_SESSION_TTL_SECS).contains(&self.session_ttl_secs) {
            return Err(WebError::Config(format!(
                "session_ttl_secs={} hors bornes ({MIN_SESSION_TTL_SECS}..={MAX_SESSION_TTL_SECS})",
                self.session_ttl_secs
            )));
        }
        if !(MIN_SESSION_IDLE_TIMEOUT_SECS..=self.session_ttl_secs)
            .contains(&self.session_idle_timeout_secs)
        {
            return Err(WebError::Config(format!(
                "session_idle_timeout_secs={} hors bornes ({MIN_SESSION_IDLE_TIMEOUT_SECS}..={})",
                self.session_idle_timeout_secs, self.session_ttl_secs
            )));
        }
        if !(1..=MAX_CONCURRENT_SSE_PER_SESSION_LIMIT)
            .contains(&self.max_concurrent_sse_per_session)
        {
            return Err(WebError::Config(format!(
                "max_concurrent_sse_per_session={} hors bornes (1..={MAX_CONCURRENT_SSE_PER_SESSION_LIMIT})",
                self.max_concurrent_sse_per_session
            )));
        }
        if !(1..=MAX_CONCURRENT_SSE_GLOBAL_LIMIT).contains(&self.max_concurrent_sse_global) {
            return Err(WebError::Config(format!(
                "max_concurrent_sse_global={} hors bornes (1..={MAX_CONCURRENT_SSE_GLOBAL_LIMIT})",
                self.max_concurrent_sse_global
            )));
        }
        Ok(())
    }

    fn validate_active_auth(&self) -> Result<LoadedAuthSecrets, WebError> {
        match self.auth_mode {
            AuthMode::None => Ok(LoadedAuthSecrets::default()),
            AuthMode::OneTimeCode => {
                if let Some(ref otp) = self.auth.one_time_code
                    && !(1..=86_400).contains(&otp.code_ttl_secs)
                {
                    return Err(WebError::Config(format!(
                        "one_time_code.code_ttl_secs={} hors bornes (1..=86400)",
                        otp.code_ttl_secs
                    )));
                }
                Ok(LoadedAuthSecrets::default())
            }
            AuthMode::Password => {
                let pw = self.auth.password.as_ref().ok_or_else(|| {
                    WebError::Config(String::from(
                        "auth_mode = \"password\" requiert la section [web.auth.password]",
                    ))
                })?;
                if pw.username.trim().is_empty()
                    || pw.username.trim() != pw.username
                    || pw.username.len() > 128
                    || pw
                        .username
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                {
                    return Err(WebError::Config(String::from(
                        "auth.password.username invalide (non vide, <= 128 octets, sans contrôle ni espace)",
                    )));
                }
                let hash = read_confined_secret_string(
                    &pw.password_hash_file,
                    "auth.password.password_hash_file",
                )?;
                validate_argon2id_phc(&hash)?;
                Ok(LoadedAuthSecrets {
                    password_hash: Some(hash),
                    ..LoadedAuthSecrets::default()
                })
            }
            AuthMode::Oidc => self.validate_oidc_auth(),
            AuthMode::TrustedProxy => self.validate_trusted_proxy_auth(),
            AuthMode::PersistentConfinedUi => self.validate_persistent_confined_ui_auth(),
        }
    }

    fn validate_oidc_auth(&self) -> Result<LoadedAuthSecrets, WebError> {
        let oidc = self.auth.oidc.as_ref().ok_or_else(|| {
            WebError::Config(String::from(
                "auth_mode = \"oidc\" requiert la section [web.auth.oidc]",
            ))
        })?;
        validate_oidc_issuer_url(&oidc.issuer_url)?;
        if oidc.client_id.trim().is_empty()
            || oidc.client_id.len() > 256
            || oidc.client_id.chars().any(char::is_control)
        {
            return Err(WebError::Config(String::from(
                "auth.oidc.client_id invalide",
            )));
        }
        if !oidc.scopes.iter().any(|s| s == "openid") {
            return Err(WebError::Config(String::from(
                "auth.oidc.scopes doit contenir \"openid\"",
            )));
        }
        if oidc.allowed_roles.is_empty() || oidc.allowed_roles.iter().any(|r| r.trim().is_empty()) {
            return Err(WebError::Config(String::from(
                "auth.oidc.allowed_roles doit lister au moins un rôle non vide autorisé (une liste vide admettrait tout le realm)",
            )));
        }
        let secret = match &oidc.client_secret_file {
            Some(path) => Some(read_confined_secret_string(
                path,
                "auth.oidc.client_secret_file",
            )?),
            None => None,
        };
        let ca_pem = match &oidc.ca_cert_file {
            Some(path) => Some(read_bounded_public_bytes(
                path,
                MAX_PUBLIC_PEM_FILE_BYTES,
                "auth.oidc.ca_cert_file",
            )?),
            None => None,
        };
        Ok(LoadedAuthSecrets {
            oidc_client_secret: secret,
            oidc_ca_pem: ca_pem,
            ..LoadedAuthSecrets::default()
        })
    }

    fn validate_trusted_proxy_auth(&self) -> Result<LoadedAuthSecrets, WebError> {
        if self.trusted_proxies.is_empty() {
            return Err(WebError::Config(String::from(
                "auth_mode = \"trusted_proxy\" requiert au moins un CIDR dans trusted_proxies",
            )));
        }
        let tp = self.auth.trusted_proxy.clone().unwrap_or_default();
        HeaderName::from_bytes(tp.user_header.as_bytes()).map_err(|_| {
            WebError::Config(format!(
                "auth.trusted_proxy.user_header invalide `{}`",
                tp.user_header
            ))
        })?;
        if let Some(ref groups_hdr) = tp.groups_header {
            HeaderName::from_bytes(groups_hdr.as_bytes()).map_err(|_| {
                WebError::Config(format!(
                    "auth.trusted_proxy.groups_header invalide `{groups_hdr}`"
                ))
            })?;
        }
        Ok(LoadedAuthSecrets::default())
    }

    fn validate_persistent_confined_ui_auth(&self) -> Result<LoadedAuthSecrets, WebError> {
        let pc = self.auth.persistent_confined_ui.as_ref().ok_or_else(|| {
            WebError::Config(String::from(
                "auth_mode = \"persistent_confined_ui\" requiert la section [web.auth.persistent_confined_ui]",
            ))
        })?;
        if pc.workspace_id.is_nil() {
            return Err(WebError::Config(String::from(
                "auth.persistent_confined_ui.workspace_id ne doit pas être nul",
            )));
        }
        if pc.tenant_id.is_nil() {
            return Err(WebError::Config(String::from(
                "auth.persistent_confined_ui.tenant_id ne doit pas être nul",
            )));
        }
        let owner = pc.owner_principal_id.trim();
        if owner.is_empty()
            || owner != pc.owner_principal_id
            || owner.len() > 128
            || owner.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(WebError::Config(String::from(
                "auth.persistent_confined_ui.owner_principal_id invalide",
            )));
        }
        if !(5..=3_600).contains(&pc.max_clock_skew_secs) {
            return Err(WebError::Config(format!(
                "auth.persistent_confined_ui.max_clock_skew_secs={} hors bornes (5..=3600)",
                pc.max_clock_skew_secs
            )));
        }
        if let Some(ref ret) = pc.return_url {
            validate_https_return_url(ret)?;
        }
        if let Some(data_ws_id) = pc.data_workspace_id
            && data_ws_id.is_nil()
        {
            return Err(WebError::Config(String::from(
                "auth.persistent_confined_ui.data_workspace_id ne doit pas être nul",
            )));
        }
        if let Some(ref slug) = pc.data_workspace_slug {
            validate_workspace_slug_config(slug)?;
        }
        let raw_hex = read_confined_secret_string(
            &pc.proxy_auth_key_file,
            "auth.persistent_confined_ui.proxy_auth_key_file",
        )?;
        let decoded = hex::decode(raw_hex.trim()).map_err(|_| WebError::SecretFile {
            field: "auth.persistent_confined_ui.proxy_auth_key_file",
            reason: String::from("clé HMAC hexadécimale invalide"),
        })?;
        if decoded.len() < 32 {
            return Err(WebError::SecretFile {
                field: "auth.persistent_confined_ui.proxy_auth_key_file",
                reason: String::from("clé HMAC trop courte (attendu >= 32 octets / 64 hex)"),
            });
        }
        Ok(LoadedAuthSecrets {
            aiguard_proxy_hmac_key: Some(Zeroizing::new(decoded)),
            ..LoadedAuthSecrets::default()
        })
    }
}

#[derive(Default)]
struct LoadedAuthSecrets {
    password_hash: Option<Zeroizing<String>>,
    oidc_client_secret: Option<Zeroizing<String>>,
    oidc_ca_pem: Option<Vec<u8>>,
    aiguard_proxy_hmac_key: Option<Zeroizing<Vec<u8>>>,
}

const fn default_aiguard_proxy_max_clock_skew_secs() -> u64 {
    DEFAULT_AIGUARD_PROXY_MAX_CLOCK_SKEW_SECS
}

/// Valide et normalise un préfixe inverse-proxy (`UNLEASH_WEB_BASE_PATH`, ex. `/ui-proxy/workspaces/<uuid>`).
///
/// # Errors
/// Retourne [`WebError::Config`] si le préfixe est malformé, contient une traversée ou des caractères interdits.
pub fn validate_web_base_path(raw: &str) -> Result<String, WebError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Err(WebError::Config(String::from(
            "base_path ne peut pas être vide ni réduit à `/` (omettre base_path pour la racine)",
        )));
    }
    let normalized = trimmed.trim_end_matches('/');
    if !normalized.starts_with('/')
        || normalized.len() > 256
        || normalized.contains("//")
        || normalized.contains(['\\', '\0', '?', '#', '"', '\'', '<', '>'])
        || normalized
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(WebError::Config(format!(
            "base_path invalide `{trimmed}` (attendu /segment/... sans traversée ni caractères spéciaux)"
        )));
    }
    let lower = normalized.to_ascii_lowercase();
    if lower.contains("..")
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
    {
        return Err(WebError::Config(format!(
            "base_path `{trimmed}` contient une traversée ou un encodage interdit"
        )));
    }
    if normalized
        .split('/')
        .skip(1)
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(WebError::Config(format!(
            "base_path `{trimmed}` contient un segment invalide"
        )));
    }
    Ok(normalized.to_owned())
}

/// Valide strictement une URL de retour `UNLEASH_RETURN_URL` (`https://` uniquement, sans userinfo ni contrôle).
///
/// # Errors
/// Retourne [`WebError::Config`] si le schéma n'est pas `https://` ou si l'URL est malformée.
pub fn validate_https_return_url(raw: &str) -> Result<String, WebError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(WebError::Config(String::from(
            "return_url invalide (vide, trop longue ou caractères interdits)",
        )));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|err| WebError::Config(format!("return_url invalide `{trimmed}` : {err}")))?;
    if parsed.scheme() != "https" {
        return Err(WebError::Config(format!(
            "return_url `{trimmed}` doit utiliser strictement https://"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WebError::Config(String::from(
            "return_url ne doit jamais contenir d'identifiants (userinfo)",
        )));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(WebError::Config(format!(
            "return_url `{trimmed}` sans hôte valide"
        )));
    }
    Ok(trimmed.to_owned())
}

fn default_listen_addr() -> SocketAddr {
    DEFAULT_LISTEN_ADDR
}

fn default_trusted_proxies() -> Vec<IpNet> {
    vec![
        IpNet::from(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        IpNet::from(IpAddr::V6(Ipv6Addr::LOCALHOST)),
    ]
}

const fn default_session_ttl_secs() -> u64 {
    DEFAULT_SESSION_TTL_SECS
}

const fn default_session_idle_timeout_secs() -> u64 {
    DEFAULT_SESSION_IDLE_TIMEOUT_SECS
}

const fn default_max_concurrent_sse_per_session() -> usize {
    DEFAULT_MAX_CONCURRENT_SSE_PER_SESSION
}

const fn default_max_concurrent_sse_global() -> usize {
    DEFAULT_MAX_CONCURRENT_SSE_GLOBAL
}

const fn default_one_time_code_ttl_secs() -> u64 {
    DEFAULT_ONE_TIME_CODE_TTL_SECS
}

const fn default_true() -> bool {
    true
}

fn default_oidc_scopes() -> Vec<String> {
    vec![
        String::from("openid"),
        String::from("profile"),
        String::from("email"),
    ]
}

/// Chemins de claims OIDC inspectés par défaut pour résoudre les workspaces (`ovpt.workspaces.v1`).
#[must_use]
pub fn default_oidc_workspace_claim_paths() -> Vec<String> {
    vec![String::from("groups"), String::from("affectation")]
}

fn validate_workspace_slug_config(raw: &str) -> Result<(), WebError> {
    let trimmed = raw.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 63
        && trimmed
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(WebError::Config(format!(
            "auth.persistent_confined_ui.data_workspace_slug `{trimmed}` hors grammaire ^[a-z0-9][a-z0-9-]{{0,62}}$"
        )));
    }
    Ok(())
}

fn default_user_header() -> String {
    String::from("X-Forwarded-User")
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Signature imposée par #[serde(default = ...)] sur Option<String>"
)]
fn default_groups_header() -> Option<String> {
    Some(String::from("X-Forwarded-Groups"))
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "localhost" || lower == "127.0.0.1" || lower == "[::1]" || lower == "::1"
}

fn validate_argon2id_phc(phc: &str) -> Result<(), WebError> {
    let parsed = PasswordHash::new(phc).map_err(|_| WebError::SecretFile {
        field: "auth.password.password_hash_file",
        reason: String::from(
            "chaîne PHC invalide (attendu un hash Argon2id au format $argon2id$...)",
        ),
    })?;
    if parsed.algorithm != Algorithm::Argon2id.ident() {
        return Err(WebError::SecretFile {
            field: "auth.password.password_hash_file",
            reason: String::from("algorithme refusé : seul Argon2id ($argon2id$) est accepté"),
        });
    }
    Ok(())
}

fn validate_oidc_issuer_url(raw: &str) -> Result<(), WebError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(WebError::Config(String::from(
            "auth.oidc.issuer_url vide ou contenant des caractères de contrôle",
        )));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|err| WebError::Config(format!("auth.oidc.issuer_url invalide : {err}")))?;
    if parsed.scheme() != "https" {
        return Err(WebError::Config(String::from(
            "auth.oidc.issuer_url doit utiliser strictement https://",
        )));
    }
    if parsed.host_str().is_none_or(str::is_empty)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(WebError::Config(String::from(
            "auth.oidc.issuer_url ne doit pas contenir d'identifiants, query ou fragment",
        )));
    }
    Ok(())
}

fn read_bounded_public_bytes(
    path: &Path,
    max_bytes: usize,
    field: &'static str,
) -> Result<Vec<u8>, WebError> {
    assert_not_under_claude(path)?;
    let file = File::open(path)
        .map_err(|err| WebError::Config(format!("impossible d'ouvrir `{field}` : {err}")))?;
    let meta = file
        .metadata()
        .map_err(|err| WebError::Config(format!("impossible d'inspecter `{field}` : {err}")))?;
    if !meta.is_file() {
        return Err(WebError::Config(format!(
            "`{field}` doit désigner un fichier régulier"
        )));
    }
    let mut buf = Vec::new();
    let limit = u64::try_from(max_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| WebError::Config(format!("lecture de `{field}` impossible : {err}")))?;
    if buf.is_empty() || buf.len() > max_bytes {
        return Err(WebError::Config(format!(
            "`{field}` vide ou supérieur à {max_bytes} octets"
        )));
    }
    Ok(buf)
}

/// Lit un fichier secret confiné en UTF-8 dans un tampon [`Zeroizing<String>`].
///
/// Refuse tout chemin sous `.claude/` (`INV-046`), toute traversée `..`, tout lien symbolique
/// sortant du répertoire de montage (tout en supportant les montages Kubernetes `..data/`),
/// tout bit de permission `group-write` ou `other` (`mode & 0o037 != 0`), et toute taille > 64 KiB.
///
/// # Errors
/// Retourne [`WebError::Platform`] ou [`WebError::SecretFile`] si le fichier ne satisfait pas
/// les exigences de confinement ou d'encodage.
pub fn read_confined_secret_string(
    path: &Path,
    field: &'static str,
) -> Result<Zeroizing<String>, WebError> {
    let raw = read_confined_secret_bytes(path, field, MAX_SECRET_FILE_BYTES)?;
    let text = std::str::from_utf8(&raw).map_err(|_| WebError::SecretFile {
        field,
        reason: String::from("encodage UTF-8 invalide"),
    })?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err(WebError::SecretFile {
            field,
            reason: String::from("fichier secret vide"),
        });
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

/// Lit un fichier secret confiné en octets dans un tampon [`Zeroizing<Vec<u8>>`].
///
/// # Errors
/// Retourne [`WebError::Platform`] ou [`WebError::SecretFile`] en cas de violation de confinement
/// ou de permissions.
pub fn read_confined_secret_bytes(
    path: &Path,
    field: &'static str,
    max_bytes: usize,
) -> Result<Zeroizing<Vec<u8>>, WebError> {
    assert_not_under_claude(path)?;
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(WebError::SecretFile {
            field,
            reason: String::from("traversée de chemin `..` interdite"),
        });
    }
    let file_name = path.file_name().ok_or_else(|| WebError::SecretFile {
        field,
        reason: String::from("nom de fichier secret absent"),
    })?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    #[cfg(unix)]
    {
        read_confined_secret_bytes_unix(parent, file_name, path, field, max_bytes)
    }

    #[cfg(not(unix))]
    {
        let _ = (parent, file_name);
        let bytes = read_bounded_public_bytes(path, max_bytes, field)?;
        Ok(Zeroizing::new(bytes))
    }
}

#[cfg(unix)]
fn read_confined_secret_bytes_unix(
    parent: &Path,
    file_name: &OsStr,
    full_path: &Path,
    field: &'static str,
    max_bytes: usize,
) -> Result<Zeroizing<Vec<u8>>, WebError> {
    use rustix::fs::{FileType, Mode, OFlags, fstat, open};

    let dir_fd = open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| WebError::SecretFile {
        field,
        reason: format!(
            "répertoire parent inaccessible ou lien symbolique interdit : {}",
            std::io::Error::from(err)
        ),
    })?;
    let dir_stat = fstat(&dir_fd).map_err(|err| WebError::SecretFile {
        field,
        reason: format!(
            "fstat du répertoire parent impossible : {}",
            std::io::Error::from(err)
        ),
    })?;
    let expected_uid = unleash_platform::effective_uid();
    if FileType::from_raw_mode(dir_stat.st_mode) != FileType::Directory
        || (dir_stat.st_uid != expected_uid && dir_stat.st_uid != 0)
    {
        return Err(WebError::SecretFile {
            field,
            reason: String::from("répertoire parent invalide ou propriétaire non autorisé"),
        });
    }

    let fd = open_confined_secret_fd(&dir_fd, parent, file_name, full_path, field)?;
    let st = fstat(&fd).map_err(|err| WebError::SecretFile {
        field,
        reason: format!("fstat impossible : {}", std::io::Error::from(err)),
    })?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(WebError::SecretFile {
            field,
            reason: String::from("doit désigner un fichier régulier"),
        });
    }
    if st.st_nlink != 1 {
        return Err(WebError::SecretFile {
            field,
            reason: String::from("liens matériels multiples refusés (nlink != 1)"),
        });
    }
    if st.st_uid != expected_uid && st.st_uid != 0 {
        return Err(WebError::SecretFile {
            field,
            reason: format!(
                "propriétaire invalide (UID {} != {expected_uid}/0)",
                st.st_uid
            ),
        });
    }
    let mode = raw_mode_to_u32(st.st_mode) & 0o7777;
    if (mode & 0o7000) != 0 || (mode & 0o037) != 0 || (mode & 0o400) == 0 {
        return Err(WebError::SecretFile {
            field,
            reason: format!(
                "permissions trop permissives ({mode:04o}) : attendu mode restrictif (0600, 0400 ou 0440 ; mode & 0o037 == 0)"
            ),
        });
    }
    let max_i64 = i64::try_from(max_bytes).unwrap_or(i64::MAX);
    if st.st_size <= 0 || st.st_size > max_i64 {
        return Err(WebError::SecretFile {
            field,
            reason: format!("taille invalide (attendu 1..={max_bytes} octets)"),
        });
    }

    let mut buf = Zeroizing::new(Vec::new());
    let limit = u64::try_from(max_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    File::from(fd)
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| WebError::SecretFile {
            field,
            reason: format!("lecture impossible : {err}"),
        })?;
    if buf.is_empty() || buf.len() > max_bytes {
        return Err(WebError::SecretFile {
            field,
            reason: format!("contenu vide ou supérieur à {max_bytes} octets"),
        });
    }
    Ok(buf)
}

#[cfg(target_os = "linux")]
fn raw_mode_to_u32(raw_mode: rustix::fs::RawMode) -> u32 {
    raw_mode
}

#[cfg(all(unix, not(target_os = "linux")))]
fn raw_mode_to_u32(raw_mode: rustix::fs::RawMode) -> u32 {
    u32::from(raw_mode)
}

#[cfg(target_os = "linux")]
fn open_confined_secret_fd(
    dir_fd: &rustix::fd::OwnedFd,
    parent: &Path,
    file_name: &OsStr,
    full_path: &Path,
    field: &'static str,
) -> Result<rustix::fd::OwnedFd, WebError> {
    use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
    use rustix::io::Errno;

    let base_flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    match openat2(
        dir_fd,
        file_name,
        base_flags,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_MAGICLINKS,
    ) {
        Ok(fd) => Ok(fd),
        // Montage Kubernetes `Secret` via `subPath` : fichier unique monté par bind-mount
        // franchissant une frontière de montage (`EXDEV`). On réessaie sans `NO_XDEV` tout en
        // imposant `O_NOFOLLOW` + `BENEATH | NO_MAGICLINKS` (aucun lien symbolique ni évasion).
        Err(Errno::XDEV) => openat2(
            dir_fd,
            file_name,
            base_flags | OFlags::NOFOLLOW,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|err| WebError::SecretFile {
            field,
            reason: format!(
                "ouverture confinée openat2 refusée : {}",
                std::io::Error::from(err)
            ),
        }),
        // Noyaux confinés (ex. gVisor ancien) sans `openat2` (`ENOSYS`) : repli vérifié canonique.
        Err(Errno::NOSYS) => {
            open_confined_secret_fd_fallback(dir_fd, parent, file_name, full_path, field)
        }
        Err(err) => Err(WebError::SecretFile {
            field,
            reason: format!(
                "ouverture confinée openat2 refusée : {}",
                std::io::Error::from(err)
            ),
        }),
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn open_confined_secret_fd(
    dir_fd: &rustix::fd::OwnedFd,
    parent: &Path,
    file_name: &OsStr,
    full_path: &Path,
    field: &'static str,
) -> Result<rustix::fd::OwnedFd, WebError> {
    open_confined_secret_fd_fallback(dir_fd, parent, file_name, full_path, field)
}

#[cfg(unix)]
fn open_confined_secret_fd_fallback(
    dir_fd: &rustix::fd::OwnedFd,
    parent: &Path,
    file_name: &OsStr,
    full_path: &Path,
    field: &'static str,
) -> Result<rustix::fd::OwnedFd, WebError> {
    use std::os::unix::fs::MetadataExt as _;

    use rustix::fs::{Mode, OFlags, openat};

    let canon_parent = std::fs::canonicalize(parent).map_err(|err| WebError::SecretFile {
        field,
        reason: format!("répertoire parent non résoluble : {err}"),
    })?;
    // Tolère au plus une rotation atomique `..data` concurrente entre `canonicalize` et `openat`.
    for attempt in 0..2 {
        let canon_target =
            std::fs::canonicalize(full_path).map_err(|err| WebError::SecretFile {
                field,
                reason: format!("chemin secret non résoluble : {err}"),
            })?;
        if !canon_target.starts_with(&canon_parent) {
            return Err(WebError::SecretFile {
                field,
                reason: String::from("lien symbolique sortant du répertoire de montage refusé"),
            });
        }
        let expected_meta =
            std::fs::symlink_metadata(&canon_target).map_err(|err| WebError::SecretFile {
                field,
                reason: format!("stat impossible : {err}"),
            })?;
        let fd = openat(
            dir_fd,
            file_name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|err| WebError::SecretFile {
            field,
            reason: format!("ouverture openat refusée : {}", std::io::Error::from(err)),
        })?;
        let file = File::from(fd);
        let actual_meta = file.metadata().map_err(|err| WebError::SecretFile {
            field,
            reason: format!("fstat après ouverture impossible : {err}"),
        })?;
        if actual_meta.dev() == expected_meta.dev() && actual_meta.ino() == expected_meta.ino() {
            return Ok(rustix::fd::OwnedFd::from(file));
        }
        if attempt == 1 {
            return Err(WebError::SecretFile {
                field,
                reason: String::from("changement concurrent du fichier secret détecté"),
            });
        }
    }
    Err(WebError::SecretFile {
        field,
        reason: String::from("changement concurrent du fichier secret détecté"),
    })
}

// SPDX-License-Identifier: Apache-2.0
//! Configuration wire F012. Toute autorité, qualification et résolution restent au serveur.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, HashSet};
use unleash_domain::{DataLocality, SecretRef, Sha256Digest};
use url::Url;

use crate::provider_probe::RemoteProbeDialect;

const MAX_EXACT_INTEGER: u64 = 9_007_199_254_740_991;
/// Nombre maximal d'en-têtes HTTP non-secrets optionnels déclarables sur un profil (ADR-28).
pub const MAX_EXTRA_HEADERS: usize = 16;

/// Fournisseur déclaré ; aucun choix ne prouve la disponibilité du backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderKind {
    /// Fournisseur `OpenAI` natif (Responses).
    Openai,
    /// Fournisseur Anthropic natif (Messages).
    Anthropic,
    /// Fournisseur Google Gemini natif (AI Studio / `generativelanguage.googleapis.com`).
    GoogleGemini,
    /// Fournisseur Google Vertex AI (endpoints régionaux Gemini).
    GoogleVertex,
    /// Serveur local LM Studio.
    Lmstudio,
    /// Serveur local Ollama.
    Ollama,
    /// Serveur local `llama.cpp` (`llama-server`).
    LlamaCpp,
    /// Serveur local Apple Silicon MLX (`mlx_lm.server` / `mlx-vlm`).
    Mlx,
    /// Serveur d'inférence vLLM (local ou auto-hébergé LAN/VPC/K8s).
    Vllm,
    /// Serveur d'inférence `SGLang` (local ou auto-hébergé LAN/VPC/K8s).
    Sglang,
    /// Serveur Hugging Face Text Generation Inference (auto-hébergé).
    Tgi,
    /// Passerelle / proxy auto-hébergé `LiteLLM`.
    Litellm,
    /// Passerelle multi-modèles `OpenRouter`.
    Openrouter,
    /// Fournisseur Mistral AI.
    Mistral,
    /// Serveur local `RamaLama`.
    Ramalama,
    /// Serveur local `LocalAI`.
    Localai,
    /// Serveur local Jan.
    Jan,
    /// Serveur `OpenAI`-compatible générique distinct des fournisseurs natifs.
    OpenaiCompatible,
    /// Serveur Anthropic-compatible générique (proxy ou passerelle compatible Messages).
    AnthropicCompatible,
    /// Relais LLM Zero-Secret AIFM C14 (ADR-25).
    AifmRelay,
}

impl ProviderKind {
    /// Nom canonique `snake_case` du fournisseur.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::GoogleGemini => "google_gemini",
            Self::GoogleVertex => "google_vertex",
            Self::Lmstudio => "lmstudio",
            Self::Ollama => "ollama",
            Self::LlamaCpp => "llama_cpp",
            Self::Mlx => "mlx",
            Self::Vllm => "vllm",
            Self::Sglang => "sglang",
            Self::Tgi => "tgi",
            Self::Litellm => "litellm",
            Self::Openrouter => "openrouter",
            Self::Mistral => "mistral",
            Self::Ramalama => "ramalama",
            Self::Localai => "localai",
            Self::Jan => "jan",
            Self::OpenaiCompatible => "openai_compatible",
            Self::AnthropicCompatible => "anthropic_compatible",
            Self::AifmRelay => "aifm_relay",
        }
    }

    /// Indique si ce fournisseur est un cloud externe public exigeant authentification et tarif.
    #[must_use]
    pub const fn is_external_cloud_provider(self) -> bool {
        matches!(
            self,
            Self::Openai
                | Self::Anthropic
                | Self::GoogleGemini
                | Self::GoogleVertex
                | Self::Openrouter
                | Self::Mistral
        )
    }

    /// Indique si ce fournisseur relève par défaut de la famille des serveurs locaux de poste.
    #[must_use]
    pub const fn is_local_engine_family(self) -> bool {
        matches!(
            self,
            Self::Ollama
                | Self::Lmstudio
                | Self::LlamaCpp
                | Self::Mlx
                | Self::Ramalama
                | Self::Localai
                | Self::Jan
        )
    }

    /// Indique si ce fournisseur supporte un déploiement auto-hébergé privé (LAN/VPC/K8s) ou local.
    #[must_use]
    pub const fn supports_self_hosted_private(self) -> bool {
        matches!(
            self,
            Self::Vllm
                | Self::Sglang
                | Self::Tgi
                | Self::Litellm
                | Self::Ollama
                | Self::Lmstudio
                | Self::LlamaCpp
                | Self::Mlx
                | Self::Ramalama
                | Self::Localai
                | Self::Jan
                | Self::OpenaiCompatible
                | Self::AnthropicCompatible
                | Self::AifmRelay
        )
    }
}

/// Classe de placement et de souveraineté déclarée pour un profil fournisseur (ADR-28).
///
/// Ne prouve pas à elle seule le placement réel. Le décodage refuse `self_hosted_private` pour un
/// fournisseur cloud public ; le transport (sonde, inventaire, conversation) exige pour
/// `self_hosted_private` une adresse RFC 1918, CGNAT ou ULA, résolue ou littérale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PlacementClass {
    /// Machine locale du daemon (loopback vérifié `127.0.0.1` / `::1` / `localhost`, anti-faux-local).
    LocalLoopback,
    /// Infrastructure privée auto-hébergée (LAN / VPC / Kubernetes / On-Premise, HTTPS + CA/mTLS).
    SelfHostedPrivate,
    /// API cloud publique externe (HTTPS obligatoire).
    ExternalCloud,
}

impl PlacementClass {
    /// Nom canonique `snake_case` de la classe de placement.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalLoopback => "local_loopback",
            Self::SelfHostedPrivate => "self_hosted_private",
            Self::ExternalCloud => "external_cloud",
        }
    }

    /// Politique de souveraineté du fallback (ADR-28) :
    /// - `local_loopback` (`local_only`) ne bascule jamais vers `self_hosted_private` ni `external_cloud`.
    /// - `self_hosted_private` ne bascule jamais silencieusement vers `external_cloud`.
    /// - `external_cloud` peut basculer vers une cible explicitement autorisée par la politique.
    #[must_use]
    pub const fn allows_fallback_to(self, target: Self) -> bool {
        match self {
            Self::LocalLoopback => matches!(target, Self::LocalLoopback),
            Self::SelfHostedPrivate => {
                matches!(target, Self::LocalLoopback | Self::SelfHostedPrivate)
            }
            Self::ExternalCloud => true,
        }
    }
}

/// Dialecte filaire déclaré, distinct du fournisseur (`WireDialect`, ADR-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderDialectKind {
    /// `OpenAI` Responses (`/v1/responses`).
    OpenaiResponses,
    /// Anthropic Messages (`/v1/messages`).
    AnthropicMessages,
    /// Chat Completions compatible (`/v1/chat/completions` ou préfixe personnalisé).
    OpenaiChatCompletions,
    /// API native Google Gemini (`:streamGenerateContent?alt=sse`, `/v1beta/models`).
    GoogleGeminiNative,
    /// API native de conversation Ollama (`/api/chat`, `/api/tags`, `/api/show`).
    OllamaChat,
}

/// Alias canonique ADR-28 de [`ProviderDialectKind`].
pub type WireDialect = ProviderDialectKind;

/// Nom et version exacts du dialecte déclaré.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderDialect {
    /// Dialecte choisi.
    pub kind: ProviderDialectKind,
    /// Version positive dans le domaine exact JSON.
    pub version: u64,
}

/// Mode de gestion déclaré, non preuve de propriété d'un processus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderServerManagement {
    /// Serveur géré par l'utilisateur.
    UserManaged,
    /// Gestion explicitement demandée à Unleash.
    UnleashManaged,
}

/// Authentification demandée : uniquement une référence opaque, jamais une valeur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum ProviderAuthentication {
    /// Aucun secret demandé ; autorisé uniquement sur `local_loopback` ou `self_hosted_private`.
    None,
    /// Référence opaque à résoudre dans l'en-tête standard du dialecte (`Authorization: Bearer`,
    /// `x-api-key` pour Anthropic, `x-goog-api-key` pour Google Gemini).
    SecretRef {
        /// Référence opaque au coffre.
        secret_ref: SecretRef,
    },
    /// Référence opaque injectée dans un en-tête HTTP API-key nommé (`x-api-key`, `x-goog-api-key`,
    /// `api-key`, etc.), jamais dans une query string d'URL (`INV-052`).
    CustomHeader {
        /// Nom exact de l'en-tête HTTP (ASCII token valide).
        header_name: String,
        /// Référence opaque au coffre.
        secret_ref: SecretRef,
    },
}

/// Configuration TLS/mTLS par chemin de fichiers pour endpoints auto-hébergés (ADR-28).
///
/// Aucun octet de clé privée ni de certificat n'est embarqué dans le payload JSON.
/// Aucune option de désactivation TLS (`insecure`/`danger_accept_invalid_certs`) n'existe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderTlsConfig {
    /// Chemin d'un bundle PEM d'autorité de certification privée (ex. PKI interne ou `ovtp-ops`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_file: Option<String>,
    /// Chemin du certificat client PEM pour mTLS (requiert `client_key_file`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert_file: Option<String>,
    /// Chemin de la clé privée client PEM pour mTLS (permissions `0600`/`0400` vérifiées au runtime).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_file: Option<String>,
}

impl ProviderTlsConfig {
    /// Indique si aucune option TLS personnalisée n'est renseignée.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.ca_cert_file.is_none()
            && self.client_cert_file.is_none()
            && self.client_key_file.is_none()
    }
}

/// Limites explicitement demandées ; aucune n'autorise seule un effet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderProfileLimits {
    /// Concurrence maximale demandée.
    pub max_inflight: u64,
    /// Délai de connexion en millisecondes.
    pub connect_timeout_ms: u64,
    /// Délai de file en millisecondes.
    pub queue_timeout_ms: u64,
    /// Délai de chargement en millisecondes.
    pub load_timeout_ms: u64,
    /// Délai de premier token en millisecondes.
    pub first_token_timeout_ms: u64,
    /// Délai de génération en millisecondes.
    pub generation_timeout_ms: u64,
}

/// Traitement demandé des tarifs périmés, sous réserve de politique effective.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderPricingStalePolicy {
    /// Bloquer si le tarif est périmé.
    Block,
    /// Demander une alerte ; le serveur décide si cette option est permise.
    Warn,
}

fn present_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictDigestObject {
    algorithm: String,
    hex: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StrictDigest {
    String(String),
    Object(StrictDigestObject),
}

fn deserialize_catalog_digest<'de, D>(deserializer: D) -> Result<Sha256Digest, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::Error;
    match StrictDigest::deserialize(deserializer)? {
        StrictDigest::String(value) => value.parse().map_err(D::Error::custom),
        StrictDigest::Object(value) if value.algorithm == "sha256" => {
            Sha256Digest::parse_hex(&value.hex).map_err(D::Error::custom)
        }
        StrictDigest::Object(_) => Err(D::Error::custom("unsupported digest algorithm")),
    }
}

/// Entrée tarifaire inline bornée, sans paliers ; les champs inconnus sont refusés.
/// Les valeurs nulles restent inconnues et ne valent pas zéro.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InlineProviderPrice {
    /// Code de devise déclaré sur trois lettres majuscules.
    pub currency: String,
    /// Prix d'entrée en micro-unités par million de tokens, ou inconnu.
    #[serde(deserialize_with = "present_option")]
    pub input_micros_per_million: Option<u64>,
    /// Prix d'entrée en cache, ou inconnu.
    #[serde(deserialize_with = "present_option")]
    pub cached_input_micros_per_million: Option<u64>,
    /// Prix d'écriture de cache, ou inconnu.
    #[serde(deserialize_with = "present_option")]
    pub cache_write_micros_per_million: Option<u64>,
    /// Prix de sortie, ou inconnu.
    #[serde(deserialize_with = "present_option")]
    pub output_micros_per_million: Option<u64>,
    /// Date de constat déclarée, en millisecondes UTC.
    pub observed_at_ms: u64,
    /// Date de validité déclarée, en millisecondes UTC.
    pub valid_until_ms: u64,
    /// URL de provenance déclarée ou absente ; elle n'est jamais contactée par le DTO.
    #[serde(deserialize_with = "present_option")]
    pub source_url: Option<String>,
}

/// Source tarifaire déclarée. La qualification et la version effective sont serveur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum ProviderPricing {
    /// Aucun tarif fournisseur pour un calcul local à qualifier.
    NoneLocal,
    /// Entrée exacte d'un catalogue ; elle peut contenir des paliers complets.
    Catalog {
        /// Identité du catalogue.
        catalog_id: String,
        /// Version du catalogue.
        catalog_version: String,
        /// Empreinte du snapshot à vérifier par le service.
        #[serde(deserialize_with = "deserialize_catalog_digest")]
        catalog_digest: Sha256Digest,
        /// Empreinte de l'entrée exacte à vérifier par le service.
        #[serde(deserialize_with = "deserialize_catalog_digest")]
        entry_digest: Sha256Digest,
        /// Traitement demandé si périmé.
        stale_policy: ProviderPricingStalePolicy,
    },
    /// Entrée importée déclarée, à valider et versionner par le service.
    UserImport {
        /// Sous-ensemble tarifaire inline sans paliers.
        entry: InlineProviderPrice,
        /// Traitement demandé si périmé.
        stale_policy: ProviderPricingStalePolicy,
    },
    /// Entrée saisie, à valider et versionner par le service.
    UserDeclared {
        /// Sous-ensemble tarifaire inline sans paliers.
        entry: InlineProviderPrice,
        /// Traitement demandé si périmé.
        stale_policy: ProviderPricingStalePolicy,
    },
}

/// Erreur de forme statique ; aucune évaluation des permissions n'est effectuée ici.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ProviderProfilePayloadError {
    /// Fournisseur et dialecte ne correspondent pas.
    #[error("provider and dialect are incompatible")]
    InvalidDialect,
    /// Une référence ou une URL est mal formée.
    #[error("invalid profile reference or endpoint")]
    InvalidReference,
    /// Une limite ou un prix dépasse le domaine wire.
    #[error("invalid profile limits or price")]
    InvalidLimits,
    /// L'authentification déclarée est incohérente.
    #[error("invalid authentication")]
    InvalidAuthentication,
}

/// Destination dérivée, sans résolution DNS, permission ou preuve de placement.
/// Elle ne fait pas partie du wire et ne modifie pas son empreinte.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderEndpointDestination {
    normalized_endpoint: String,
    scheme: String,
    host: String,
    port: u16,
}

impl std::fmt::Debug for ProviderEndpointDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderEndpointDestination")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl ProviderEndpointDestination {
    /// Copie canonique de l'URL, avec son chemin conservé.
    #[must_use]
    pub fn normalized_endpoint(&self) -> &str {
        &self.normalized_endpoint
    }
    /// Schéma HTTP ou HTTPS déjà admis par le payload.
    #[must_use]
    pub fn scheme(&self) -> &str {
        &self.scheme
    }
    /// Hôte canonique, sans crochets pour un littéral IPv6.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }
    /// Port effectif, y compris 80 ou 443 en l'absence de port explicite.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }
    /// Propriété syntaxique du seul littéral IP, sans résoudre de nom.
    #[must_use]
    pub fn is_loopback_literal(&self) -> bool {
        self.host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    }

    /// Dérive la route native Ollama sur l'origine HTTP locale exacte.
    /// Accepte une URL à la racine ou la route `/api/chat` explicite.
    #[must_use]
    pub fn ollama_chat_endpoint(&self) -> Option<String> {
        if self.scheme != "http" || !self.is_loopback_literal() {
            return None;
        }
        let mut endpoint = Url::parse(&self.normalized_endpoint).ok()?;
        match endpoint.path() {
            "/" => endpoint.set_path("/api/chat"),
            "/api/chat" => {}
            _ => return None,
        }
        Some(endpoint.to_string())
    }

    fn user_managed_local_ollama_route(&self, target_path: &str) -> Option<String> {
        if self.scheme != "http" || !(self.is_loopback_literal() || self.host == "localhost") {
            return None;
        }
        let mut endpoint = Url::parse(&self.normalized_endpoint).ok()?;
        if !matches!(endpoint.path(), "/" | "/api/chat") {
            return None;
        }
        endpoint.set_path(target_path);
        Some(endpoint.to_string())
    }

    /// Dérive la route `/api/chat` d'une origine `user_managed + local_only` (`127.0.0.1`, `[::1]`
    /// ou `localhost`). Ne démontre aucune identité de pair ; la vérification OS reste requise.
    #[must_use]
    pub fn user_managed_local_ollama_chat_endpoint(&self) -> Option<String> {
        self.user_managed_local_ollama_route("/api/chat")
    }

    /// Dérive la route passive `/api/show` d'une origine `user_managed + local_only` (`127.0.0.1`,
    /// `[::1]` ou `localhost`).
    #[must_use]
    pub fn user_managed_local_ollama_show_endpoint(&self) -> Option<String> {
        self.user_managed_local_ollama_route("/api/show")
    }

    /// Derive the text conversation route of an `OpenAI`-compatible HTTPS origin.
    /// Preserves custom base path prefixes (e.g. `/api/v1`, `/openai/v1`, `/v1beta/openai`).
    /// This grants no probe qualification or dispatch permission.
    #[must_use]
    pub fn remote_chat_completions_endpoint(&self) -> Option<String> {
        if self.scheme != "https" {
            return None;
        }
        self.chat_completions_endpoint_any_scheme()
    }

    /// Derive the Chat Completions route on a qualified loopback HTTP or HTTPS origin
    /// (LM Studio, llama.cpp, MLX, local vLLM/SGLang/RamaLama/LocalAI/Jan).
    #[must_use]
    pub fn local_chat_completions_endpoint(&self) -> Option<String> {
        if !(self.is_loopback_literal() || self.host == "localhost") {
            return None;
        }
        self.chat_completions_endpoint_any_scheme()
    }

    fn chat_completions_endpoint_any_scheme(&self) -> Option<String> {
        let mut endpoint = Url::parse(&self.normalized_endpoint).ok()?;
        let trimmed = endpoint.path().trim_end_matches('/');
        let target = if trimmed.is_empty() {
            "/v1/chat/completions".to_owned()
        } else if trimmed.ends_with("/chat/completions") {
            trimmed.to_owned()
        } else {
            format!("{trimmed}/chat/completions")
        };
        endpoint.set_path(&target);
        Some(endpoint.to_string())
    }

    /// Derive the passive model inventory route (`/v1/models` or `{prefix}/models`) for
    /// OpenAI-compatible local, self-hosted, or cloud endpoints.
    #[must_use]
    pub fn openai_models_inventory_endpoint(&self) -> Option<String> {
        let mut endpoint = Url::parse(&self.normalized_endpoint).ok()?;
        let trimmed = endpoint.path().trim_end_matches('/');
        let base = trimmed
            .strip_suffix("/chat/completions")
            .or_else(|| trimmed.strip_suffix("/responses"))
            .unwrap_or(trimmed);
        let target = if base.is_empty() {
            "/v1/models".to_owned()
        } else if base.ends_with("/models") {
            base.to_owned()
        } else {
            format!("{base}/models")
        };
        endpoint.set_path(&target);
        Some(endpoint.to_string())
    }

    /// Derive the native Google Gemini generation endpoint (`:streamGenerateContent?alt=sse` or
    /// `:generateContent`), strictly forbidding any secret query parameter (`INV-052`).
    #[must_use]
    pub fn gemini_generate_endpoint(&self, model: &str, stream: bool) -> Option<String> {
        if self.scheme != "https" && !(self.is_loopback_literal() || self.host == "localhost") {
            return None;
        }
        let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
        if clean_model.is_empty()
            || clean_model.len() > 256
            || clean_model.contains("..")
            || clean_model.bytes().any(|b| {
                b.is_ascii_whitespace()
                    || b.is_ascii_control()
                    || matches!(b, b'?' | b'#' | b'&' | b'\\' | b'/' | b'%')
            })
        {
            return None;
        }
        let mut endpoint = Url::parse(&self.normalized_endpoint).ok()?;
        let trimmed = endpoint.path().trim_end_matches('/');
        let action = if stream {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        let target = if trimmed.is_empty() {
            format!("/v1beta/models/{clean_model}:{action}")
        } else if trimmed.ends_with("/models") {
            format!("{trimmed}/{clean_model}:{action}")
        } else {
            format!("{trimmed}/models/{clean_model}:{action}")
        };
        endpoint.set_path(&target);
        endpoint.set_query(if stream { Some("alt=sse") } else { None });
        Some(endpoint.to_string())
    }

    /// Derive the native Google Gemini inventory endpoint (`GET .../models`), zero `?key=`.
    #[must_use]
    pub fn gemini_models_inventory_endpoint(&self) -> Option<String> {
        if self.scheme != "https" && !(self.is_loopback_literal() || self.host == "localhost") {
            return None;
        }
        let mut endpoint = Url::parse(&self.normalized_endpoint).ok()?;
        let trimmed = endpoint.path().trim_end_matches('/');
        let target = if trimmed.is_empty() {
            "/v1beta/models".to_owned()
        } else if trimmed.ends_with("/models") {
            trimmed.to_owned()
        } else {
            format!("{trimmed}/models")
        };
        endpoint.set_path(&target);
        endpoint.set_query(None);
        Some(endpoint.to_string())
    }

    /// Dérive la route native d'un dialecte distant qualifié sur l'origine HTTPS exacte.
    ///
    /// Accepte une URL à la racine, au préfixe `/v1`, un préfixe personnalisé ou déjà sur cette
    /// route. Aucune résolution DNS, connexion ou preuve de placement n'est effectuée.
    #[must_use]
    pub fn remote_dialect_endpoint(&self, dialect: RemoteProbeDialect) -> Option<String> {
        if self.scheme != "https" {
            return None;
        }
        match dialect {
            RemoteProbeDialect::OpenaiChatCompletions => self.remote_chat_completions_endpoint(),
            RemoteProbeDialect::GoogleGeminiNative => None,
            RemoteProbeDialect::OpenaiResponses | RemoteProbeDialect::AnthropicMessages => {
                let route = dialect.route();
                let mut endpoint = Url::parse(&self.normalized_endpoint).ok()?;
                let trimmed = endpoint.path().trim_end_matches('/').to_owned();
                match trimmed.as_str() {
                    "" | "/v1" => endpoint.set_path(route),
                    path if path == route => {}
                    prefix => {
                        let suffix = route.strip_prefix("/v1").unwrap_or(route);
                        if prefix.ends_with(suffix) {
                            endpoint.set_path(prefix);
                        } else {
                            endpoint.set_path(&format!("{prefix}{suffix}"));
                        }
                    }
                }
                Some(endpoint.to_string())
            }
        }
    }

    /// Dérive la route native d'un dialecte distant qualifié en intégrant le modèle si nécessaire
    /// (notamment `GoogleGeminiNative` dont le modèle figure dans le chemin).
    #[must_use]
    pub fn remote_dialect_endpoint_for_model(
        &self,
        dialect: RemoteProbeDialect,
        model: &str,
    ) -> Option<String> {
        match dialect {
            RemoteProbeDialect::GoogleGeminiNative => {
                if self.scheme != "https" {
                    return None;
                }
                self.gemini_generate_endpoint(model, true)
            }
            _ => self.remote_dialect_endpoint(dialect),
        }
    }
}

/// Payload de `SetProviderProfile` ; identité et version viennent de l'enveloppe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawProviderProfile")]
pub struct SetProviderProfilePayload {
    provider_kind: ProviderKind,
    dialect: ProviderDialect,
    endpoint: String,
    model: String,
    locality: DataLocality,
    server_management: ProviderServerManagement,
    auth: ProviderAuthentication,
    limits: ProviderProfileLimits,
    declared_capabilities: Vec<String>,
    pricing: ProviderPricing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placement_class: Option<PlacementClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tls: Option<ProviderTlsConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    extra_headers: BTreeMap<String, String>,
    /// Préférence explicite `chat_template_kwargs.enable_thinking` pour les moteurs
    /// `openai_chat_completions` locaux ou auto-hébergés (ex. `llama.cpp`, vLLM, `SGLang`).
    /// Omise par défaut afin de préserver les empreintes existantes ; refusée fail-closed sur le
    /// cloud public et sur tout autre dialecte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enable_thinking: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProviderProfile {
    provider_kind: ProviderKind,
    dialect: ProviderDialect,
    endpoint: String,
    model: String,
    locality: DataLocality,
    server_management: ProviderServerManagement,
    auth: ProviderAuthentication,
    limits: ProviderProfileLimits,
    declared_capabilities: Vec<String>,
    pricing: ProviderPricing,
    #[serde(default)]
    placement_class: Option<PlacementClass>,
    #[serde(default)]
    tls: Option<ProviderTlsConfig>,
    #[serde(default)]
    extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    enable_thinking: Option<bool>,
}

fn bounded_text(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

/// Returns `true` when an IP address belongs to link-local/IMDS (`169.254.0.0/16`, `fe80::/10`,
/// `100.100.100.200`, `fd00:ec2::254`, `fd20:ce::254`), site-local (`fec0::/10`), multicast,
/// broadcast, unspecified/this-network (`0.0.0.0/8`, `::`), reserved (`240.0.0.0/4`), NAT64
/// local-use (`64:ff9b:1::/48`), or an IPv4-mapped/compatible/NAT64 (`64:ff9b::/96`)/6to4
/// (`2002::/16`)/SIIT (`::ffff:0:0:0/96`) wrapper around one of those ranges.
#[must_use]
pub const fn is_forbidden_remote_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_forbidden_remote_ipv4(v4),
        std::net::IpAddr::V6(v6) => is_forbidden_remote_ipv6(v6),
    }
}

const fn is_forbidden_remote_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_alibaba_imds =
        octets[0] == 100 && octets[1] == 100 && octets[2] == 100 && octets[3] == 200;
    let is_this_network = octets[0] == 0;
    let is_reserved_class_e = octets[0] >= 240;
    ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || is_alibaba_imds
        || is_this_network
        || is_reserved_class_e
}

const fn ipv4_from_segments(hi: u16, lo: u16) -> std::net::Ipv4Addr {
    let [a, b] = hi.to_be_bytes();
    let [c, d] = lo.to_be_bytes();
    std::net::Ipv4Addr::new(a, b, c, d)
}

const fn is_forbidden_remote_ipv6(ip: std::net::Ipv6Addr) -> bool {
    let [s0, s1, s2, s3, s4, s5, s6, s7] = ip.segments();
    let is_link_local = (s0 & 0xffc0) == 0xfe80;
    let is_site_local = (s0 & 0xffc0) == 0xfec0;
    // Closed list of IPv6 cloud metadata endpoints (AWS Nitro, OCI/cloud ULA IMDS).
    let is_cloud_imds_v6 = (s0 == 0xfd00
        && s1 == 0x0ec2
        && s2 == 0
        && s3 == 0
        && s4 == 0
        && s5 == 0
        && s6 == 0
        && s7 == 0x0254)
        || (s0 == 0xfd20
            && s1 == 0x00ce
            && s2 == 0
            && s3 == 0
            && s4 == 0
            && s5 == 0
            && s6 == 0
            && s7 == 0x0254);
    // NAT64 local-use prefix 64:ff9b:1::/48 (RFC 8215).
    let is_nat64_local = s0 == 0x0064 && s1 == 0xff9b && s2 == 0x0001;
    // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052): decode low 32 bits.
    let nat64_well_known_forbidden =
        if s0 == 0x0064 && s1 == 0xff9b && s2 == 0 && s3 == 0 && s4 == 0 && s5 == 0 {
            let v4 = ipv4_from_segments(s6, s7);
            is_forbidden_remote_ipv4(v4) || v4.is_loopback()
        } else {
            false
        };
    // 6to4 prefix 2002::/16 (RFC 3056): decode embedded IPv4 in bits 16..47.
    let six_to_four_forbidden = if s0 == 0x2002 {
        let v4 = ipv4_from_segments(s1, s2);
        is_forbidden_remote_ipv4(v4) || v4.is_loopback()
    } else {
        false
    };
    // SIIT IPv4-translated prefix ::ffff:0:0:0/96 (RFC 2765): decode low 32 bits.
    let siit_forbidden = if s0 == 0 && s1 == 0 && s2 == 0 && s3 == 0 && s4 == 0xffff && s5 == 0 {
        let v4 = ipv4_from_segments(s6, s7);
        is_forbidden_remote_ipv4(v4) || v4.is_loopback()
    } else {
        false
    };
    let mapped_forbidden = match ip.to_ipv4_mapped() {
        Some(v4) => is_forbidden_remote_ipv4(v4),
        None => false,
    };
    let compat_forbidden = if let Some(v4) = ip.to_ipv4() {
        !ip.is_loopback() && is_forbidden_remote_ipv4(v4)
    } else {
        false
    };
    ip.is_unspecified()
        || ip.is_multicast()
        || is_link_local
        || is_site_local
        || is_cloud_imds_v6
        || is_nat64_local
        || nat64_well_known_forbidden
        || six_to_four_forbidden
        || siit_forbidden
        || mapped_forbidden
        || compat_forbidden
}

/// Returns `true` when an IPv4/IPv6 address is loopback (`127.0.0.0/8`, `::1`, mapped loopback,
/// or NAT64 well-known loopback `64:ff9b::7f00:0/104`).
#[must_use]
pub const fn is_loopback_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => {
            let [s0, s1, s2, s3, s4, s5, s6, s7] = v6.segments();
            let nat64_loopback = s0 == 0x0064
                && s1 == 0xff9b
                && s2 == 0
                && s3 == 0
                && s4 == 0
                && s5 == 0
                && ipv4_from_segments(s6, s7).is_loopback();
            v6.is_loopback()
                || nat64_loopback
                || match v6.to_ipv4_mapped() {
                    Some(v4) => v4.is_loopback(),
                    None => false,
                }
        }
    }
}

/// Returns `true` when an address belongs to a private network admissible for
/// `self_hosted_private`: RFC 1918, CGNAT `100.64.0.0/10`, ULA `fc00::/7`, or an IPv4-mapped
/// wrapper around those IPv4 ranges. Loopback, link-local and global addresses are excluded.
#[must_use]
pub const fn is_private_network_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_private_network_ipv4(v4),
        std::net::IpAddr::V6(v6) => {
            v6.is_unique_local()
                || match v6.to_ipv4_mapped() {
                    Some(v4) => is_private_network_ipv4(v4),
                    None => false,
                }
        }
    }
}

const fn is_private_network_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_private() || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
}

// Vérification uniquement structurelle. Placement, TLS, DNS et autorisation sont serveur.
fn endpoint_shape(s: &str) -> bool {
    if !s.is_ascii()
        || s.len() > 2048
        || s.bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'\\')
        || s.contains(['?', '#'])
    {
        return false;
    }
    let Some(rest) = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
    else {
        return false;
    };
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let mut path_bytes = path.bytes();
    while let Some(byte) = path_bytes.next() {
        if byte == b'%'
            && !(path_bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
                && path_bytes.next().is_some_and(|b| b.is_ascii_hexdigit()))
        {
            return false;
        }
    }
    Url::parse(s).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.port() != Some(0)
            && !match url.host() {
                Some(url::Host::Ipv4(ip)) => is_forbidden_remote_ip(std::net::IpAddr::V4(ip)),
                Some(url::Host::Ipv6(ip)) => is_forbidden_remote_ip(std::net::IpAddr::V6(ip)),
                Some(url::Host::Domain(_)) | None => false,
            }
            && (url.scheme() == "https"
                || match url.host() {
                    Some(url::Host::Domain(name)) => name == "localhost",
                    Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                    Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                    None => false,
                })
    })
}

fn is_valid_http_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Retourne `true` si le nom d'en-tête HTTP est interdit dans `extra_headers`
/// (secrets, authentification, framing HTTP, en-têtes hop-by-hop ou spoofing proxy).
#[must_use]
pub fn is_forbidden_extra_header_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "x-goog-api-key"
            | "api-key"
            | "x-auth-token"
            | "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "upgrade"
            | "te"
            | "trailer"
            | "forwarded"
            | "via"
            | "x-real-ip"
    ) || lower.starts_with("x-forwarded-")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("api-key")
        || lower.contains("apikey")
        || lower.contains("password")
}

fn is_valid_extra_header_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.is_ascii()
        && !value
            .bytes()
            .any(|b| b == b'\r' || b == b'\n' || b == 0 || b < 0x20 || b == 0x7f)
}

fn is_valid_tls_path(path: &str) -> bool {
    !path.trim().is_empty()
        && path.len() <= 1024
        && !path.chars().any(char::is_control)
        && !path.contains('\0')
}

fn endpoint_is_loopback(endpoint: &str) -> bool {
    Url::parse(endpoint).is_ok_and(|url| match url.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    })
}

fn derive_default_placement_class(
    provider: ProviderKind,
    endpoint: &str,
    locality: DataLocality,
) -> PlacementClass {
    if locality == DataLocality::LocalOnly {
        return PlacementClass::LocalLoopback;
    }
    if provider.is_external_cloud_provider() {
        return PlacementClass::ExternalCloud;
    }
    if endpoint_is_loopback(endpoint) && provider.is_local_engine_family() {
        return PlacementClass::LocalLoopback;
    }
    if provider.supports_self_hosted_private() {
        return PlacementClass::SelfHostedPrivate;
    }
    PlacementClass::ExternalCloud
}

fn validate_pricing(
    pricing: &ProviderPricing,
    provider: ProviderKind,
    placement: PlacementClass,
) -> Result<(), ProviderProfilePayloadError> {
    match pricing {
        ProviderPricing::NoneLocal
            if provider.is_external_cloud_provider()
                || placement == PlacementClass::ExternalCloud =>
        {
            Err(ProviderProfilePayloadError::InvalidLimits)
        }
        ProviderPricing::Catalog {
            catalog_id,
            catalog_version,
            ..
        } if !bounded_text(catalog_id, 256) || !bounded_text(catalog_version, 256) => {
            Err(ProviderProfilePayloadError::InvalidReference)
        }
        ProviderPricing::NoneLocal | ProviderPricing::Catalog { .. } => Ok(()),
        ProviderPricing::UserImport { entry, .. } | ProviderPricing::UserDeclared { entry, .. } => {
            if entry.currency.len() != 3
                || !entry.currency.bytes().all(|b| b.is_ascii_uppercase())
                || entry.observed_at_ms > entry.valid_until_ms
                || entry.valid_until_ms > MAX_EXACT_INTEGER
                || [
                    entry.input_micros_per_million,
                    entry.cached_input_micros_per_million,
                    entry.cache_write_micros_per_million,
                    entry.output_micros_per_million,
                ]
                .into_iter()
                .flatten()
                .any(|n| n > MAX_EXACT_INTEGER)
                || entry
                    .source_url
                    .as_ref()
                    .is_some_and(|s| !endpoint_shape(s))
            {
                Err(ProviderProfilePayloadError::InvalidLimits)
            } else {
                Ok(())
            }
        }
    }
}

fn validate_tls_config(tls: &ProviderTlsConfig) -> Result<(), ProviderProfilePayloadError> {
    if let Some(ca) = &tls.ca_cert_file
        && !is_valid_tls_path(ca)
    {
        return Err(ProviderProfilePayloadError::InvalidReference);
    }
    match (&tls.client_cert_file, &tls.client_key_file) {
        (Some(cert), Some(key)) => {
            if !is_valid_tls_path(cert) || !is_valid_tls_path(key) {
                return Err(ProviderProfilePayloadError::InvalidReference);
            }
        }
        (None, None) => {}
        (Some(_), None) | (None, Some(_)) => {
            return Err(ProviderProfilePayloadError::InvalidAuthentication);
        }
    }
    Ok(())
}

const fn is_compatible_provider_dialect(
    provider: ProviderKind,
    dialect: ProviderDialectKind,
) -> bool {
    matches!(
        (provider, dialect),
        (ProviderKind::Openai, ProviderDialectKind::OpenaiResponses)
            | (
                ProviderKind::Anthropic | ProviderKind::AnthropicCompatible,
                ProviderDialectKind::AnthropicMessages
            )
            | (
                ProviderKind::GoogleGemini | ProviderKind::GoogleVertex,
                ProviderDialectKind::GoogleGeminiNative
                    | ProviderDialectKind::OpenaiChatCompletions
            )
            | (ProviderKind::Ollama, ProviderDialectKind::OllamaChat)
            | (
                ProviderKind::Lmstudio
                    | ProviderKind::LlamaCpp
                    | ProviderKind::Mlx
                    | ProviderKind::Vllm
                    | ProviderKind::Sglang
                    | ProviderKind::Tgi
                    | ProviderKind::Litellm
                    | ProviderKind::Openrouter
                    | ProviderKind::Mistral
                    | ProviderKind::Ramalama
                    | ProviderKind::Localai
                    | ProviderKind::Jan,
                ProviderDialectKind::OpenaiChatCompletions
            )
            | (
                ProviderKind::Vllm
                    | ProviderKind::Sglang
                    | ProviderKind::Litellm
                    | ProviderKind::Openrouter
                    | ProviderKind::OpenaiCompatible
                    | ProviderKind::AifmRelay,
                ProviderDialectKind::OpenaiResponses | ProviderDialectKind::OpenaiChatCompletions
            )
            | (
                ProviderKind::Litellm | ProviderKind::AifmRelay,
                ProviderDialectKind::AnthropicMessages | ProviderDialectKind::GoogleGeminiNative
            )
    )
}

fn validate_extra_headers(
    headers: &BTreeMap<String, String>,
) -> Result<(), ProviderProfilePayloadError> {
    if headers.len() > MAX_EXTRA_HEADERS {
        return Err(ProviderProfilePayloadError::InvalidLimits);
    }
    for (name, value) in headers {
        if !is_valid_http_header_name(name)
            || is_forbidden_extra_header_name(name)
            || !is_valid_extra_header_value(value)
        {
            return Err(ProviderProfilePayloadError::InvalidAuthentication);
        }
    }
    Ok(())
}

impl TryFrom<RawProviderProfile> for SetProviderProfilePayload {
    type Error = ProviderProfilePayloadError;

    fn try_from(raw: RawProviderProfile) -> Result<Self, Self::Error> {
        if !is_compatible_provider_dialect(raw.provider_kind, raw.dialect.kind)
            || !(1..=MAX_EXACT_INTEGER).contains(&raw.dialect.version)
        {
            return Err(ProviderProfilePayloadError::InvalidDialect);
        }
        if !endpoint_shape(&raw.endpoint) || !bounded_text(&raw.model, 256) {
            return Err(ProviderProfilePayloadError::InvalidReference);
        }
        let effective_placement = raw.placement_class.unwrap_or_else(|| {
            derive_default_placement_class(raw.provider_kind, &raw.endpoint, raw.locality)
        });
        let is_loopback = endpoint_is_loopback(&raw.endpoint);
        if (raw.locality == DataLocality::LocalOnly
            && (effective_placement != PlacementClass::LocalLoopback || !is_loopback))
            || (effective_placement == PlacementClass::LocalLoopback && !is_loopback)
            || (raw.endpoint.starts_with("http://")
                && effective_placement != PlacementClass::LocalLoopback)
            || (effective_placement == PlacementClass::SelfHostedPrivate
                && !raw.provider_kind.supports_self_hosted_private())
        {
            return Err(ProviderProfilePayloadError::InvalidReference);
        }
        match &raw.auth {
            ProviderAuthentication::SecretRef { secret_ref }
                if !bounded_text(secret_ref.as_opaque_str(), 256) =>
            {
                return Err(ProviderProfilePayloadError::InvalidAuthentication);
            }
            ProviderAuthentication::CustomHeader {
                header_name,
                secret_ref,
            } if !is_valid_http_header_name(header_name)
                || !bounded_text(secret_ref.as_opaque_str(), 256) =>
            {
                return Err(ProviderProfilePayloadError::InvalidAuthentication);
            }
            ProviderAuthentication::None
                if raw.provider_kind.is_external_cloud_provider()
                    || effective_placement == PlacementClass::ExternalCloud =>
            {
                return Err(ProviderProfilePayloadError::InvalidAuthentication);
            }
            _ => {}
        }
        if let Some(tls) = &raw.tls {
            validate_tls_config(tls)?;
        }
        validate_extra_headers(&raw.extra_headers)?;
        if raw.enable_thinking.is_some()
            && (raw.dialect.kind != ProviderDialectKind::OpenaiChatCompletions
                || raw.provider_kind.is_external_cloud_provider()
                || effective_placement == PlacementClass::ExternalCloud)
        {
            return Err(ProviderProfilePayloadError::InvalidDialect);
        }
        let limits = &raw.limits;
        if [
            limits.max_inflight,
            limits.connect_timeout_ms,
            limits.queue_timeout_ms,
            limits.load_timeout_ms,
            limits.first_token_timeout_ms,
            limits.generation_timeout_ms,
        ]
        .iter()
        .any(|v| !(1..=MAX_EXACT_INTEGER).contains(v))
        {
            return Err(ProviderProfilePayloadError::InvalidLimits);
        }
        let mut seen = HashSet::new();
        if raw.declared_capabilities.len() > 64
            || raw
                .declared_capabilities
                .iter()
                .any(|c| !bounded_text(c, 256) || !seen.insert(c))
        {
            return Err(ProviderProfilePayloadError::InvalidReference);
        }
        validate_pricing(&raw.pricing, raw.provider_kind, effective_placement)?;
        let tls = raw.tls.filter(|cfg| !cfg.is_empty());
        Ok(Self {
            provider_kind: raw.provider_kind,
            dialect: raw.dialect,
            endpoint: raw.endpoint,
            model: raw.model,
            locality: raw.locality,
            server_management: raw.server_management,
            auth: raw.auth,
            limits: raw.limits,
            declared_capabilities: raw.declared_capabilities,
            pricing: raw.pricing,
            placement_class: raw.placement_class,
            tls,
            extra_headers: raw.extra_headers,
            enable_thinking: raw.enable_thinking,
        })
    }
}

impl SetProviderProfilePayload {
    /// Dérive la destination avec la canonicalisation existante, sans I/O.
    /// Le payload et son digest d'origine restent inchangés.
    /// # Errors
    /// Refuse une URL dont les parties requises ne sont pas disponibles.
    pub fn endpoint_destination(
        &self,
    ) -> Result<ProviderEndpointDestination, ProviderProfilePayloadError> {
        let normalized = self.with_normalized_endpoint()?;
        let endpoint = Url::parse(normalized.endpoint())
            .map_err(|_| ProviderProfilePayloadError::InvalidReference)?;
        let host = match endpoint.host() {
            Some(url::Host::Domain(host)) => host.to_owned(),
            Some(url::Host::Ipv4(address)) => address.to_string(),
            Some(url::Host::Ipv6(address)) => address.to_string(),
            None => return Err(ProviderProfilePayloadError::InvalidReference),
        };
        let port = endpoint
            .port_or_known_default()
            .filter(|port| *port != 0)
            .ok_or(ProviderProfilePayloadError::InvalidReference)?;
        Ok(ProviderEndpointDestination {
            normalized_endpoint: endpoint.to_string(),
            scheme: endpoint.scheme().to_owned(),
            host,
            port,
        })
    }

    /// Produit une copie dont seul l'endpoint est normalisé suivant `Url`.
    /// Le décodage et le digest de l'enveloppe d'origine restent inchangés.
    /// Aucune résolution DNS, connexion ou preuve de placement n'est effectuée.
    /// # Errors
    /// Refuse une URL invalide ; les interdits structurels restent ceux du DTO.
    pub fn with_normalized_endpoint(&self) -> Result<Self, ProviderProfilePayloadError> {
        let endpoint = Url::parse(&self.endpoint)
            .map_err(|_| ProviderProfilePayloadError::InvalidReference)?;
        let mut normalized = self.clone();
        normalized.endpoint = endpoint.to_string();
        Ok(normalized)
    }

    /// Fournisseur déclaré.
    #[must_use]
    pub const fn provider_kind(&self) -> ProviderKind {
        self.provider_kind
    }
    /// Dialecte déclaré.
    #[must_use]
    pub const fn dialect(&self) -> &ProviderDialect {
        &self.dialect
    }
    /// Endpoint déclaré, non preuve de destination ou de placement.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
    /// Identifiant de modèle déclaré.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }
    /// Localité demandée.
    #[must_use]
    pub const fn locality(&self) -> DataLocality {
        self.locality
    }
    /// Mode de gestion déclaré.
    #[must_use]
    pub const fn server_management(&self) -> ProviderServerManagement {
        self.server_management
    }
    /// Authentification déclarée.
    #[must_use]
    pub const fn auth(&self) -> &ProviderAuthentication {
        &self.auth
    }
    /// Limites demandées.
    #[must_use]
    pub const fn limits(&self) -> &ProviderProfileLimits {
        &self.limits
    }
    /// Capacités déclarées ; aucune n'est observée ici.
    #[must_use]
    pub fn declared_capabilities(&self) -> &[String] {
        &self.declared_capabilities
    }
    /// Source de tarif déclarée.
    #[must_use]
    pub const fn pricing(&self) -> &ProviderPricing {
        &self.pricing
    }
    /// Classe de placement explicitement déclarée, si présente (ADR-28).
    #[must_use]
    pub const fn placement_class(&self) -> Option<PlacementClass> {
        self.placement_class
    }
    /// Classe de placement effective dérivée du profil (`local_loopback`, `self_hosted_private`,
    /// `external_cloud`), utilisée pour les garde-fous de souveraineté et de fallback (ADR-28).
    #[must_use]
    pub fn effective_placement_class(&self) -> PlacementClass {
        self.placement_class.unwrap_or_else(|| {
            derive_default_placement_class(self.provider_kind, &self.endpoint, self.locality)
        })
    }
    /// Configuration TLS/mTLS optionnelle (CA PEM privée et/ou certificat client).
    #[must_use]
    pub const fn tls(&self) -> Option<&ProviderTlsConfig> {
        self.tls.as_ref()
    }
    /// En-têtes HTTP non-secrets optionnels (ex. `HTTP-Referer`, `X-Title`).
    #[must_use]
    pub const fn extra_headers(&self) -> &BTreeMap<String, String> {
        &self.extra_headers
    }
    /// Préférence explicite `chat_template_kwargs.enable_thinking` (`openai_chat_completions` non-cloud).
    #[must_use]
    pub const fn enable_thinking(&self) -> Option<bool> {
        self.enable_thinking
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    #[test]
    fn opus_190_is_forbidden_remote_ip_blocks_nat64_6to4_siit_reserved_and_cloud_imds() {
        for forbidden in [
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "fe80::1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b::7f00:1",
            "64:ff9b:1::a9fe:a9fe",
            "2002:a9fe:a9fe::1",
            "2002:7f00:1::1",
            "::ffff:0:a9fe:a9fe",
            "fec0::1",
            "fd00:ec2::254",
            "fd20:ce::254",
            "100.100.100.200",
            "0.1.2.3",
            "240.0.0.1",
        ] {
            let ip: IpAddr = forbidden.parse().expect("valid test ip");
            assert!(
                is_forbidden_remote_ip(ip),
                "OPUS-190 : l'adresse {forbidden} doit être interdite par is_forbidden_remote_ip"
            );
        }
        assert!(
            is_loopback_ip("64:ff9b::7f00:1".parse().expect("nat64 loopback")),
            "OPUS-190 : 64:ff9b::7f00:1 doit être reconnu comme loopback"
        );
        for allowed in [
            "10.0.0.5",
            "172.16.0.1",
            "192.168.1.10",
            "100.64.0.1",
            "fd12:3456::1",
            "8.8.8.8",
            "2606:4700::1111",
            "64:ff9b::0808:0808",
        ] {
            let ip: IpAddr = allowed.parse().expect("valid allowed ip");
            assert!(
                !is_forbidden_remote_ip(ip),
                "OPUS-190 : l'adresse légitime {allowed} ne doit pas être interdite"
            );
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "Covers allow/deny matrix and remote_probe_body_with_thinking parity"
    )]
    fn t_m88_02_enable_thinking_requires_non_cloud_chat_completions() {
        let base = |provider_kind: &str,
                    dialect: &str,
                    endpoint: &str,
                    placement: &str,
                    enable: serde_json::Value| {
            serde_json::json!({
                "provider_kind": provider_kind,
                "dialect": { "kind": dialect, "version": 1 },
                "endpoint": endpoint,
                "model": "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
                "locality": "approved_remote",
                "placement_class": placement,
                "server_management": "user_managed",
                "auth": if placement == "external_cloud" {
                    serde_json::json!({ "kind": "secret_ref", "secret_ref": "os-secret:unleash/test" })
                } else {
                    serde_json::json!({ "kind": "none" })
                },
                "limits": {
                    "max_inflight": 2,
                    "connect_timeout_ms": 2000,
                    "queue_timeout_ms": 1000,
                    "load_timeout_ms": 10000,
                    "first_token_timeout_ms": 30000,
                    "generation_timeout_ms": 60000
                },
                "declared_capabilities": ["text"],
                "pricing": { "kind": "user_declared", "entry": {
                    "currency": "USD",
                    "input_micros_per_million": 0,
                    "cached_input_micros_per_million": null,
                    "cache_write_micros_per_million": null,
                    "output_micros_per_million": 0,
                    "observed_at_ms": 1_700_000_000_000_u64,
                    "valid_until_ms": 4_102_444_800_000_u64,
                    "source_url": null
                }, "stale_policy": "warn" },
                "enable_thinking": enable
            })
        };

        let ok_llama: SetProviderProfilePayload = serde_json::from_value(base(
            "llama_cpp",
            "openai_chat_completions",
            "https://local-llm.ovtp-local-llm.svc.cluster.local:8443/v1",
            "self_hosted_private",
            serde_json::json!(false),
        ))
        .expect("self-hosted llama_cpp with enable_thinking=false must deserialize");
        let serialized = serde_json::to_value(&ok_llama).expect("serialize");
        assert_eq!(
            serialized.get("enable_thinking"),
            Some(&serde_json::json!(false))
        );

        let ok_compat: SetProviderProfilePayload = serde_json::from_value(base(
            "openai_compatible",
            "openai_chat_completions",
            "https://local-llm.ovtp-local-llm.svc.cluster.local:8443/v1",
            "self_hosted_private",
            serde_json::json!(true),
        ))
        .expect("self-hosted openai_compatible with enable_thinking=true must deserialize");
        assert_eq!(
            serde_json::to_value(&ok_compat)
                .expect("serialize")
                .get("enable_thinking"),
            Some(&serde_json::json!(true))
        );

        // External cloud and non-chat-completions dialects MUST fail closed.
        for (pk, dial, ep, pl) in [
            (
                "openai",
                "openai_responses",
                "https://api.openai.com/v1",
                "external_cloud",
            ),
            (
                "openrouter",
                "openai_chat_completions",
                "https://openrouter.ai/api/v1",
                "external_cloud",
            ),
            (
                "openai_compatible",
                "openai_chat_completions",
                "https://llm.example.com/v1",
                "external_cloud",
            ),
            (
                "openai_compatible",
                "openai_responses",
                "https://llm.internal/v1",
                "self_hosted_private",
            ),
            (
                "anthropic_compatible",
                "anthropic_messages",
                "https://llm.internal/v1",
                "self_hosted_private",
            ),
        ] {
            let err = serde_json::from_value::<SetProviderProfilePayload>(base(
                pk,
                dial,
                ep,
                pl,
                serde_json::json!(false),
            ));
            assert!(
                err.is_err(),
                "enable_thinking MUST be rejected for ({pk}, {dial}, {pl})"
            );
        }

        // Omitting enable_thinking keeps serialized JSON byte-compatible (key omitted).
        let mut omitted = base(
            "openai_compatible",
            "openai_chat_completions",
            "https://llm.internal/v1",
            "self_hosted_private",
            serde_json::json!(false),
        );
        omitted
            .as_object_mut()
            .expect("obj")
            .remove("enable_thinking");
        let parsed_omitted: SetProviderProfilePayload =
            serde_json::from_value(omitted).expect("omitted must deserialize");
        assert!(
            serde_json::to_value(&parsed_omitted)
                .expect("serialize")
                .get("enable_thinking")
                .is_none()
        );
        assert_eq!(parsed_omitted.enable_thinking(), None);
        assert_eq!(ok_llama.enable_thinking(), Some(false));
        assert_eq!(ok_compat.enable_thinking(), Some(true));

        let probe_default = crate::provider_probe::remote_probe_body(
            RemoteProbeDialect::OpenaiChatCompletions,
            "m",
            "hi",
            16,
        );
        assert_eq!(
            probe_default,
            crate::provider_probe::remote_probe_body_with_thinking(
                RemoteProbeDialect::OpenaiChatCompletions,
                "m",
                "hi",
                16,
                None,
            )
        );
        let probe_off = crate::provider_probe::remote_probe_body_with_thinking(
            RemoteProbeDialect::OpenaiChatCompletions,
            "m",
            "hi",
            16,
            Some(false),
        );
        assert_eq!(
            probe_off.get("chat_template_kwargs"),
            Some(&serde_json::json!({ "enable_thinking": false }))
        );
        let probe_resp = crate::provider_probe::remote_probe_body_with_thinking(
            RemoteProbeDialect::OpenaiResponses,
            "m",
            "hi",
            16,
            Some(false),
        );
        assert!(probe_resp.get("chat_template_kwargs").is_none());
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Closed, canonical data for passive provider inventory (Ollama `/api/tags`, `OpenAI`-compatible
//! `/v1/models` and prefixed routes, native Google Gemini `/v1beta/models`).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use unleash_domain::{DataLocality, SecretRef, Sha256Digest};

use crate::{PlacementClass, ProtocolError, ProviderTlsConfig, canonical_sha256};

/// Maximum size of the canonical native fact.
pub const MAX_INVENTORY_FACT_BYTES: usize = 16_384;
/// Maximum size of the decoded response and canonical list.
pub const MAX_INVENTORY_LIST_BYTES: usize = 1_048_576;

/// Native list, including an explicitly empty list. It asserts no capability,
/// placement, model readiness or identity of weights beyond the observed fields.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OllamaInventory {
    /// Models actually returned by the list endpoint.
    pub models: Vec<OllamaListedModel>,
}

impl fmt::Debug for OllamaInventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OllamaInventory")
            .field("model_count", &self.models.len())
            .finish_non_exhaustive()
    }
}

/// Native declarations are retained as observed; missing metadata stays absent.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OllamaListedModel {
    /// Native model name, not a qualified identity.
    pub name: String,
    /// Native alias if present.
    pub model: Option<String>,
    /// Timestamp supplied by the backend, without fabrication or conversion.
    pub modified_at: Option<String>,
    /// Size supplied by the backend.
    pub size: Option<u64>,
    /// Opaque digest declared by the backend, not a locally verified weights hash.
    pub digest: Option<String>,
    /// Native details if supplied.
    pub details: Option<OllamaModelDetails>,
}

impl fmt::Debug for OllamaListedModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OllamaListedModel").finish_non_exhaustive()
    }
}

/// Details reported by `/api/tags`, distinct from tested capabilities.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OllamaModelDetails {
    /// Declared format.
    pub format: Option<String>,
    /// Declared primary family.
    pub family: Option<String>,
    /// Declared families.
    pub families: Option<Vec<String>>,
    /// Declared parameter-size label.
    pub parameter_size: Option<String>,
    /// Declared quantization label.
    pub quantization_level: Option<String>,
}

impl fmt::Debug for OllamaModelDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OllamaModelDetails").finish_non_exhaustive()
    }
}

/// Inventaire passif `GET /v1/models` pour serveurs compatibles `OpenAI` (locaux et auto-hébergés,
/// ADR-28). Ne prouve aucune capacité d'outils ou de sortie structurée avant probe dédié.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct OpenAiModelsInventory {
    /// Liste des modèles retournés par le serveur (`data`).
    #[serde(default)]
    pub data: Vec<OpenAiListedModel>,
}

impl fmt::Debug for OpenAiModelsInventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiModelsInventory")
            .field("model_count", &self.data.len())
            .finish_non_exhaustive()
    }
}

/// Entrée individuelle d'un inventaire `GET /v1/models`.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct OpenAiListedModel {
    /// Identifiant exact du modèle tel qu'exposé par le serveur.
    pub id: String,
    /// Propriétaire / éditeur déclaré, si présent.
    #[serde(default)]
    pub owned_by: Option<String>,
    /// Horodatage Unix de création déclaré, si présent.
    #[serde(default)]
    pub created: Option<u64>,
}

impl fmt::Debug for OpenAiListedModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiListedModel")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Inventaire passif natif Google Gemini `GET /v1beta/models` (ADR-28).
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct GeminiModelsInventory {
    /// Liste des modèles retournés par Google AI / Vertex (`models`).
    #[serde(default)]
    pub models: Vec<GeminiListedModel>,
    /// Jeton de pagination suivant éventuel.
    #[serde(default, rename = "nextPageToken")]
    pub next_page_token: Option<String>,
}

impl fmt::Debug for GeminiModelsInventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiModelsInventory")
            .field("model_count", &self.models.len())
            .finish_non_exhaustive()
    }
}

/// Entrée individuelle d'un inventaire `GET /v1beta/models`.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct GeminiListedModel {
    /// Nom ressource complet (`models/gemini-...`).
    pub name: String,
    /// Libellé humain déclaré, si présent.
    #[serde(default, rename = "displayName")]
    pub display_name: Option<String>,
    /// Version déclarée, si présente.
    #[serde(default)]
    pub version: Option<String>,
    /// Limite de tokens d'entrée déclarée, si présente.
    #[serde(default, rename = "inputTokenLimit")]
    pub input_token_limit: Option<u64>,
    /// Limite de tokens de sortie déclarée, si présente.
    #[serde(default, rename = "outputTokenLimit")]
    pub output_token_limit: Option<u64>,
    /// Méthodes de génération supportées (`generateContent`, `streamGenerateContent`, etc.).
    #[serde(default, rename = "supportedGenerationMethods")]
    pub supported_generation_methods: Vec<String>,
}

impl GeminiListedModel {
    /// Identifiant court sans le préfixe `models/`.
    #[must_use]
    pub fn short_id(&self) -> &str {
        self.name.strip_prefix("models/").unwrap_or(&self.name)
    }
}

impl fmt::Debug for GeminiListedModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiListedModel")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl OpenAiModelsInventory {
    /// Projette un inventaire `GET .../models` compatible `OpenAI` dans la forme canonique
    /// fermée sans inventer aucune taille, empreinte de poids ou capacité testée (`F-FUNC-04a`).
    #[must_use]
    pub fn into_canonical_inventory(self) -> OllamaInventory {
        OllamaInventory {
            models: self
                .data
                .into_iter()
                .map(|entry| OllamaListedModel {
                    name: entry.id,
                    model: None,
                    modified_at: None,
                    size: None,
                    digest: None,
                    details: entry.owned_by.map(|owner| OllamaModelDetails {
                        format: None,
                        family: Some(owner),
                        families: None,
                        parameter_size: None,
                        quantization_level: None,
                    }),
                })
                .collect(),
        }
    }
}

impl GeminiModelsInventory {
    /// Projette un inventaire natif Google Gemini `GET .../v1beta/models` dans la forme canonique
    /// fermée (`name` = identifiant court sans `models/`, `model` = ressource complète) sans
    /// inventer de métadonnées absentes (`F-FUNC-04a`).
    #[must_use]
    pub fn into_canonical_inventory(self) -> OllamaInventory {
        OllamaInventory {
            models: self
                .models
                .into_iter()
                .map(|entry| {
                    let short = entry.short_id().to_owned();
                    let families = (!entry.supported_generation_methods.is_empty())
                        .then_some(entry.supported_generation_methods);
                    let details = (entry.display_name.is_some()
                        || entry.version.is_some()
                        || families.is_some())
                    .then_some(OllamaModelDetails {
                        format: entry.version,
                        family: entry.display_name,
                        families,
                        parameter_size: None,
                        quantization_level: None,
                    });
                    OllamaListedModel {
                        name: short,
                        model: Some(entry.name),
                        modified_at: None,
                        size: None,
                        digest: None,
                        details,
                    }
                })
                .collect(),
        }
    }
}

/// Dialecte d'une sonde d'inventaire passif étendu (`F-FUNC-04a`, `ADR-28`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ExtendedInventoryDialect {
    /// Inventaire `GET .../models` compatible `OpenAI` (local, auto-hébergé, `OpenRouter`, cloud).
    OpenAiModels,
    /// Inventaire natif Google Gemini `GET .../v1beta/models` (en-tête `x-goog-api-key` ou `Bearer` Vertex).
    GoogleGeminiModels,
}

impl ExtendedInventoryDialect {
    /// Nom canonique `snake_case`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiModels => "openai_models",
            Self::GoogleGeminiModels => "google_gemini_models",
        }
    }
}

/// Liaison d'authentification d'une requête d'inventaire passif étendu ; jamais de secret en clair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtendedInventoryAuthBinding<'a> {
    /// Sans authentification (`local_loopback` ou `self_hosted_private` uniquement).
    None,
    /// Jeton résolu transmis via `Authorization: Bearer <secret>`.
    Bearer(&'a SecretRef),
    /// Clé API Google AI Studio transmise exclusivement via `x-goog-api-key: <secret>`.
    GoogleApiKey(&'a SecretRef),
    /// Secret transmis dans un en-tête HTTP explicite (`ProviderAuthentication::CustomHeader`).
    CustomHeader {
        /// Nom exact de l'en-tête HTTP.
        header_name: &'a str,
        /// Référence opaque au coffre.
        secret_ref: &'a SecretRef,
    },
}

/// Entrées canoniques d'empreinte pour une requête d'inventaire passif étendu (`F-FUNC-04a`).
/// Source unique de vérité partagée entre `unleash-store` et `unleash-model-router`.
pub struct ExtendedInventoryDigestInput<'a> {
    /// Dialecte d'inventaire.
    pub dialect: ExtendedInventoryDialect,
    /// URL exacte résolue de la requête `GET`.
    pub endpoint: &'a str,
    /// Classe de placement effective.
    pub placement: PlacementClass,
    /// Contrainte de localité demandée.
    pub locality: DataLocality,
    /// Identifiant du profil configuré.
    pub profile_id: &'a str,
    /// Version exacte du profil configuré.
    pub profile_version: u64,
    /// Empreinte canonique de la configuration du profil.
    pub profile_digest: Sha256Digest,
    /// Liaison d'authentification opaque.
    pub auth: ExtendedInventoryAuthBinding<'a>,
    /// Configuration TLS/mTLS optionnelle (chemins PEM uniquement, zéro octet de clé).
    pub tls: Option<&'a ProviderTlsConfig>,
    /// En-têtes non-secrets optionnels.
    pub extra_headers: &'a BTreeMap<String, String>,
    /// Délai de connexion TCP/TLS en millisecondes.
    pub connect_timeout_ms: u64,
    /// Délai global d'échange en millisecondes.
    pub timeout_ms: u64,
    /// Plafond de réponse en octets.
    pub max_response_bytes: u64,
}

impl fmt::Debug for ExtendedInventoryDigestInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtendedInventoryDigestInput")
            .field("dialect", &self.dialect)
            .field("placement", &self.placement)
            .field("locality", &self.locality)
            .finish_non_exhaustive()
    }
}

/// Vérifie qu'un chemin HTTP d'inventaire étendu ne contient aucune traversée ni caractère de contrôle
/// et cible une route `/models` (ou `/v1beta/models`) sûre.
#[must_use]
pub fn is_safe_inventory_path(path: &str, dialect: ExtendedInventoryDialect) -> bool {
    if !path.starts_with('/')
        || path.contains("..")
        || path.contains("//")
        || path.contains('\\')
        || path
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    match dialect {
        ExtendedInventoryDialect::OpenAiModels => path == "/models" || path.ends_with("/models"),
        ExtendedInventoryDialect::GoogleGeminiModels => {
            path == "/v1beta/models" || path.ends_with("/models")
        }
    }
}

/// Vérifie qu'une URL d'inventaire passif étendu est bien formée, sans userinfo/query/fragment,
/// avec une route `/models` (ou `/v1beta/models`) sûre, et retourne sa représentation normalisée.
#[must_use]
pub fn normalize_and_validate_inventory_url(
    endpoint: &str,
    dialect: ExtendedInventoryDialect,
) -> Option<String> {
    let parsed = url::Url::parse(endpoint).ok()?;
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !matches!(parsed.scheme(), "http" | "https")
        || !is_safe_inventory_path(parsed.path(), dialect)
    {
        return None;
    }
    Some(parsed.to_string())
}

/// Calcule l'empreinte canonique `unleash.extended_inventory.v1` d'une sonde d'inventaire étendue.
///
/// # Errors
/// Retourne [`ProtocolError`] si la sérialisation canonique JCS échoue.
pub fn extended_inventory_request_digest(
    input: &ExtendedInventoryDigestInput<'_>,
) -> Result<Sha256Digest, ProtocolError> {
    let (auth_kind, auth_header_name, secret_ref_digest) = match input.auth {
        ExtendedInventoryAuthBinding::None => ("none", None, None),
        ExtendedInventoryAuthBinding::Bearer(secret_ref) => (
            "bearer",
            None,
            Some(Sha256Digest::from_bytes(
                secret_ref.as_opaque_str().as_bytes(),
            )),
        ),
        ExtendedInventoryAuthBinding::GoogleApiKey(secret_ref) => (
            "google_api_key",
            Some("x-goog-api-key"),
            Some(Sha256Digest::from_bytes(
                secret_ref.as_opaque_str().as_bytes(),
            )),
        ),
        ExtendedInventoryAuthBinding::CustomHeader {
            header_name,
            secret_ref,
        } => (
            "custom_header",
            Some(header_name),
            Some(Sha256Digest::from_bytes(
                secret_ref.as_opaque_str().as_bytes(),
            )),
        ),
    };
    let tls_config_digest = input
        .tls
        .filter(|cfg| !cfg.is_empty())
        .map(canonical_sha256)
        .transpose()?;
    let extra_headers_digest = (!input.extra_headers.is_empty())
        .then(|| canonical_sha256(input.extra_headers))
        .transpose()?;
    canonical_sha256(&serde_json::json!({
        "schema": "unleash.extended_inventory.v1",
        "method": "GET",
        "dialect": input.dialect.as_str(),
        "endpoint": input.endpoint,
        "placement": input.placement.as_str(),
        "locality": input.locality,
        "profile_id": input.profile_id,
        "profile_version": input.profile_version,
        "profile_digest": input.profile_digest,
        "auth_kind": auth_kind,
        "auth_header_name": auth_header_name,
        "secret_ref_digest": secret_ref_digest,
        "tls_config_digest": tls_config_digest,
        "extra_headers_digest": extra_headers_digest,
        "connect_timeout_ms": input.connect_timeout_ms,
        "timeout_ms": input.timeout_ms,
        "max_response_bytes": input.max_response_bytes,
        "request_body_bytes": 0,
        "redirects": false,
        "retries": 0,
    }))
}

//! Closed, canonical data for passive Ollama inventory.

use std::fmt;

use serde::{Deserialize, Serialize};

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

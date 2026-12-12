// SPDX-License-Identifier: Apache-2.0
//! Catalogue embarqué versionné et presets fournisseurs (ADR-11 Q-14, ADR-17, ADR-28).
//!
//! - Fournit un `ModelCatalogSnapshot` versionné par release, avec empreintes SHA-256 canoniques
//!   RFC 8785 (catalogue global et par entrée) utilisables dans `ProviderPricing::Catalog`.
//! - Ne bloque **jamais** la déclaration d'un `model_id` arbitraire (modèle Gemini preview/daté,
//!   modèle GGUF/MLX/vLLM maison ou LoRA fine-tuné) : le catalogue enrichit les métadonnées,
//!   capacités déclarées et tarifs connus sans liste blanche fermée.
//! - Aucune récupération réseau automatique : tout import externe demeure explicite.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::Sha256Digest;
use unleash_protocol::{
    InlineProviderPrice, PlacementClass, ProviderDialectKind, ProviderKind, canonical_sha256,
};

/// Identifiant canonique du catalogue embarqué de la release Unleash.
pub const EMBEDDED_CATALOG_ID: &str = "ovpt.unleash.catalog";
/// Version canonique du catalogue embarqué ADR-28.
pub const EMBEDDED_CATALOG_VERSION: &str = "2026.12.adr28.v1";
/// Date de publication du catalogue embarqué (2026-12-07T00:00:00Z en ms UTC).
pub const EMBEDDED_CATALOG_PUBLISHED_AT_MS: u64 = 1_796_601_600_000;
/// Date de validité par défaut (90 jours, conformément à ADR-11 / Q-14).
pub const EMBEDDED_CATALOG_VALID_UNTIL_MS: u64 = 1_804_377_600_000;

/// Preset déclaratif d'un fournisseur (défauts recommandés pour CLI, TUI, GUI et Web).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderPresetSpec {
    /// Identifiant canonique du fournisseur.
    pub provider_kind: ProviderKind,
    /// Libellé humain court.
    pub label: &'static str,
    /// Dialecte filaire par défaut.
    pub default_dialect: ProviderDialectKind,
    /// Classe de placement par défaut.
    pub default_placement: PlacementClass,
    /// Endpoint par défaut recommandé.
    pub default_endpoint: &'static str,
    /// Concurrence maximale par défaut (`1` pour local mono-GPU, relevable sur self-hosted/cloud).
    pub default_max_inflight: u64,
    /// Indique si une authentification par secret est requise par défaut.
    pub requires_auth_by_default: bool,
    /// Indique si le fournisseur accepte des identifiants de modèles libres (toujours `true` sous ADR-28).
    pub allows_custom_model_id: bool,
    /// Exemples de modèles recommandés (non limitatifs).
    pub suggested_models: &'static [&'static str],
}

/// Entrée versionnée du catalogue de modèles embarqué.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalogEntry {
    /// Fournisseur associé.
    pub provider_kind: ProviderKind,
    /// Identifiant du modèle.
    pub model_id: String,
    /// Famille humaine (ex. `Google Gemini Neon`, `OpenAI GPT-6`, `Anthropic Claude 5`).
    pub family: String,
    /// Dialecte filaire recommandé.
    pub dialect: ProviderDialectKind,
    /// Classe de placement typique.
    pub placement: PlacementClass,
    /// Capacités déclarées (ne remplacent jamais un probe effectif).
    pub declared_capabilities: Vec<String>,
    /// Fenêtre de contexte maximale annoncée, si connue.
    pub max_context_tokens: Option<u64>,
    /// Tarif connu (`None` pour local/auto-hébergé à coût fournisseur nul distinct du coût machine).
    pub price: Option<InlineProviderPrice>,
}

/// Snapshot embarqué canonique et ses empreintes SHA-256 vérifiables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedCatalogSnapshot {
    /// Identifiant du catalogue.
    pub catalog_id: String,
    /// Version du catalogue.
    pub catalog_version: String,
    /// Horodatage de publication (ms UTC).
    pub published_at_ms: u64,
    /// Horodatage de fin de validité (ms UTC).
    pub valid_until_ms: u64,
    /// Document JSON canonique complet du snapshot.
    pub document: Value,
    /// Digest SHA-256 RFC 8785 du snapshot complet.
    pub catalog_digest: Sha256Digest,
    /// Entrées indexées par pointeur JSON (`/entries/<idx>`) et empreinte individuelle.
    pub entries: Vec<(usize, ModelCatalogEntry, Sha256Digest)>,
}

static PROVIDER_PRESETS: &[ProviderPresetSpec] = &[
    ProviderPresetSpec {
        provider_kind: ProviderKind::Openai,
        label: "OpenAI (Responses)",
        default_dialect: ProviderDialectKind::OpenaiResponses,
        default_placement: PlacementClass::ExternalCloud,
        default_endpoint: "https://api.openai.com/v1",
        default_max_inflight: 4,
        requires_auth_by_default: true,
        allows_custom_model_id: true,
        suggested_models: &["gpt-6.1-sol", "gpt-6-luna", "gpt-5.4", "gpt-5-mini"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Anthropic,
        label: "Anthropic (Messages)",
        default_dialect: ProviderDialectKind::AnthropicMessages,
        default_placement: PlacementClass::ExternalCloud,
        default_endpoint: "https://api.anthropic.com/v1",
        default_max_inflight: 4,
        requires_auth_by_default: true,
        allows_custom_model_id: true,
        suggested_models: &["claude-fable-5-2", "claude-sonnet-5-0", "claude-haiku-5-5"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::GoogleGemini,
        label: "Google Gemini (natif)",
        default_dialect: ProviderDialectKind::GoogleGeminiNative,
        default_placement: PlacementClass::ExternalCloud,
        default_endpoint: "https://generativelanguage.googleapis.com",
        default_max_inflight: 4,
        requires_auth_by_default: true,
        allows_custom_model_id: true,
        suggested_models: &[
            "gemini-neon",
            "gemini-carbon",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
            "gemini-3-pro-preview",
            "gemini-3-flash-preview",
        ],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::GoogleVertex,
        label: "Google Vertex AI (Gemini régional)",
        default_dialect: ProviderDialectKind::GoogleGeminiNative,
        default_placement: PlacementClass::ExternalCloud,
        default_endpoint: "https://europe-west4-aiplatform.googleapis.com/v1/projects/PROJECT/locations/europe-west4/publishers/google",
        default_max_inflight: 4,
        requires_auth_by_default: true,
        allows_custom_model_id: true,
        suggested_models: &[
            "gemini-neon",
            "gemini-carbon",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Mistral,
        label: "Mistral AI",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::ExternalCloud,
        default_endpoint: "https://api.mistral.ai/v1",
        default_max_inflight: 4,
        requires_auth_by_default: true,
        allows_custom_model_id: true,
        suggested_models: &[
            "mistral-large-latest",
            "devstral-medium-latest",
            "mistral-small-latest",
        ],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Openrouter,
        label: "OpenRouter (passerelle multi-modèles)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::ExternalCloud,
        default_endpoint: "https://openrouter.ai/api/v1",
        default_max_inflight: 4,
        requires_auth_by_default: true,
        allows_custom_model_id: true,
        suggested_models: &[
            "google/gemini-2.5-pro",
            "anthropic/claude-sonnet-5",
            "openai/gpt-6-luna",
        ],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Ollama,
        label: "Ollama (local)",
        default_dialect: ProviderDialectKind::OllamaChat,
        default_placement: PlacementClass::LocalLoopback,
        default_endpoint: "http://127.0.0.1:11434",
        default_max_inflight: 1,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["qwen3:8b", "llama3.3:latest", "deepseek-r1:8b"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Lmstudio,
        label: "LM Studio (local)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::LocalLoopback,
        default_endpoint: "http://127.0.0.1:1234/v1",
        default_max_inflight: 1,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["qwen3-8b-instruct", "gemma-3-12b-it"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::LlamaCpp,
        label: "llama.cpp / llama-server (local)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::LocalLoopback,
        default_endpoint: "http://127.0.0.1:8080/v1",
        default_max_inflight: 1,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["qwen3-8b-q4_k_m.gguf"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Mlx,
        label: "MLX Apple Silicon (mlx-lm / mlx-vlm)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::LocalLoopback,
        default_endpoint: "http://127.0.0.1:8080/v1",
        default_max_inflight: 1,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &[
            "mlx-community/Qwen3-8B-4bit",
            "mlx-community/gemma-3-12b-it-4bit",
        ],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Ramalama,
        label: "RamaLama (local)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::LocalLoopback,
        default_endpoint: "http://127.0.0.1:8080/v1",
        default_max_inflight: 1,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["qwen3:8b"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Localai,
        label: "LocalAI (local)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::LocalLoopback,
        default_endpoint: "http://127.0.0.1:8080/v1",
        default_max_inflight: 1,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["qwen3-8b"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Jan,
        label: "Jan (local)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::LocalLoopback,
        default_endpoint: "http://127.0.0.1:1337/v1",
        default_max_inflight: 1,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["qwen3-8b"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Vllm,
        label: "vLLM (local ou auto-hébergé)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::SelfHostedPrivate,
        default_endpoint: "https://vllm.internal/v1",
        default_max_inflight: 4,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["Qwen/Qwen3-32B", "meta-llama/Llama-3.3-70B-Instruct"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Sglang,
        label: "SGLang (local ou auto-hébergé)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::SelfHostedPrivate,
        default_endpoint: "https://sglang.internal/v1",
        default_max_inflight: 4,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["Qwen/Qwen3-32B"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Tgi,
        label: "Hugging Face TGI (auto-hébergé)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::SelfHostedPrivate,
        default_endpoint: "https://tgi.internal/v1",
        default_max_inflight: 4,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["tgi"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::Litellm,
        label: "LiteLLM Proxy (auto-hébergé)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::SelfHostedPrivate,
        default_endpoint: "https://litellm.internal/v1",
        default_max_inflight: 4,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["gemini-2.5-flash", "gpt-6-luna"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::OpenaiCompatible,
        label: "Compatible OpenAI (générique / Azure Foundry)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::SelfHostedPrivate,
        default_endpoint: "https://llm.internal/v1",
        default_max_inflight: 2,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["custom-model"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::AnthropicCompatible,
        label: "Compatible Anthropic Messages (proxy privé)",
        default_dialect: ProviderDialectKind::AnthropicMessages,
        default_placement: PlacementClass::SelfHostedPrivate,
        default_endpoint: "https://anthropic-proxy.internal/v1",
        default_max_inflight: 2,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["claude-sonnet-5-0"],
    },
    ProviderPresetSpec {
        provider_kind: ProviderKind::AifmRelay,
        label: "Relais AIFM C14 (passerelle OpenAI /v1 ; worker via unleash worker llm-relay)",
        default_dialect: ProviderDialectKind::OpenaiChatCompletions,
        default_placement: PlacementClass::SelfHostedPrivate,
        default_endpoint: "https://aifm-c14.internal/v1",
        default_max_inflight: 2,
        requires_auth_by_default: false,
        allows_custom_model_id: true,
        suggested_models: &["aifm-managed"],
    },
];

/// Liste exhaustive des 20 presets fournisseurs ADR-28 (cloud natif, locaux modernes, auto-hébergés).
#[must_use]
pub fn provider_presets() -> &'static [ProviderPresetSpec] {
    PROVIDER_PRESETS
}

/// Recherche un preset fournisseur par [`ProviderKind`].
#[must_use]
pub fn preset_for(kind: ProviderKind) -> Option<&'static ProviderPresetSpec> {
    provider_presets()
        .iter()
        .find(|spec| spec.provider_kind == kind)
}

fn usd_price(
    input_micros: u64,
    cached_micros: Option<u64>,
    output_micros: u64,
    source_url: &str,
) -> InlineProviderPrice {
    InlineProviderPrice {
        currency: "USD".to_owned(),
        input_micros_per_million: Some(input_micros),
        cached_input_micros_per_million: cached_micros,
        cache_write_micros_per_million: None,
        output_micros_per_million: Some(output_micros),
        observed_at_ms: EMBEDDED_CATALOG_PUBLISHED_AT_MS,
        valid_until_ms: EMBEDDED_CATALOG_VALID_UNTIL_MS,
        source_url: Some(source_url.to_owned()),
    }
}

fn caps(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

struct CatalogSeed {
    provider_kind: ProviderKind,
    model_id: &'static str,
    family: &'static str,
    dialect: ProviderDialectKind,
    placement: PlacementClass,
    capabilities: &'static [&'static str],
    max_context_tokens: Option<u64>,
    price: Option<(u64, Option<u64>, u64, &'static str)>,
}

const CAPS_FULL: &[&str] = &[
    "text",
    "streaming",
    "tools",
    "structured_output",
    "reasoning",
    "vision",
];
const CAPS_STD_VIS: &[&str] = &["text", "streaming", "tools", "structured_output", "vision"];
const CAPS_STD: &[&str] = &["text", "streaming", "tools", "structured_output"];
const CAPS_LOCAL: &[&str] = &["text", "streaming", "tools"];
const SRC_GOOGLE: &str = "https://ai.google.dev/gemini-api/docs/pricing";
const SRC_OPENAI: &str = "https://openai.com/api/pricing";
const SRC_ANTHROPIC: &str = "https://www.anthropic.com/pricing";
const SRC_MISTRAL: &str = "https://mistral.ai/pricing";
const SRC_OPENROUTER: &str = "https://openrouter.ai/models";

static EMBEDDED_SEEDS: &[CatalogSeed] = &[
    CatalogSeed {
        provider_kind: ProviderKind::GoogleGemini,
        model_id: "gemini-neon",
        family: "Google Gemini Neon",
        dialect: ProviderDialectKind::GoogleGeminiNative,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_FULL,
        max_context_tokens: Some(1_048_576),
        price: Some((2_500_000, Some(625_000), 15_000_000, SRC_GOOGLE)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::GoogleGemini,
        model_id: "gemini-carbon",
        family: "Google Gemini Carbon",
        dialect: ProviderDialectKind::GoogleGeminiNative,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_FULL,
        max_context_tokens: Some(1_048_576),
        price: Some((1_250_000, Some(312_500), 10_000_000, SRC_GOOGLE)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::GoogleGemini,
        model_id: "gemini-2.5-pro",
        family: "Google Gemini 2.5 Pro",
        dialect: ProviderDialectKind::GoogleGeminiNative,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_FULL,
        max_context_tokens: Some(1_048_576),
        price: Some((1_250_000, Some(312_500), 10_000_000, SRC_GOOGLE)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::GoogleGemini,
        model_id: "gemini-2.5-flash",
        family: "Google Gemini 2.5 Flash",
        dialect: ProviderDialectKind::GoogleGeminiNative,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_FULL,
        max_context_tokens: Some(1_048_576),
        price: Some((300_000, Some(75_000), 2_500_000, SRC_GOOGLE)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::GoogleGemini,
        model_id: "gemini-2.5-flash-lite",
        family: "Google Gemini 2.5 Flash-Lite",
        dialect: ProviderDialectKind::GoogleGeminiNative,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_STD_VIS,
        max_context_tokens: Some(1_048_576),
        price: Some((100_000, Some(25_000), 400_000, SRC_GOOGLE)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::GoogleVertex,
        model_id: "gemini-2.5-pro",
        family: "Google Vertex AI Gemini 2.5 Pro",
        dialect: ProviderDialectKind::GoogleGeminiNative,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_FULL,
        max_context_tokens: Some(1_048_576),
        price: Some((1_250_000, Some(312_500), 10_000_000, SRC_GOOGLE)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::Openai,
        model_id: "gpt-6.1-sol",
        family: "OpenAI GPT-6",
        dialect: ProviderDialectKind::OpenaiResponses,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_FULL,
        max_context_tokens: Some(400_000),
        price: Some((2_500_000, Some(625_000), 10_000_000, SRC_OPENAI)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::Openai,
        model_id: "gpt-6-luna",
        family: "OpenAI GPT-6",
        dialect: ProviderDialectKind::OpenaiResponses,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_STD,
        max_context_tokens: Some(200_000),
        price: Some((250_000, Some(62_500), 1_000_000, SRC_OPENAI)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::Anthropic,
        model_id: "claude-fable-5-2",
        family: "Anthropic Claude 5",
        dialect: ProviderDialectKind::AnthropicMessages,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_FULL,
        max_context_tokens: Some(200_000),
        price: Some((3_000_000, Some(300_000), 15_000_000, SRC_ANTHROPIC)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::Anthropic,
        model_id: "claude-haiku-5-5",
        family: "Anthropic Claude 5",
        dialect: ProviderDialectKind::AnthropicMessages,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_STD,
        max_context_tokens: Some(200_000),
        price: Some((800_000, Some(80_000), 4_000_000, SRC_ANTHROPIC)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::Mistral,
        model_id: "mistral-large-latest",
        family: "Mistral Large",
        dialect: ProviderDialectKind::OpenaiChatCompletions,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_STD,
        max_context_tokens: Some(131_072),
        price: Some((2_000_000, None, 6_000_000, SRC_MISTRAL)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::Openrouter,
        model_id: "google/gemini-2.5-pro",
        family: "OpenRouter / Google Gemini",
        dialect: ProviderDialectKind::OpenaiChatCompletions,
        placement: PlacementClass::ExternalCloud,
        capabilities: CAPS_STD,
        max_context_tokens: Some(1_048_576),
        price: Some((1_250_000, Some(312_500), 10_000_000, SRC_OPENROUTER)),
    },
    CatalogSeed {
        provider_kind: ProviderKind::Ollama,
        model_id: "qwen3:8b",
        family: "Local Qwen3",
        dialect: ProviderDialectKind::OllamaChat,
        placement: PlacementClass::LocalLoopback,
        capabilities: CAPS_LOCAL,
        max_context_tokens: Some(32_768),
        price: None,
    },
    CatalogSeed {
        provider_kind: ProviderKind::Mlx,
        model_id: "mlx-community/Qwen3-8B-4bit",
        family: "Apple Silicon MLX",
        dialect: ProviderDialectKind::OpenaiChatCompletions,
        placement: PlacementClass::LocalLoopback,
        capabilities: CAPS_LOCAL,
        max_context_tokens: Some(32_768),
        price: None,
    },
    CatalogSeed {
        provider_kind: ProviderKind::Vllm,
        model_id: "Qwen/Qwen3-32B",
        family: "Self-Hosted vLLM",
        dialect: ProviderDialectKind::OpenaiChatCompletions,
        placement: PlacementClass::SelfHostedPrivate,
        capabilities: CAPS_STD,
        max_context_tokens: Some(131_072),
        price: None,
    },
];

/// Construit les entrées du catalogue embarqué ADR-28.
#[must_use]
pub fn embedded_catalog_entries() -> Vec<ModelCatalogEntry> {
    EMBEDDED_SEEDS
        .iter()
        .map(|s| ModelCatalogEntry {
            provider_kind: s.provider_kind,
            model_id: s.model_id.to_owned(),
            family: s.family.to_owned(),
            dialect: s.dialect,
            placement: s.placement,
            declared_capabilities: caps(s.capabilities),
            max_context_tokens: s.max_context_tokens,
            price: s
                .price
                .map(|(inp, cached, out, src)| usd_price(inp, cached, out, src)),
        })
        .collect()
}

/// Construit le snapshot canonique du catalogue embarqué avec empreintes SHA-256 RFC 8785.
///
/// # Errors
/// Retourne une erreur si la sérialisation canonique RFC 8785 échoue (ne devrait jamais arriver).
pub fn build_embedded_catalog_snapshot()
-> Result<EmbeddedCatalogSnapshot, unleash_protocol::ProtocolError> {
    let raw_entries = embedded_catalog_entries();
    let mut entry_values = Vec::with_capacity(raw_entries.len());
    let mut indexed = Vec::with_capacity(raw_entries.len());
    for (idx, entry) in raw_entries.into_iter().enumerate() {
        let val = serde_json::to_value(&entry).unwrap_or(Value::Null);
        let digest = canonical_sha256(&val)?;
        entry_values.push(val);
        indexed.push((idx, entry, digest));
    }
    let document = json!({
        "schema_version": 1,
        "catalog_id": EMBEDDED_CATALOG_ID,
        "catalog_version": EMBEDDED_CATALOG_VERSION,
        "published_at_ms": EMBEDDED_CATALOG_PUBLISHED_AT_MS,
        "valid_until_ms": EMBEDDED_CATALOG_VALID_UNTIL_MS,
        "allows_custom_model_ids": true,
        "entries": entry_values,
    });
    let catalog_digest = canonical_sha256(&document)?;
    Ok(EmbeddedCatalogSnapshot {
        catalog_id: EMBEDDED_CATALOG_ID.to_owned(),
        catalog_version: EMBEDDED_CATALOG_VERSION.to_owned(),
        published_at_ms: EMBEDDED_CATALOG_PUBLISHED_AT_MS,
        valid_until_ms: EMBEDDED_CATALOG_VALID_UNTIL_MS,
        document,
        catalog_digest,
        entries: indexed,
    })
}

/// Recherche dans le catalogue embarqué une entrée exacte par `(catalog_id, catalog_version,
/// catalog_digest, entry_digest)` et retourne son pointeur JSON `/entries/<idx>`.
#[must_use]
pub fn lookup_embedded_catalog_entry(
    catalog_id: &str,
    catalog_version: &str,
    catalog_digest: &Sha256Digest,
    entry_digest: &Sha256Digest,
) -> Option<(EmbeddedCatalogSnapshot, String)> {
    if catalog_id != EMBEDDED_CATALOG_ID || catalog_version != EMBEDDED_CATALOG_VERSION {
        return None;
    }
    let snapshot = build_embedded_catalog_snapshot().ok()?;
    if &snapshot.catalog_digest != catalog_digest {
        return None;
    }
    let idx = snapshot
        .entries
        .iter()
        .find(|(_, _, d)| d == entry_digest)
        .map(|(i, _, _)| *i)?;
    Some((snapshot, format!("/entries/{idx}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_snapshot_is_deterministic_and_covers_gemini_local_selfhosted() {
        let snap1 = build_embedded_catalog_snapshot().expect("snapshot");
        let snap2 = build_embedded_catalog_snapshot().expect("snapshot 2");
        assert_eq!(snap1.catalog_digest, snap2.catalog_digest);
        assert!(
            snap1
                .entries
                .iter()
                .any(|(_, e, _)| e.provider_kind == ProviderKind::GoogleGemini
                    && e.model_id == "gemini-neon")
        );
        assert!(
            snap1
                .entries
                .iter()
                .any(|(_, e, _)| e.provider_kind == ProviderKind::GoogleGemini
                    && e.model_id == "gemini-carbon")
        );
        assert!(
            snap1
                .entries
                .iter()
                .any(|(_, e, _)| e.provider_kind == ProviderKind::Mlx)
        );
        assert!(
            snap1
                .entries
                .iter()
                .any(|(_, e, _)| e.provider_kind == ProviderKind::Vllm)
        );

        let (idx, _, entry_digest) = snap1.entries.first().expect("first entry");
        let (_, ptr) = lookup_embedded_catalog_entry(
            EMBEDDED_CATALOG_ID,
            EMBEDDED_CATALOG_VERSION,
            &snap1.catalog_digest,
            entry_digest,
        )
        .expect("lookup hit");
        assert_eq!(ptr, format!("/entries/{idx}"));
        assert_eq!(provider_presets().len(), 20);
        assert!(provider_presets().iter().all(|p| p.allows_custom_model_id));
    }
}

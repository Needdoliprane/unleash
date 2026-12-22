// SPDX-License-Identifier: Apache-2.0
//! Configuration et consultation des profils fournisseurs (`F012`, `ADR-28`).

use std::fmt::Write as _;

use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::{Map, Value, json};
use unleash_client::UnleashClient;
use unleash_domain::{
    AuthorityGeneration, DataLocality, MicrosAmount, ProjectId, RequestId, Revision,
};
use unleash_protocol::{
    CommandEnvelope, PlacementClass, ProtocolVersion, ProviderDialectKind, ProviderKind,
    ProviderTestLimits, ProviderTestPhase, QueryEnvelope,
};
use uuid::Uuid;

use crate::configuration::{
    ConfigurationArgs, ConfigurationCommandIdentity, ConfigurationTarget,
    submit_configuration_command,
};
use crate::{CliError, next_uuid};

/// Preset déclaratif ADR-28 exposé par `unleash provider presets` (en miroir exact du catalogue
/// `unleash_model_router::catalog::provider_presets()`, sans dépendance backend dans la CLI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderPresetInfo {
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
    /// Concurrence maximale par défaut (`1` en local mono-GPU, relevable sur self-hosted/cloud).
    pub default_max_inflight: u64,
    /// Authentification par secret requise par défaut.
    pub requires_auth_by_default: bool,
    /// Identifiants de modèles libres toujours acceptés (ADR-28).
    pub allows_custom_model_id: bool,
    /// Exemples de modèles suggérés (liste non limitative).
    pub suggested_models: &'static [&'static str],
}

static PROVIDER_PRESETS: &[ProviderPresetInfo] = &[
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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
    ProviderPresetInfo {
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

/// Retourne la liste exhaustive des 20 presets fournisseurs ADR-28.
#[must_use]
pub fn provider_presets() -> &'static [ProviderPresetInfo] {
    PROVIDER_PRESETS
}

/// Construit la représentation JSON de `unleash provider presets --json`.
#[must_use]
pub fn presets_json() -> Value {
    json!({
        "presets": provider_presets(),
        "count": provider_presets().len(),
        "allows_custom_model_id": true,
    })
}

const fn dialect_name(kind: ProviderDialectKind) -> &'static str {
    match kind {
        ProviderDialectKind::OpenaiResponses => "openai_responses",
        ProviderDialectKind::AnthropicMessages => "anthropic_messages",
        ProviderDialectKind::OpenaiChatCompletions => "openai_chat_completions",
        ProviderDialectKind::GoogleGeminiNative => "google_gemini_native",
        ProviderDialectKind::OllamaChat => "ollama_chat",
        _ => "unknown",
    }
}

/// Rendu tabulaire lisible de `unleash provider presets` (sans `--json`).
#[must_use]
pub fn render_presets_table() -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<22} {:<24} {:<20} {:>8}  {:<42} SUGGESTED_MODELS",
        "PROVIDER", "DIALECT", "PLACEMENT", "INFLIGHT", "DEFAULT_ENDPOINT"
    );
    let _ = writeln!(out, "{}", "-".repeat(138));
    for preset in provider_presets() {
        let endpoint = if preset.default_endpoint.len() > 42 {
            format!("{}...", &preset.default_endpoint[..39])
        } else {
            preset.default_endpoint.to_owned()
        };
        let models = preset.suggested_models.join(", ");
        let _ = writeln!(
            out,
            "{:<22} {:<24} {:<20} {:>8}  {:<42} {models}",
            preset.provider_kind.as_str(),
            dialect_name(preset.default_dialect),
            preset.default_placement.as_str(),
            preset.default_max_inflight,
            endpoint,
        );
    }
    let _ = write!(
        out,
        "Total: {} presets (custom model IDs always allowed: allows_custom_model_id=true)",
        provider_presets().len()
    );
    out
}

/// Résume la configuration TLS/mTLS d'un profil sans jamais exposer aucune valeur secrète.
fn describe_tls_presence(profile: &Value) -> &'static str {
    let Some(tls) = profile.get("tls").and_then(Value::as_object) else {
        return "system";
    };
    let has_ca = tls
        .get("ca_cert_file")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_client_cert = tls
        .get("client_cert_file")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_client_key = tls
        .get("client_key_file")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    match (has_ca, has_client_cert && has_client_key) {
        (true, true) => "ca_cert+mtls",
        (true, false) => "ca_cert",
        (false, true) => "mtls",
        (false, false) => "system",
    }
}

fn describe_placement_class(profile: &Value) -> String {
    if let Some(explicit) = profile
        .get("placement_class")
        .or_else(|| profile.get("placement"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return explicit.to_owned();
    }
    if profile.get("data_locality").and_then(Value::as_str) == Some("local_only") {
        return String::from("local_loopback");
    }
    String::from("-")
}

fn describe_max_inflight(profile: &Value) -> String {
    profile
        .pointer("/limits/max_inflight")
        .or_else(|| profile.get("max_inflight"))
        .and_then(Value::as_u64)
        .map_or_else(|| String::from("-"), |n| n.to_string())
}

fn describe_probe_summary(profile: &Value) -> String {
    let Some(probe) = profile
        .get("latest_probe_outcome")
        .and_then(Value::as_object)
    else {
        return String::from("-");
    };
    let phase = probe.get("phase").and_then(Value::as_str).unwrap_or("?");
    let outcome = probe.get("outcome").and_then(Value::as_str).unwrap_or("?");
    let reason = probe
        .get("reason")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    match reason {
        Some(r) => format!("{phase}:{outcome} ({r})"),
        None => format!("{phase}:{outcome}"),
    }
}

fn render_provider_list_human(value: &Value) -> Option<String> {
    use unicode_width::UnicodeWidthStr;
    let profiles = value
        .pointer("/result/profiles")
        .and_then(Value::as_array)?;
    let model_width = profiles
        .iter()
        .filter_map(|row| row.get("model").and_then(Value::as_str))
        .map(UnicodeWidthStr::width)
        .max()
        .unwrap_or(0)
        .max(24);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<36} {:>4}  {:<20} {:<model_width$} {:<20} {:<12} {:>8}  {:<12} PROBE",
        "PROFILE_ID", "VER", "PROVIDER", "MODEL", "PLACEMENT", "TLS", "INFLIGHT", "QUALIF"
    );
    let _ = writeln!(out, "{}", "-".repeat(150 + model_width - 24));
    for item in profiles {
        let id = item
            .get("profile_id")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let ver = item
            .get("profile_version")
            .and_then(Value::as_u64)
            .map_or_else(|| String::from("-"), |v| v.to_string());
        let kind = item
            .get("provider_kind")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let model = item.get("model").and_then(Value::as_str).unwrap_or("-");
        let padding = " ".repeat(model_width.saturating_sub(model.width()));
        let placement = describe_placement_class(item);
        let tls = describe_tls_presence(item);
        let inflight = describe_max_inflight(item);
        let qual = item
            .get("qualification")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let probe = describe_probe_summary(item);
        let _ = writeln!(
            out,
            "{id:<36} {ver:>4}  {kind:<20} {model}{padding} {placement:<20} {tls:<12} {inflight:>8}  {qual:<12} {probe}"
        );
    }
    if let Some(next) = value
        .pointer("/result/next_after_profile_id")
        .and_then(Value::as_str)
    {
        let _ = writeln!(out, "next_after_profile_id: {next}");
    }
    Some(out.trim_end().to_owned())
}

fn render_provider_show_human(value: &Value) -> Option<String> {
    let result = value.get("result")?;
    let mut out = String::new();
    let field = |key: &str| result.get(key).and_then(Value::as_str).unwrap_or("-");
    let _ = writeln!(out, "profile_id:          {}", field("profile_id"));
    if let Some(ver) = result.get("profile_version").and_then(Value::as_u64) {
        let _ = writeln!(out, "profile_version:     {ver}");
    }
    let _ = writeln!(out, "profile_version_ref: {}", field("profile_version_ref"));
    if let Some(kind) = result.get("provider_kind").and_then(Value::as_str) {
        let _ = writeln!(out, "provider_kind:       {kind}");
    }
    if let Some(model) = result.get("model").and_then(Value::as_str) {
        let _ = writeln!(out, "model:               {model}");
    }
    let _ = writeln!(out, "data_locality:       {}", field("data_locality"));
    let _ = writeln!(
        out,
        "placement_class:     {}",
        describe_placement_class(result)
    );
    let _ = writeln!(
        out,
        "tls:                 {}",
        describe_tls_presence(result)
    );
    let _ = writeln!(
        out,
        "max_inflight:        {}",
        describe_max_inflight(result)
    );
    let _ = writeln!(out, "qualification:       {}", field("qualification"));
    if let Some(digest) = result.get("configuration_digest").and_then(Value::as_str) {
        let _ = writeln!(out, "configuration_digest:{digest}");
    }
    if let Some(receipt) = result
        .get("configuration_receipt_id")
        .and_then(Value::as_str)
    {
        let _ = writeln!(out, "configuration_receipt:{receipt}");
    }
    let _ = writeln!(
        out,
        "latest_probe:        {}",
        describe_probe_summary(result)
    );
    if let Some(probe) = result
        .get("latest_probe_outcome")
        .and_then(Value::as_object)
    {
        if let Some(state) = probe.get("state").and_then(Value::as_str) {
            let _ = writeln!(out, "  probe_state:       {state}");
        }
        if let Some(probe_id) = probe.get("probe_id").and_then(Value::as_str) {
            let _ = writeln!(out, "  probe_id:          {probe_id}");
        }
        if let Some(obs_ms) = probe.get("observed_at_ms").and_then(Value::as_i64) {
            let _ = writeln!(out, "  observed_at_ms:    {obs_ms}");
        }
    }
    if let Some(observations) = result.get("observations").and_then(Value::as_array) {
        let _ = writeln!(out, "observations:        {}", observations.len());
        for obs in observations {
            let phase = obs.get("phase").and_then(Value::as_str).unwrap_or("?");
            let status = obs.get("status").and_then(Value::as_str).unwrap_or("?");
            let probe_id = obs.get("probe_id").and_then(Value::as_str).unwrap_or("-");
            let _ = writeln!(out, "  - {phase}: {status} (probe_id={probe_id})");
        }
    }
    Some(out.trim_end().to_owned())
}

/// Rendu lisible pour `unleash provider presets`, `list` et `show` lorsque `--json` n'est pas actif.
#[must_use]
pub fn render_provider_human(action: &ProviderCommand, value: &Value) -> Option<String> {
    match action {
        ProviderCommand::Presets => Some(render_presets_table()),
        ProviderCommand::List(_) => render_provider_list_human(value),
        ProviderCommand::Show(_) => render_provider_show_human(value),
        ProviderCommand::Set(_) | ProviderCommand::Validate(_) => None,
    }
}

/// Sous-commandes de `unleash provider`.
#[derive(Debug, Subcommand)]
pub enum ProviderCommand {
    /// Liste les 20 presets fournisseurs ADR-28 (cloud natif, locaux modernes et auto-hébergés).
    Presets,
    /// Liste les dernières versions configurées dans une portée.
    List(ProviderListArgs),
    /// Enregistre une version du profil à partir d'un fichier JSON.
    Set(ProviderSetArgs),
    /// Affiche le profil versionné et les observations enregistrées par le daemon.
    Show(ProviderProfileArgs),
    /// Contrôle localement la configuration d'une version enregistrée.
    Validate(ProviderValidateArgs),
}

/// Identité et définition complète du profil à enregistrer.
#[derive(Debug, Args)]
pub struct ProviderSetArgs {
    /// UUID stable du profil à créer ou à réviser.
    #[arg(long, value_parser = parse_non_nil_uuid)]
    profile_id: Uuid,
    /// Projet du profil. Omettre pour un profil utilisateur.
    #[arg(long)]
    project_id: Option<Uuid>,
    #[command(flatten)]
    configuration: ConfigurationArgs,
}

/// Portée et pagination d'une page de profils.
#[derive(Debug, Args)]
pub struct ProviderListArgs {
    /// Projet à consulter. Omettre pour les profils utilisateur.
    #[arg(long)]
    project_id: Option<Uuid>,
    /// Curseur retourné par la page précédente.
    #[arg(long, value_parser = parse_non_nil_uuid)]
    after_profile_id: Option<Uuid>,
    /// Nombre maximal de profils. Valeur par défaut du daemon : 50.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100))]
    limit: Option<u32>,
}

impl ProviderListArgs {
    fn query(&self) -> QueryEnvelope {
        let mut payload = Map::new();
        if let Some(after) = self.after_profile_id {
            payload.insert("after_profile_id".into(), json!(after));
        }
        if let Some(limit) = self.limit {
            payload.insert("limit".into(), json!(limit));
        }
        QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(next_uuid()),
            query_type: "ListProviderProfiles".into(),
            project_id: self.project_id.map(ProjectId::from_uuid),
            payload,
        }
    }
}

/// Version du profil à consulter et portée de sa configuration.
#[derive(Debug, Args)]
pub struct ProviderProfileArgs {
    /// Identité stable du profil renvoyée par la configuration.
    #[arg(long, value_parser = parse_non_nil_uuid)]
    profile_id: Uuid,
    /// Version exacte du profil.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=9_007_199_254_740_991))]
    profile_version: u64,
    /// Projet du profil. Omettre pour un profil utilisateur.
    #[arg(long)]
    project_id: Option<Uuid>,
}

fn parse_non_nil_uuid(value: &str) -> Result<Uuid, String> {
    let id: Uuid = value
        .parse()
        .map_err(|error: uuid::Error| error.to_string())?;
    if id.is_nil() {
        return Err("Un UUID non nul est requis".into());
    }
    Ok(id)
}

impl ProviderProfileArgs {
    fn query(&self) -> QueryEnvelope {
        QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(next_uuid()),
            query_type: "GetProviderProfile".into(),
            project_id: self.project_id.map(ProjectId::from_uuid),
            payload: Map::from_iter([
                ("profile_id".into(), json!(self.profile_id)),
                ("profile_version".into(), json!(self.profile_version)),
            ]),
        }
    }
}

/// Contrôle local d'une version exacte à partir de son reçu de configuration.
#[derive(Debug, Args)]
pub struct ProviderValidateArgs {
    #[command(flatten)]
    profile: ProviderProfileArgs,
    /// UUID du contrôle. Conserver la même valeur pour rejouer la commande.
    #[arg(long, value_parser = parse_non_nil_uuid)]
    probe_id: Uuid,
    /// Reçu de configuration de cette version, renvoyé par `provider set` ou `provider show`.
    #[arg(long, value_parser = parse_non_nil_uuid)]
    configuration_receipt_id: Uuid,
    #[command(flatten)]
    identity: ConfigurationCommandIdentity,
}

impl ProviderValidateArgs {
    fn command(
        &self,
        current_generation: AuthorityGeneration,
    ) -> Result<CommandEnvelope, CliError> {
        let (command_id, authority_generation) = self.identity.resolve(current_generation)?;
        let limits = ProviderTestLimits::new(1_000, 0, 0, MicrosAmount::ZERO);
        Ok(CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(next_uuid()),
            command_id,
            authority_generation,
            actor_ref: None,
            project_id: self.profile.project_id.map(ProjectId::from_uuid),
            aggregate_id: self.probe_id,
            expected_revision: Revision::INITIAL,
            command_type: "TestProviderProfile".into(),
            payload: Map::from_iter([
                ("profile_id".into(), json!(self.profile.profile_id)),
                (
                    "profile_version".into(),
                    json!(self.profile.profile_version),
                ),
                ("phase".into(), json!(ProviderTestPhase::ValidateConfig)),
                ("capability_set".into(), json!([])),
                ("limits".into(), json!(limits)),
                ("locality".into(), json!(DataLocality::LocalOnly)),
                ("mandate_ref".into(), json!(self.configuration_receipt_id)),
            ]),
        })
    }
}

pub(super) async fn run_provider_command(
    client: &mut UnleashClient,
    action: &ProviderCommand,
) -> Result<Value, CliError> {
    let query = match action {
        ProviderCommand::Presets => return Ok(presets_json()),
        ProviderCommand::List(page) => page.query(),
        ProviderCommand::Set(profile) => {
            return profile
                .configuration
                .apply(
                    client,
                    ConfigurationTarget::Provider {
                        profile_id: profile.profile_id,
                        project_id: profile.project_id.map(ProjectId::from_uuid),
                    },
                )
                .await;
        }
        ProviderCommand::Show(profile) => profile.query(),
        ProviderCommand::Validate(validation) => {
            let command = validation.command(client.hello().authority_generation)?;
            return submit_configuration_command(client, &command).await;
        }
    };
    let response = client.query(&query).await?;
    Ok(json!({"watermark": response.watermark, "result": response.result}))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{Cli, Commands};
    use clap::Parser;

    const PROFILE: &str = "00000000-0000-4000-8000-000000000051";
    const PROJECT: &str = "00000000-0000-4000-8000-000000000052";

    // T-F012-018 / REQ-MODEL-018 — portée et pagination sur le fil.
    #[test]
    fn list_queries_the_selected_scope_and_page() {
        for (options, scope, payload) in [
            (vec![], None, json!({})),
            (
                vec![
                    "--project-id",
                    PROJECT,
                    "--after-profile-id",
                    PROFILE,
                    "--limit",
                    "3",
                ],
                Some(ProjectId::from_uuid(PROJECT.parse().unwrap())),
                json!({"after_profile_id": PROFILE, "limit": 3}),
            ),
        ] {
            let cli =
                Cli::try_parse_from(["unleash", "provider", "list"].into_iter().chain(options))
                    .unwrap();
            let Commands::Provider {
                action: ProviderCommand::List(page),
            } = cli.command
            else {
                unreachable!("provider list must parse");
            };
            let query = page.query();
            assert_eq!(query.query_type, "ListProviderProfiles");
            assert_eq!(query.project_id, scope);
            assert_eq!(json!(query.payload), payload);
        }
        for (flag, value) in [
            ("--limit", "0"),
            ("--limit", "101"),
            ("--after-profile-id", "00000000-0000-0000-0000-000000000000"),
        ] {
            assert!(Cli::try_parse_from(["unleash", "provider", "list", flag, value]).is_err());
        }
    }

    #[test]
    fn show_queries_exact_profile_version_and_scope() {
        let base = [
            "unleash",
            "provider",
            "show",
            "--profile-id",
            PROFILE,
            "--profile-version",
            "3",
        ];
        for scope in [None, Some(PROJECT)] {
            let arguments = base
                .into_iter()
                .chain(scope.into_iter().flat_map(|id| ["--project-id", id]));
            let cli = Cli::try_parse_from(arguments).unwrap();
            let Commands::Provider {
                action: ProviderCommand::Show(profile),
            } = cli.command
            else {
                unreachable!("provider show must parse");
            };
            let query = profile.query();
            assert_eq!(query.query_type, "GetProviderProfile");
            assert_eq!(
                query.project_id,
                scope.map(|id| ProjectId::from_uuid(id.parse().unwrap())),
            );
            assert_eq!(
                json!(query.payload),
                json!({"profile_id": PROFILE, "profile_version": 3})
            );
        }
    }

    #[test]
    fn show_requires_a_non_nil_profile_and_exact_version() {
        for (profile, version) in [
            ("00000000-0000-0000-0000-000000000000", "1"),
            (PROFILE, "0"),
            (PROFILE, "9007199254740992"),
        ] {
            assert!(
                Cli::try_parse_from([
                    "unleash",
                    "provider",
                    "show",
                    "--profile-id",
                    profile,
                    "--profile-version",
                    version,
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn adr28_presets_json_and_table_cover_all_20_providers() {
        let cli = Cli::try_parse_from(["unleash", "--json", "provider", "presets"]).unwrap();
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            Commands::Provider {
                action: ProviderCommand::Presets
            }
        ));

        let doc = presets_json();
        assert_eq!(doc.get("count"), Some(&json!(20)));
        assert_eq!(doc.get("allows_custom_model_id"), Some(&json!(true)));
        let presets = doc.get("presets").and_then(Value::as_array).unwrap();
        assert_eq!(presets.len(), 20);
        let kinds: std::collections::BTreeSet<&str> = presets
            .iter()
            .filter_map(|p| p.get("provider_kind").and_then(Value::as_str))
            .collect();
        for required in [
            "openai",
            "anthropic",
            "google_gemini",
            "google_vertex",
            "mistral",
            "openrouter",
            "ollama",
            "lmstudio",
            "llama_cpp",
            "mlx",
            "ramalama",
            "localai",
            "jan",
            "vllm",
            "sglang",
            "tgi",
            "litellm",
            "openai_compatible",
            "anthropic_compatible",
            "aifm_relay",
        ] {
            assert!(kinds.contains(required), "missing preset {required}");
        }
        assert!(presets.iter().all(|p| {
            p.get("default_dialect").and_then(Value::as_str).is_some()
                && p.get("default_placement").and_then(Value::as_str).is_some()
                && p.get("default_endpoint").and_then(Value::as_str).is_some()
                && p.get("default_max_inflight")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n >= 1)
                && p.get("suggested_models")
                    .and_then(Value::as_array)
                    .is_some_and(|m| !m.is_empty())
                && p.get("allows_custom_model_id") == Some(&json!(true))
        }));

        let table = render_presets_table();
        assert!(table.contains("google_gemini"));
        assert!(table.contains("google_gemini_native"));
        assert!(table.contains("mlx"));
        assert!(table.contains("vllm"));
        assert!(table.contains("local_loopback"));
        assert!(table.contains("self_hosted_private"));
        assert!(table.contains("external_cloud"));
    }

    #[test]
    fn adr28_list_and_show_human_display_placement_tls_inflight_without_secrets() {
        let list_val = json!({
            "watermark": null,
            "result": {
                "profiles": [
                    {
                        "profile_id": PROFILE,
                        "profile_version": 2,
                        "provider_kind": "vllm",
                        "model": "Qwen/Qwen3-32B",
                        "data_locality": "approved_remote",
                        "placement_class": "self_hosted_private",
                        "tls": {
                            "ca_cert_file": "/etc/ssl/private/ca.pem",
                            "client_cert_file": "/etc/ssl/private/client.pem",
                            "client_key_file": "/etc/ssl/private/client.key"
                        },
                        "limits": { "max_inflight": 8 },
                        "qualification": "required",
                        "latest_probe_outcome": {
                            "phase": "connect",
                            "outcome": "refused",
                            "state": "ended",
                            "reason": "tls_ca_untrusted"
                        }
                    }
                ],
                "next_after_profile_id": null
            }
        });
        let list_cmd = ProviderCommand::List(ProviderListArgs {
            project_id: None,
            after_profile_id: None,
            limit: None,
        });
        let rendered_list = render_provider_human(&list_cmd, &list_val).unwrap();
        assert!(rendered_list.contains("self_hosted_private"));
        assert!(rendered_list.contains("ca_cert+mtls"));
        assert!(rendered_list.contains('8'));
        assert!(rendered_list.contains("connect:refused (tls_ca_untrusted)"));
        assert!(!rendered_list.contains("client.key"));

        let show_val = json!({
            "watermark": null,
            "result": {
                "profile_id": PROFILE,
                "profile_version": 2,
                "profile_version_ref": format!("{PROFILE}@2"),
                "provider_kind": "vllm",
                "model": "Qwen/Qwen3-32B",
                "data_locality": "approved_remote",
                "placement_class": "self_hosted_private",
                "tls": { "ca_cert_file": "/etc/ssl/private/ca.pem" },
                "limits": { "max_inflight": 6 },
                "qualification": "required",
                "configuration_digest": "sha256:00",
                "configuration_receipt_id": PROJECT,
                "latest_probe_outcome": {
                    "probe_id": PROJECT,
                    "phase": "generation_probe",
                    "state": "ended",
                    "outcome": "failed",
                    "reason": "provider_authentication_refused",
                    "observed_at_ms": 1_796_601_600_000_i64
                },
                "observations": [
                    { "phase": "connect", "status": "connected", "probe_id": PROJECT }
                ]
            }
        });
        let show_cmd = ProviderCommand::Show(ProviderProfileArgs {
            profile_id: PROFILE.parse().unwrap(),
            profile_version: 2,
            project_id: None,
        });
        let rendered_show = render_provider_human(&show_cmd, &show_val).unwrap();
        assert!(rendered_show.contains("placement_class:     self_hosted_private"));
        assert!(rendered_show.contains("tls:                 ca_cert"));
        assert!(rendered_show.contains("max_inflight:        6"));
        assert!(
            rendered_show.contains("generation_probe:failed (provider_authentication_refused)")
        );
        assert!(!rendered_show.contains("/etc/ssl/private/ca.pem"));
    }

    fn test_limits_json(max_inflight: u64) -> Value {
        json!({
            "max_inflight": max_inflight,
            "connect_timeout_ms": 2000,
            "queue_timeout_ms": 5000,
            "load_timeout_ms": 15000,
            "first_token_timeout_ms": 15000,
            "generation_timeout_ms": 60000
        })
    }

    #[test]
    fn adr28_profile_json_validation_accepts_gemini_mlx_and_vllm_mtls() {
        use unleash_protocol::{SetProviderProfilePayload, from_json_str_strict};

        let gemini_json = json!({
            "provider_kind": "google_gemini",
            "dialect": { "kind": "google_gemini_native", "version": 1 },
            "endpoint": "https://generativelanguage.googleapis.com",
            "model": "gemini-neon",
            "locality": "approved_remote",
            "placement_class": "external_cloud",
            "server_management": "user_managed",
            "auth": { "kind": "secret_ref", "secret_ref": "secretref:provider:gemini-1" },
            "limits": test_limits_json(4),
            "declared_capabilities": ["text", "streaming", "tools", "reasoning"],
            "pricing": {
                "kind": "user_declared",
                "stale_policy": "block",
                "entry": {
                    "currency": "USD",
                    "input_micros_per_million": 2_500_000,
                    "cached_input_micros_per_million": 625_000,
                    "cache_write_micros_per_million": null,
                    "output_micros_per_million": 15_000_000,
                    "observed_at_ms": 1_796_601_600_000_u64,
                    "valid_until_ms": 1_804_377_600_000_u64,
                    "source_url": "https://ai.google.dev/gemini-api/docs/pricing"
                }
            }
        });
        let gemini: SetProviderProfilePayload =
            from_json_str_strict(&gemini_json.to_string()).unwrap();
        assert_eq!(gemini.provider_kind(), ProviderKind::GoogleGemini);
        assert_eq!(
            gemini.effective_placement_class(),
            PlacementClass::ExternalCloud
        );

        let mlx_json = json!({
            "provider_kind": "mlx",
            "dialect": { "kind": "openai_chat_completions", "version": 1 },
            "endpoint": "http://127.0.0.1:8080/v1",
            "model": "mlx-community/Qwen3-8B-4bit",
            "locality": "local_only",
            "placement_class": "local_loopback",
            "server_management": "user_managed",
            "auth": { "kind": "none" },
            "limits": test_limits_json(1),
            "declared_capabilities": ["text", "streaming"],
            "pricing": { "kind": "none_local" }
        });
        let mlx: SetProviderProfilePayload = from_json_str_strict(&mlx_json.to_string()).unwrap();
        assert_eq!(mlx.provider_kind(), ProviderKind::Mlx);
        assert_eq!(
            mlx.effective_placement_class(),
            PlacementClass::LocalLoopback
        );

        let vllm_json = json!({
            "provider_kind": "vllm",
            "dialect": { "kind": "openai_chat_completions", "version": 1 },
            "endpoint": "https://vllm.internal/v1",
            "model": "Qwen/Qwen3-32B-LoRA-custom",
            "locality": "approved_remote",
            "placement_class": "self_hosted_private",
            "server_management": "user_managed",
            "auth": { "kind": "none" },
            "tls": {
                "ca_cert_file": "/etc/ssl/certs/ovpt-ca.pem",
                "client_cert_file": "/etc/ssl/certs/worker.crt",
                "client_key_file": "/etc/ssl/private/worker.key"
            },
            "limits": test_limits_json(4),
            "declared_capabilities": ["text", "streaming", "tools"],
            "pricing": { "kind": "none_local" }
        });
        let vllm: SetProviderProfilePayload = from_json_str_strict(&vllm_json.to_string()).unwrap();
        assert_eq!(vllm.provider_kind(), ProviderKind::Vllm);
        assert_eq!(
            vllm.effective_placement_class(),
            PlacementClass::SelfHostedPrivate
        );
        assert_eq!(
            vllm.tls().and_then(|t| t.ca_cert_file.as_deref()),
            Some("/etc/ssl/certs/ovpt-ca.pem")
        );

        // Negative: external cloud with auth=none must be rejected.
        let mut invalid_gemini = gemini_json;
        invalid_gemini
            .as_object_mut()
            .unwrap()
            .insert("auth".into(), json!({ "kind": "none" }));
        assert!(
            from_json_str_strict::<SetProviderProfilePayload>(&invalid_gemini.to_string()).is_err()
        );
    }
}

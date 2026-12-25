// SPDX-License-Identifier: Apache-2.0

import type { ProviderDataLocality, ProviderPlacementClass } from "../../ipc/providerProfileViews";
import type { SovereigntyTier } from "./PlacementBadge";

export type ModelCapability = "tools" | "vision" | "reasoning";

export type ProviderFamily = "local" | "self_hosted" | "cloud";

export type ModelPresetEntry = {
  readonly id: string;
  readonly label?: string;
  readonly capabilities: readonly ModelCapability[];
  readonly inputUsdPerMillion?: number;
  readonly outputUsdPerMillion?: number;
};

export type ProviderWizardPreset = {
  readonly presetId: string;
  readonly providerKind: string;
  readonly name: string;
  readonly subtitle: string;
  readonly family: ProviderFamily;
  readonly dialect: string;
  readonly defaultEndpoint: string;
  readonly defaultPlacement: ProviderPlacementClass;
  readonly defaultLocality: ProviderDataLocality;
  readonly defaultAuth: "none" | "secret_ref";
  readonly defaultMaxInflight: number;
  readonly supportsSelfHosted: boolean;
  readonly supportsInventoryProbe: boolean;
  readonly enterpriseOnly?: boolean;
  readonly models: readonly ModelPresetEntry[];
};

export const PROVIDER_WIZARD_PRESETS: readonly [ProviderWizardPreset, ...ProviderWizardPreset[]] = [
  // Local (100 % sur votre machine)
  {
    presetId: "ollama",
    providerKind: "ollama",
    name: "Ollama",
    subtitle: "Exécution locale rapide sur votre machine",
    family: "local",
    dialect: "ollama_chat",
    defaultEndpoint: "http://127.0.0.1:11434",
    defaultPlacement: "local_loopback",
    defaultLocality: "local_only",
    defaultAuth: "none",
    defaultMaxInflight: 2,
    supportsSelfHosted: false,
    supportsInventoryProbe: true,
    models: [
      { id: "qwen3:8b", capabilities: ["tools", "reasoning"] },
      { id: "llama3.3:latest", capabilities: ["tools"] },
      { id: "deepseek-r1:8b", capabilities: ["reasoning"] },
      { id: "gemma3:12b", capabilities: ["vision"] },
    ],
  },
  {
    presetId: "lmstudio",
    providerKind: "lmstudio",
    name: "LM Studio",
    subtitle: "Serveur local compatible OpenAI avec interface bureau",
    family: "local",
    dialect: "openai_chat_completions",
    defaultEndpoint: "http://127.0.0.1:1234/v1",
    defaultPlacement: "local_loopback",
    defaultLocality: "local_only",
    defaultAuth: "none",
    defaultMaxInflight: 2,
    supportsSelfHosted: false,
    supportsInventoryProbe: true,
    models: [
      { id: "qwen3-8b-instruct", capabilities: ["tools"] },
      { id: "gemma-3-12b-it", capabilities: ["vision"] },
      { id: "deepseek-r1-distill-qwen-14b", capabilities: ["reasoning"] },
    ],
  },
  {
    presetId: "llama_cpp",
    providerKind: "llama_cpp",
    name: "llama.cpp",
    subtitle: "Serveur léger GGUF haute performance",
    family: "local",
    dialect: "openai_chat_completions",
    defaultEndpoint: "http://127.0.0.1:8080/v1",
    defaultPlacement: "local_loopback",
    defaultLocality: "local_only",
    defaultAuth: "none",
    defaultMaxInflight: 2,
    supportsSelfHosted: false,
    supportsInventoryProbe: true,
    models: [
      { id: "qwen3-8b-q4_k_m.gguf", capabilities: ["tools"] },
      { id: "deepseek-r1-8b-q4_k_m.gguf", capabilities: ["reasoning"] },
    ],
  },
  {
    presetId: "mlx",
    providerKind: "mlx",
    name: "MLX (Apple Silicon)",
    subtitle: "Inférence optimisée sur puce Apple M1/M2/M3/M4",
    family: "local",
    dialect: "openai_chat_completions",
    defaultEndpoint: "http://127.0.0.1:8080/v1",
    defaultPlacement: "local_loopback",
    defaultLocality: "local_only",
    defaultAuth: "none",
    defaultMaxInflight: 2,
    supportsSelfHosted: false,
    supportsInventoryProbe: true,
    models: [
      { id: "mlx-community/Qwen3-8B-4bit", capabilities: ["tools", "reasoning"] },
      { id: "mlx-community/gemma-3-12b-it-4bit", capabilities: ["vision"] },
    ],
  },
  // Auto-hébergé privé (LAN / VPC / Serveur interne)
  {
    presetId: "vllm",
    providerKind: "vllm",
    name: "vLLM",
    subtitle: "Serveur GPU d’entreprise à haut débit (CA privée / mTLS)",
    family: "self_hosted",
    dialect: "openai_chat_completions",
    defaultEndpoint: "https://vllm.internal/v1",
    defaultPlacement: "self_hosted_private",
    defaultLocality: "approved_remote",
    defaultAuth: "none",
    defaultMaxInflight: 4,
    supportsSelfHosted: true,
    supportsInventoryProbe: true,
    models: [
      { id: "Qwen/Qwen3-32B", capabilities: ["tools", "reasoning"] },
      { id: "meta-llama/Llama-3.3-70B-Instruct", capabilities: ["tools"] },
    ],
  },
  {
    presetId: "sglang",
    providerKind: "sglang",
    name: "SGLang",
    subtitle: "Moteur d’inférence structurée auto-hébergé",
    family: "self_hosted",
    dialect: "openai_chat_completions",
    defaultEndpoint: "https://sglang.internal/v1",
    defaultPlacement: "self_hosted_private",
    defaultLocality: "approved_remote",
    defaultAuth: "none",
    defaultMaxInflight: 4,
    supportsSelfHosted: true,
    supportsInventoryProbe: true,
    models: [{ id: "Qwen/Qwen3-32B", capabilities: ["tools", "reasoning"] }],
  },
  {
    presetId: "tgi",
    providerKind: "tgi",
    name: "Hugging Face TGI",
    subtitle: "Text Generation Inference sur votre infrastructure",
    family: "self_hosted",
    dialect: "openai_chat_completions",
    defaultEndpoint: "https://tgi.internal/v1",
    defaultPlacement: "self_hosted_private",
    defaultLocality: "approved_remote",
    defaultAuth: "none",
    defaultMaxInflight: 4,
    supportsSelfHosted: true,
    supportsInventoryProbe: true,
    models: [{ id: "tgi", capabilities: ["tools"] }],
  },
  {
    presetId: "litellm",
    providerKind: "litellm",
    name: "LiteLLM Proxy",
    subtitle: "Passerelle unifiée interne multi-fournisseurs",
    family: "self_hosted",
    dialect: "openai_chat_completions",
    defaultEndpoint: "https://litellm.internal/v1",
    defaultPlacement: "self_hosted_private",
    defaultLocality: "approved_remote",
    defaultAuth: "none",
    defaultMaxInflight: 4,
    supportsSelfHosted: true,
    supportsInventoryProbe: true,
    models: [
      { id: "gemini-2.5-flash", capabilities: ["tools", "vision"] },
      { id: "gpt-6-luna", capabilities: ["tools", "vision"] },
    ],
  },
  {
    presetId: "openai_compatible",
    providerKind: "openai_compatible",
    name: "Passerelle compatible OpenAI",
    subtitle: "Serveur interne ou proxy privé respectant /v1",
    family: "self_hosted",
    dialect: "openai_chat_completions",
    defaultEndpoint: "https://llm.internal/v1",
    defaultPlacement: "self_hosted_private",
    defaultLocality: "approved_remote",
    defaultAuth: "none",
    defaultMaxInflight: 2,
    supportsSelfHosted: true,
    supportsInventoryProbe: true,
    models: [{ id: "qwen3-32b", capabilities: ["tools"] }],
  },
  {
    presetId: "aifm_relay",
    providerKind: "aifm_relay",
    name: "Relais d’entreprise managé",
    subtitle: "Relais interne sans clé côté poste",
    family: "self_hosted",
    dialect: "openai_chat_completions",
    defaultEndpoint: "https://relay.internal/v1",
    defaultPlacement: "self_hosted_private",
    defaultLocality: "approved_remote",
    defaultAuth: "none",
    defaultMaxInflight: 2,
    supportsSelfHosted: true,
    supportsInventoryProbe: false,
    enterpriseOnly: true,
    models: [{ id: "managed-default", capabilities: ["tools", "reasoning"] }],
  },
  // Cloud (API externe chiffrée)
  {
    presetId: "gemini",
    providerKind: "google_gemini",
    name: "Google Gemini",
    subtitle: "Modèles Neon, Carbon, Gemini 2.5 & 3 via API native",
    family: "cloud",
    dialect: "google_gemini_native",
    defaultEndpoint: "https://generativelanguage.googleapis.com",
    defaultPlacement: "external_cloud",
    defaultLocality: "approved_remote",
    defaultAuth: "secret_ref",
    defaultMaxInflight: 4,
    supportsSelfHosted: false,
    supportsInventoryProbe: true,
    models: [
      {
        id: "gemini-neon",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 1.25,
        outputUsdPerMillion: 5.0,
      },
      {
        id: "gemini-carbon",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 2.5,
        outputUsdPerMillion: 10.0,
      },
      {
        id: "gemini-2.5-pro",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 1.25,
        outputUsdPerMillion: 10.0,
      },
      {
        id: "gemini-2.5-flash",
        capabilities: ["tools", "vision"],
        inputUsdPerMillion: 0.15,
        outputUsdPerMillion: 0.6,
      },
      {
        id: "gemini-2.5-flash-lite",
        capabilities: ["tools"],
        inputUsdPerMillion: 0.08,
        outputUsdPerMillion: 0.3,
      },
      {
        id: "gemini-3-pro-preview",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 2.0,
        outputUsdPerMillion: 12.0,
      },
      {
        id: "gemini-3-flash-preview",
        capabilities: ["tools", "vision"],
        inputUsdPerMillion: 0.3,
        outputUsdPerMillion: 1.2,
      },
    ],
  },
  {
    presetId: "openai",
    providerKind: "openai",
    name: "OpenAI",
    subtitle: "Familles GPT-6 & GPT-5 via API chiffrée",
    family: "cloud",
    dialect: "openai_responses",
    defaultEndpoint: "https://api.openai.com/v1",
    defaultPlacement: "external_cloud",
    defaultLocality: "approved_remote",
    defaultAuth: "secret_ref",
    defaultMaxInflight: 4,
    supportsSelfHosted: false,
    supportsInventoryProbe: true,
    models: [
      {
        id: "gpt-6.1-sol",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 2.5,
        outputUsdPerMillion: 10.0,
      },
      {
        id: "gpt-6-luna",
        capabilities: ["tools", "vision"],
        inputUsdPerMillion: 0.4,
        outputUsdPerMillion: 1.6,
      },
      {
        id: "gpt-5.4",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 2.0,
        outputUsdPerMillion: 8.0,
      },
      {
        id: "gpt-5-mini",
        capabilities: ["tools", "vision"],
        inputUsdPerMillion: 0.25,
        outputUsdPerMillion: 1.0,
      },
    ],
  },
  {
    presetId: "anthropic",
    providerKind: "anthropic",
    name: "Anthropic",
    subtitle: "Famille Claude 5 (Fable, Sonnet, Haiku)",
    family: "cloud",
    dialect: "anthropic_messages",
    defaultEndpoint: "https://api.anthropic.com/v1",
    defaultPlacement: "external_cloud",
    defaultLocality: "approved_remote",
    defaultAuth: "secret_ref",
    defaultMaxInflight: 4,
    supportsSelfHosted: false,
    supportsInventoryProbe: false,
    models: [
      {
        id: "claude-fable-5-2",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 5.0,
        outputUsdPerMillion: 25.0,
      },
      {
        id: "claude-sonnet-5-0",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 3.0,
        outputUsdPerMillion: 15.0,
      },
      {
        id: "claude-haiku-5-5",
        capabilities: ["tools", "vision"],
        inputUsdPerMillion: 0.8,
        outputUsdPerMillion: 4.0,
      },
    ],
  },
  {
    presetId: "openrouter",
    providerKind: "openrouter",
    name: "OpenRouter",
    subtitle: "Catalogue multi-modèles unifié compatible OpenAI",
    family: "cloud",
    dialect: "openai_chat_completions",
    defaultEndpoint: "https://openrouter.ai/api/v1",
    defaultPlacement: "external_cloud",
    defaultLocality: "approved_remote",
    defaultAuth: "secret_ref",
    defaultMaxInflight: 4,
    supportsSelfHosted: false,
    supportsInventoryProbe: true,
    models: [
      {
        id: "openrouter/free",
        capabilities: ["tools", "reasoning"],
        inputUsdPerMillion: 0,
        outputUsdPerMillion: 0,
      },
      {
        id: "meta-llama/llama-3.3-70b-instruct:free",
        capabilities: ["tools", "reasoning"],
        inputUsdPerMillion: 0,
        outputUsdPerMillion: 0,
      },
      {
        id: "google/gemma-3-27b-it:free",
        capabilities: ["tools", "vision"],
        inputUsdPerMillion: 0,
        outputUsdPerMillion: 0,
      },
      {
        id: "qwen/qwen3-coder:free",
        capabilities: ["tools", "reasoning"],
        inputUsdPerMillion: 0,
        outputUsdPerMillion: 0,
      },
      {
        id: "google/gemini-2.5-pro",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 1.25,
        outputUsdPerMillion: 10.0,
      },
      {
        id: "anthropic/claude-sonnet-5",
        capabilities: ["tools", "vision", "reasoning"],
        inputUsdPerMillion: 3.0,
        outputUsdPerMillion: 15.0,
      },
      {
        id: "openai/gpt-6-luna",
        capabilities: ["tools", "vision"],
        inputUsdPerMillion: 0.4,
        outputUsdPerMillion: 1.6,
      },
    ],
  },
  {
    presetId: "mistral",
    providerKind: "mistral",
    name: "Mistral AI",
    subtitle: "Modèles européens Mistral & Devstral",
    family: "cloud",
    dialect: "openai_chat_completions",
    defaultEndpoint: "https://api.mistral.ai/v1",
    defaultPlacement: "external_cloud",
    defaultLocality: "approved_remote",
    defaultAuth: "secret_ref",
    defaultMaxInflight: 4,
    supportsSelfHosted: false,
    supportsInventoryProbe: true,
    models: [
      {
        id: "mistral-large-latest",
        capabilities: ["tools", "reasoning"],
        inputUsdPerMillion: 2.0,
        outputUsdPerMillion: 6.0,
      },
      {
        id: "devstral-medium-latest",
        capabilities: ["tools"],
        inputUsdPerMillion: 0.4,
        outputUsdPerMillion: 2.0,
      },
      {
        id: "mistral-small-latest",
        capabilities: ["tools", "vision"],
        inputUsdPerMillion: 0.1,
        outputUsdPerMillion: 0.3,
      },
    ],
  },
];

export const CAPABILITY_LABELS: Readonly<Record<ModelCapability, string>> = {
  tools: "Outils",
  vision: "Vision",
  reasoning: "Raisonnement",
};

export const SOVEREIGNTY_LABELS: Readonly<Record<SovereigntyTier, string>> = {
  local: "Local",
  self_hosted: "Auto-hébergé",
  cloud: "Cloud",
};

export function modelOptionSlug(id: string): string {
  return id
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._:-]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

export function inferModelCapabilities(
  modelId: string,
  declaredCapabilities?: readonly string[],
): readonly ModelCapability[] {
  const found = new Set<ModelCapability>();
  const lower = modelId.toLowerCase();

  for (const preset of PROVIDER_WIZARD_PRESETS) {
    const match = preset.models.find((m) => m.id.toLowerCase() === lower);
    if (match) {
      for (const cap of match.capabilities) found.add(cap);
    }
  }

  for (const raw of declaredCapabilities ?? []) {
    const c = raw.toLowerCase();
    if (c.includes("tool") || c.includes("function")) found.add("tools");
    if (c.includes("vision") || c.includes("image") || c.includes("multimodal"))
      found.add("vision");
    if (c.includes("reason") || c.includes("think")) found.add("reasoning");
  }

  if (found.size === 0) {
    if (/(?:r1|o1|o3|o4|reason|think|pro|sol|fable|sonnet|neon|carbon|qwen3)/i.test(lower)) {
      found.add("reasoning");
    }
    if (/(?:vision|vl\b|gemma|gemini|claude|gpt-5|gpt-6|pixtral|llava|4o)/i.test(lower)) {
      found.add("vision");
    }
    if (/(?:qwen|llama|mistral|devstral|gpt|claude|gemini|coder|instruct)/i.test(lower)) {
      found.add("tools");
    }
  }

  return [...found];
}

export function estimateModelUsdPerMillion(
  modelId: string,
  tier: SovereigntyTier,
): { readonly input: number; readonly output: number; readonly estimated: boolean } {
  if (tier === "local" || tier === "self_hosted") {
    return { input: 0, output: 0, estimated: false };
  }
  const lower = modelId.toLowerCase();
  for (const preset of PROVIDER_WIZARD_PRESETS) {
    const match = preset.models.find((m) => m.id.toLowerCase() === lower);
    if (
      match &&
      match.inputUsdPerMillion !== undefined &&
      match.outputUsdPerMillion !== undefined
    ) {
      return {
        input: match.inputUsdPerMillion,
        output: match.outputUsdPerMillion,
        estimated: true,
      };
    }
  }
  if (/gpt-4o-mini/i.test(lower)) {
    return { input: 0.15, output: 0.6, estimated: true };
  }
  if (/gpt-4o\b/i.test(lower)) {
    return { input: 2.5, output: 10.0, estimated: true };
  }
  if (/claude-haiku/i.test(lower)) {
    return { input: 0.8, output: 4.0, estimated: true };
  }
  if (/mini|lite|flash|haiku|luna|small/i.test(lower)) {
    return { input: 0.3, output: 1.2, estimated: true };
  }
  return { input: 2.0, output: 8.0, estimated: true };
}

export function findPresetByIdOrKind(idOrKind: string): ProviderWizardPreset | undefined {
  return PROVIDER_WIZARD_PRESETS.find(
    (p) => p.presetId === idOrKind || p.providerKind === idOrKind,
  );
}

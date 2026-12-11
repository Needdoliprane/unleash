// SPDX-License-Identifier: Apache-2.0
import { list, number, record, text } from "./projections";

export type ProviderDataLocality = "local_only" | "approved_remote";

export type ProviderPlacementClass = "local_loopback" | "self_hosted_private" | "external_cloud";

export type ProviderKind =
  | "openai"
  | "anthropic"
  | "google_gemini"
  | "google_vertex"
  | "mistral"
  | "openrouter"
  | "ollama"
  | "lmstudio"
  | "llama_cpp"
  | "mlx"
  | "ramalama"
  | "localai"
  | "jan"
  | "vllm"
  | "sglang"
  | "tgi"
  | "litellm"
  | "openai_compatible"
  | "anthropic_compatible"
  | "aifm_relay";

export type ProviderTlsSummary = {
  caCertFile: string | null;
  clientCertFile: string | null;
  clientKeyFile: string | null;
};

export const PROVIDER_LABELS: ReadonlyMap<string, string> = new Map<string, string>([
  ["openai", "OpenAI"],
  ["anthropic", "Anthropic"],
  ["google_gemini", "Google Gemini"],
  ["google_vertex", "Google Vertex AI"],
  ["mistral", "Mistral AI"],
  ["openrouter", "OpenRouter"],
  ["ollama", "Ollama"],
  ["lmstudio", "LM Studio"],
  ["llama_cpp", "llama.cpp"],
  ["mlx", "MLX (Apple Silicon)"],
  ["ramalama", "RamaLama"],
  ["localai", "LocalAI"],
  ["jan", "Jan"],
  ["vllm", "vLLM"],
  ["sglang", "SGLang"],
  ["tgi", "Hugging Face TGI"],
  ["litellm", "LiteLLM Proxy"],
  ["openai_compatible", "Passerelle compatible OpenAI"],
  ["anthropic_compatible", "Passerelle compatible Anthropic"],
  ["aifm_relay", "Relais d’entreprise managé"],
]);

export const PROVIDER_DEFAULT_PLACEMENTS: ReadonlyMap<string, ProviderPlacementClass> = new Map([
  ["openai", "external_cloud"],
  ["anthropic", "external_cloud"],
  ["google_gemini", "external_cloud"],
  ["google_vertex", "external_cloud"],
  ["mistral", "external_cloud"],
  ["openrouter", "external_cloud"],
  ["ollama", "local_loopback"],
  ["lmstudio", "local_loopback"],
  ["llama_cpp", "local_loopback"],
  ["mlx", "local_loopback"],
  ["ramalama", "local_loopback"],
  ["localai", "local_loopback"],
  ["jan", "local_loopback"],
  ["vllm", "self_hosted_private"],
  ["sglang", "self_hosted_private"],
  ["tgi", "self_hosted_private"],
  ["litellm", "self_hosted_private"],
  ["openai_compatible", "self_hosted_private"],
  ["anthropic_compatible", "self_hosted_private"],
  ["aifm_relay", "self_hosted_private"],
]);

export const PROFILE_LABEL_HEADER = "X-Unleash-Profile-Label";

export function sanitizeProfileLabelHeader(raw: string): string {
  return raw
    .trim()
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/[^\x20-\x7e]+/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 120);
}

export function profileDisplayName(profile: {
  readonly model: string;
  readonly extraHeaders?: Readonly<Record<string, string>> | undefined;
}): string {
  const custom = profile.extraHeaders?.[PROFILE_LABEL_HEADER]?.trim();
  return custom && custom.length > 0 ? custom : profile.model;
}

export function providerLabel(provider: string): string {
  return PROVIDER_LABELS.get(provider) ?? provider;
}

export function placementBadgeLabel(
  placement: ProviderPlacementClass | null,
  locality: ProviderDataLocality | null,
): string | null {
  if (placement === "local_loopback") return "Local";
  if (placement === "self_hosted_private") return "Auto-hébergé";
  if (placement === "external_cloud") return "Cloud";
  if (locality === "local_only") return "Local";
  return null;
}

export function tlsBadgeLabel(tls: ProviderTlsSummary | null): string | null {
  if (!tls) return null;
  const hasCa = tls.caCertFile !== null;
  const hasMtls = tls.clientCertFile !== null && tls.clientKeyFile !== null;
  if (hasCa && hasMtls) return "CA privée + mTLS";
  if (hasCa) return "CA privée";
  if (hasMtls) return "mTLS";
  return null;
}

function dataLocality(value: unknown): ProviderDataLocality | null {
  return value === "local_only" || value === "approved_remote" ? value : null;
}

function placementClass(value: unknown): ProviderPlacementClass | null {
  return value === "local_loopback" || value === "self_hosted_private" || value === "external_cloud"
    ? value
    : null;
}

function optionalPositiveInteger(value: unknown): number | null {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 1 ? value : null;
}

function optionalString(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value.trim() : null;
}

function parseTlsSummary(value: unknown): ProviderTlsSummary | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const fields = value as Record<string, unknown>;
  const caCertFile = optionalString(fields.ca_cert_file);
  const clientCertFile = optionalString(fields.client_cert_file);
  const clientKeyFile = optionalString(fields.client_key_file);
  if (caCertFile === null && clientCertFile === null && clientKeyFile === null) {
    return null;
  }
  return { caCertFile, clientCertFile, clientKeyFile };
}

function parseExtraHeaders(value: unknown): Readonly<Record<string, string>> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return {};
  const entries: Record<string, string> = {};
  for (const [key, raw] of Object.entries(value as Record<string, unknown>)) {
    if (typeof raw === "string" && key.trim() !== "") {
      entries[key] = raw;
    }
  }
  return entries;
}

function parseDeclaredCapabilities(value: unknown): readonly string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is string => typeof item === "string" && item.trim() !== "");
}

function parseMaxInflight(fields: Record<string, unknown>): number | null {
  if (
    typeof fields.limits === "object" &&
    fields.limits !== null &&
    !Array.isArray(fields.limits)
  ) {
    const fromLimits = optionalPositiveInteger(
      (fields.limits as Record<string, unknown>).max_inflight,
    );
    if (fromLimits !== null) return fromLimits;
  }
  return optionalPositiveInteger(fields.max_inflight);
}

function parseSubjectStatus(value: unknown): "revoked" | "suspended" | null {
  return value === "revoked" || value === "suspended" ? value : null;
}

function profileIdentity(fields: Record<string, unknown>) {
  const version = number(fields.profile_version);
  if (version === 0) {
    throw new Error("Version de profil illisible");
  }
  return {
    id: text(fields.profile_id),
    version,
    reference: text(fields.profile_version_ref),
  };
}

export function profilePage(value: unknown) {
  const fields = record(value);
  return {
    profiles: list(fields.profiles).map((item) => {
      const profile = record(item);
      return {
        ...profileIdentity(profile),
        model: text(profile.model),
        provider: text(profile.provider_kind),
        dataLocality: dataLocality(profile.data_locality),
        placementClass: placementClass(profile.placement_class ?? profile.placement),
        tls: parseTlsSummary(profile.tls),
        maxInflight: parseMaxInflight(profile),
        extraHeaders: parseExtraHeaders(profile.extra_headers),
        declaredCapabilities: parseDeclaredCapabilities(profile.declared_capabilities),
        qualification: text(profile.qualification),
        subjectStatus: parseSubjectStatus(profile.subject_status),
      };
    }),
    next: fields.next_after_profile_id === null ? null : text(fields.next_after_profile_id),
  };
}

export type ProviderProfileRow = ReturnType<typeof profilePage>["profiles"][number];

export type TransportProbePhase = "connect" | "inventory" | "generation_probe";

export function transportProbeMandates(value: unknown, phase: TransportProbePhase) {
  return list(record(value).provider_probe_mandates).flatMap((item) => {
    const fields = record(item);
    if (fields.phase !== phase || fields.status !== "active") return [];

    const locality = fields.locality;
    const limits = record(fields.limits);
    const timeoutMs = number(limits.timeout_ms);
    if ((locality !== "local_only" && locality !== "approved_remote") || timeoutMs === 0) {
      throw new Error("Mandat de transport IPC illisible");
    }

    const maxCalls =
      typeof limits.max_calls === "number" && Number.isSafeInteger(limits.max_calls)
        ? limits.max_calls
        : 0;
    const maxOutputTokens =
      typeof limits.max_output_tokens === "number" && Number.isSafeInteger(limits.max_output_tokens)
        ? limits.max_output_tokens
        : 0;
    const maxCostUsdMicros =
      typeof limits.max_cost_usd_micros === "number" &&
      Number.isSafeInteger(limits.max_cost_usd_micros)
        ? limits.max_cost_usd_micros
        : 0;

    return [
      {
        reference: text(fields.mandate_ref),
        principal: text(fields.principal_id),
        scopeKind: text(fields.scope_kind),
        scopeId: text(fields.scope_id),
        profileId: text(fields.profile_id),
        profileVersion: number(fields.profile_version),
        configurationDigest: text(fields.configuration_digest),
        locality,
        timeoutMs,
        maxCalls,
        maxOutputTokens,
        maxCostUsdMicros,
      } as const,
    ];
  });
}

function observedText(value: unknown): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value !== "string") {
    throw new Error("Métadonnée de modèle IPC illisible");
  }
  return value.trim() === "" ? null : value;
}

function inventoryModels(value: unknown) {
  return list(record(value).models).map((model) => {
    const { name, details } = record(model);
    if (typeof name !== "string") {
      throw new Error("Nom de modèle IPC illisible");
    }
    const metadata = details === null || details === undefined ? null : record(details);
    return {
      name,
      format: observedText(metadata?.format),
      quantization: observedText(metadata?.quantization_level),
    };
  });
}

export type InventoryModel = ReturnType<typeof inventoryModels>[number];

export type LatestProbeOutcome = {
  probeId: string;
  phase: string;
  state: string;
  outcome: string;
  reason: string | null;
  observedAt: string | null;
};

function latestProbeOutcome(value: unknown): LatestProbeOutcome | null {
  if (value === null || value === undefined) return null;
  const fields = record(value);
  const rawTimestamp = fields.observed_at_ms;
  const observedAt =
    rawTimestamp === null || rawTimestamp === undefined
      ? null
      : new Date(number(rawTimestamp)).toISOString();
  return {
    probeId: text(fields.probe_id),
    phase: text(fields.phase),
    state: text(fields.state),
    outcome: text(fields.outcome),
    reason: observedText(fields.reason),
    observedAt,
  };
}

function outcomeLabel(value: unknown): string | null {
  if (typeof value === "string") return value.trim() || null;
  if (typeof value !== "object" || value === null) return null;
  const outcome = record(value);
  const status = outcome.terminal_kind ?? outcome.status;
  return typeof status === "string" ? status.trim() || null : null;
}

export function profileDetail(value: unknown) {
  const fields = record(value);
  return {
    ...profileIdentity(fields),
    provider: optionalString(fields.provider_kind),
    endpoint: optionalString(fields.endpoint),
    configurationDigest: observedText(fields.configuration_digest),
    configurationReceiptId: text(fields.configuration_receipt_id),
    dataLocality: dataLocality(fields.data_locality),
    placementClass: placementClass(fields.placement_class ?? fields.placement),
    tls: parseTlsSummary(fields.tls),
    maxInflight: parseMaxInflight(fields),
    extraHeaders: parseExtraHeaders(fields.extra_headers),
    declaredCapabilities: parseDeclaredCapabilities(fields.declared_capabilities),
    qualification: text(fields.qualification),
    subjectStatus: parseSubjectStatus(fields.subject_status),
    observations: list(fields.observations).map((item) => {
      const observation = record(item);
      const phase = text(observation.phase);
      const status = text(observation.status);
      return {
        id: text(observation.probe_id),
        phase,
        status,
        resultRef: text(observation.result_ref),
        generationOutcome: outcomeLabel(observation.generation),
        observedAt: new Date(number(observation.observed_at_ms)).toISOString(),
        models:
          phase === "inventory" && status === "inventory_observed"
            ? inventoryModels(observation.inventory)
            : null,
      };
    }),
    latestProbeOutcome: latestProbeOutcome(fields.latest_probe_outcome),
  };
}

export function currentProviderInventory(
  profile: ReturnType<typeof profileDetail> | null,
): InventoryModel[] | null {
  const probe = profile?.latestProbeOutcome;
  if (
    !profile ||
    probe?.phase !== "inventory" ||
    probe.state !== "ended" ||
    probe.outcome !== "succeeded"
  ) {
    return null;
  }
  return (
    profile.observations.find(
      (item) =>
        item.id === probe.probeId && item.observedAt === probe.observedAt && item.models !== null,
    )?.models ?? null
  );
}

export function isProfileDetailQualified(
  detail: ReturnType<typeof profileDetail> | null | undefined,
): boolean {
  if (!detail) return false;
  if (detail.qualification === "qualified" || detail.qualification === "ready") {
    return true;
  }
  return (
    detail.observations.some(
      (obs) =>
        obs.status === "generation_observed" &&
        obs.generationOutcome !== "refusal" &&
        obs.generationOutcome !== "invalid_contract",
    ) ||
    (detail.latestProbeOutcome?.phase === "generation_probe" &&
      detail.latestProbeOutcome.state === "ended" &&
      detail.latestProbeOutcome.outcome === "succeeded")
  );
}

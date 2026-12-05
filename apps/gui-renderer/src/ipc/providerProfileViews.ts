import { list, number, record, text } from "./projections";

export type ProviderDataLocality = "local_only" | "approved_remote";

function dataLocality(value: unknown): ProviderDataLocality | null {
  return value === "local_only" || value === "approved_remote" ? value : null;
}

function profileIdentity(fields: Record<string, unknown>) {
  const version = number(fields.profile_version);
  if (version === 0) {
    throw new Error("Version de profil IPC illisible");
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
        qualification: text(profile.qualification),
      };
    }),
    next: fields.next_after_profile_id === null ? null : text(fields.next_after_profile_id),
  };
}

export type ProviderProfileRow = ReturnType<typeof profilePage>["profiles"][number];

export type TransportProbePhase = "connect" | "inventory";

export function transportProbeMandates(value: unknown, phase: TransportProbePhase) {
  return list(record(value).provider_probe_mandates).flatMap((item) => {
    const fields = record(item);
    if (fields.phase !== phase || fields.status !== "active") return [];

    const locality = fields.locality;
    const timeoutMs = number(record(fields.limits).timeout_ms);
    if ((locality !== "local_only" && locality !== "approved_remote") || timeoutMs === 0) {
      throw new Error("Mandat de transport IPC illisible");
    }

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
    configurationDigest: observedText(fields.configuration_digest),
    configurationReceiptId: text(fields.configuration_receipt_id),
    dataLocality: dataLocality(fields.data_locality),
    qualification: text(fields.qualification),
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

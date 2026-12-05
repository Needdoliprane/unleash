// SPDX-License-Identifier: Apache-2.0

import {
  asOptionalRecord,
  asRecord,
  readOptionalNumber,
  readOptionalString,
  readString,
} from "../shared";

type SettingsPoolView = {
  readonly revision: number;
  readonly maxActiveExecutions: number;
  readonly controlReserveMode: string;
  readonly controlReservedUnits: number;
  readonly controlBurstLimit: number;
  readonly checkpointEscalationS: number;
  readonly projectWeight: number;
  readonly retentionVersion: string;
  readonly modelPolicyVersionsCount: number;
};

export function decodeSettings(value: unknown): SettingsPoolView {
  const rec = asRecord(value);
  const pool = asRecord(rec.execution_pool);
  function requiredNumber(record: Record<string, unknown>, key: string) {
    const value = readOptionalNumber(record, key);
    if (value === null || !Number.isSafeInteger(value) || value < 0)
      throw new Error("Réglage numérique indisponible");
    return value;
  }
  const reserveMode = readString(pool, "control_reserve_mode");
  if (reserveMode !== "soft" && reserveMode !== "hard")
    throw new Error("Mode de réserve indisponible");
  const retention = asOptionalRecord(rec.retention_policy);
  const modelPolicies = Array.isArray(rec.model_policy_versions) ? rec.model_policy_versions : [];
  return {
    revision: requiredNumber(rec, "revision"),
    maxActiveExecutions: requiredNumber(pool, "max_active_executions"),
    controlReserveMode: reserveMode,
    controlReservedUnits: requiredNumber(pool, "control_reserved_units"),
    controlBurstLimit: requiredNumber(pool, "control_burst_limit"),
    checkpointEscalationS: requiredNumber(pool, "checkpoint_escalation_s"),
    projectWeight: requiredNumber(pool, "project_weight"),
    retentionVersion: retention
      ? readString(retention, "policy_version", "unleash.retention.default.v1")
      : "unleash.retention.default.v1",
    modelPolicyVersionsCount: modelPolicies.length,
  };
}

export function decodeDaemonMeta(value: unknown): {
  readonly authorityGeneration: string | null;
  readonly revision: number | null;
  readonly mode: string | null;
} {
  const rec = asRecord(value);
  return {
    mode: readOptionalString(rec, "mode"),
    authorityGeneration: readOptionalString(rec, "authority_generation"),
    revision: readOptionalNumber(rec, "revision"),
  };
}

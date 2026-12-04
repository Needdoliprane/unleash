// SPDX-License-Identifier: Apache-2.0

import {
  asOptionalRecord,
  asRecord,
  readNumber,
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
  const pool = asOptionalRecord(rec.execution_pool);
  const retention = asOptionalRecord(rec.retention_policy);
  const modelPolicies = Array.isArray(rec.model_policy_versions) ? rec.model_policy_versions : [];
  return {
    revision: readNumber(rec, "revision", 1),
    maxActiveExecutions: pool ? readNumber(pool, "max_active_executions", 5) : 5,
    controlReserveMode: pool ? readString(pool, "control_reserve_mode", "soft") : "soft",
    controlReservedUnits: pool ? readNumber(pool, "control_reserved_units", 1) : 1,
    controlBurstLimit: pool ? readNumber(pool, "control_burst_limit", 2) : 2,
    checkpointEscalationS: pool ? readNumber(pool, "checkpoint_escalation_s", 60) : 60,
    projectWeight: pool ? readNumber(pool, "project_weight", 1) : 1,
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

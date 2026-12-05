// SPDX-License-Identifier: Apache-2.0
import { describe, expect, it } from "vitest";
import { decodeSettings } from "../spaces/settings/settingsReads";
const pool = {
  max_active_executions: 9,
  control_reserve_mode: "hard",
  control_reserved_units: 3,
  control_burst_limit: 4,
  checkpoint_escalation_s: 12,
  project_weight: 6,
};
describe("Lecture exacte de la capacité enregistrée", () => {
  it("conserve toutes les valeurs observées pour la prochaine mutation", () => {
    expect(decodeSettings({ revision: 17, execution_pool: pool })).toMatchObject({
      revision: 17,
      maxActiveExecutions: 9,
      controlReserveMode: "hard",
      controlReservedUnits: 3,
      controlBurstLimit: 4,
      checkpointEscalationS: 12,
      projectWeight: 6,
    });
  });
  it.each(Object.keys(pool))("refuse un réglage absent %s sans inventer sa valeur", (key) => {
    const missing = Object.fromEntries(Object.entries(pool).filter(([field]) => field !== key));
    expect(() => decodeSettings({ revision: 17, execution_pool: missing })).toThrow();
  });
  it("refuse une capacité ou révision indisponible", () => {
    expect(() => decodeSettings({ revision: 1 })).toThrow();
    expect(() => decodeSettings({ execution_pool: pool })).toThrow();
  });
});

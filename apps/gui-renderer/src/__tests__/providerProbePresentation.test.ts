// SPDX-License-Identifier: Apache-2.0
import { describe, expect, it } from "vitest";
import {
  probeOutcomeLabel,
  probePhaseLabel,
  probeReasonLabel,
} from "../ipc/providerProbePresentation";

describe("F-05 résultats des sondes", () => {
  it("distingue réussite, attente, refus et résultat inconnu", () => {
    expect(["succeeded", "pending", "refused", "unknown", "failed"].map(probeOutcomeLabel)).toEqual(
      ["Sonde réussie", "Sonde en cours", "Sonde refusée", "Résultat inconnu", "Sonde en échec"],
    );
  });
  it("explique les refus de localité et expirations sans les déclarer observations", () => {
    expect(probeReasonLabel("inference_locality_unknown")).toContain("attesté comme local");
    expect(probeReasonLabel("provider_probe_queue_deadline_expired")).toContain("délai d’attente");
    expect(probeReasonLabel(null)).toBeNull();
    expect(probeReasonLabel("future_reason")).toContain("motif technique");
    expect(probePhaseLabel("inventory")).toBe("Inventaire");
  });
});

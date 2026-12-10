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
  it("explique les motifs durables de refus et d’attente", () => {
    expect(probeReasonLabel("deadline_expired")).toBe(
      "Le délai autorisé pour la sonde est dépassé.",
    );
    expect(probeReasonLabel("daemon_draining")).toBe(
      "La sonde a été interrompue pendant l’arrêt du service local.",
    );
    expect(probeReasonLabel("pre_dispatch_aborted")).toBe(
      "La sonde a été interrompue avant de contacter le serveur.",
    );
    expect(probeReasonLabel("policy_changed")).toBe(
      "La politique a changé avant l’envoi de la sonde.",
    );
    expect(probeReasonLabel("authorization_denied")).toBe(
      "L’autorisation de lancer la sonde a été refusée.",
    );
    expect(probeReasonLabel("provider_probe_preparing")).toBe("La sonde est en préparation.");
    expect(probeReasonLabel("provider_probe_transport_unqualified")).toBe(
      "La connexion au serveur doit être qualifiée avant la sonde.",
    );
  });
  it("renvoie au motif technique sans qualifier une issue future", () => {
    expect(probeReasonLabel("future_reason")).toBe("Consultez le motif technique.");
  });
  it("explique les refus de localité et expirations sans les déclarer observations", () => {
    expect(probeReasonLabel("inference_locality_unknown")).toContain("attesté comme local");
    expect(probeReasonLabel("provider_probe_queue_deadline_expired")).toContain("délai d’attente");
    expect(probeReasonLabel(null)).toBeNull();
    expect(probePhaseLabel("inventory")).toBe("Inventaire");
  });
});

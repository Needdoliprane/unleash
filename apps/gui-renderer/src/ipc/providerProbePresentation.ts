// SPDX-License-Identifier: Apache-2.0
import type { LatestProbeOutcome } from "./providerProfileViews";

const PHASES: Readonly<Record<string, string>> = {
  validate_config: "Configuration",
  connect: "Connexion",
  inventory: "Inventaire",
  generation_probe: "Génération",
};
const OUTCOMES: Readonly<Record<string, string>> = {
  succeeded: "Sonde réussie",
  refused: "Sonde refusée",
  pending: "Sonde en cours",
  unknown: "Résultat inconnu",
  failed: "Sonde en échec",
};
const REASONS: Readonly<Record<string, string>> = {
  authorization_denied: "L’autorisation de lancer la sonde a été refusée.",
  daemon_draining: "La sonde a été interrompue pendant l’arrêt du daemon.",
  deadline_expired: "Le délai autorisé pour la sonde est dépassé.",
  policy_changed: "La politique a changé avant l’envoi de la sonde.",
  pre_dispatch_aborted: "La sonde a été interrompue avant de contacter le serveur.",
  provider_probe_preparing: "La sonde est en préparation.",
  provider_probe_transport_unqualified:
    "La connexion au serveur doit être qualifiée avant la sonde.",
  inference_locality_unknown: "Le serveur n’a pas pu être attesté comme local.",
  provider_probe_queue_deadline_expired: "Le délai d’attente avant exécution est dépassé.",
  provider_probe_deadline_expired: "Le serveur n’a pas répondu dans le délai autorisé.",
  provider_probe_cancelled: "La sonde a été arrêtée.",
  model_calls_forbidden: "La politique interdit les appels de modèle.",
  provider_probe_mandate_expired: "L’autorisation de cette sonde a expiré.",
};
export function probePhaseLabel(phase: string): string {
  return PHASES[phase] ?? "Sonde";
}
export function probeReasonLabel(reason: string | null): string | null {
  return reason ? (REASONS[reason] ?? "Consultez le motif technique.") : null;
}
export function probeOutcomeLabel(outcome: LatestProbeOutcome | string): string {
  const value = typeof outcome === "string" ? outcome : outcome.outcome;
  return OUTCOMES[value] ?? "Résultat non renseigné";
}

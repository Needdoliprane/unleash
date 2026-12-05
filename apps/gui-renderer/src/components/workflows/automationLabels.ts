// SPDX-License-Identifier: Apache-2.0

export function modeBadge(mode: string | null): { label: string; className: string } {
  if (mode === "forbidden" || mode === "replay_forbidden" || mode === "replay") {
    return {
      label: "Sans modèle · replay déterministe",
      className: "badge badge-success",
    };
  }
  if (mode === "allowed_bounded" || mode === "supervised") {
    return {
      label: "Supervision par blocs · allowed_bounded",
      className: "badge badge-attention",
    };
  }
  if (mode === "dev_workflow" || mode === "development") {
    return {
      label: "Workflow de développement · dépôt enregistré requis",
      className: "badge",
    };
  }
  return {
    label: mode ? `Mode non qualifié : ${mode}` : "Politique modèle non renseignée",
    className: "badge badge-unknown",
  };
}

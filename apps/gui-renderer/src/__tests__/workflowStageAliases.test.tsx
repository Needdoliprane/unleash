// SPDX-License-Identifier: Apache-2.0

import { render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { WorkflowRunFlowChart } from "../components/charts/WorkflowRunFlowChart";

function stage(state: string, steps: string[], percent: number, signal: string) {
  const heading = screen.getByRole("figure", { name: "Progression du workflow : état " + state });
  const timeline = Array.from(heading.querySelectorAll(".ui-flow-step"));
  expect(timeline.map((el) => el.textContent)).toEqual(["Préparation", "Exécution", "Terminé"]);
  expect(
    timeline.map((el) => el.getAttribute("data-status")),
    "le libellé et l’étape décrivent le même statut pour " + state,
  ).toEqual(steps);
  const progress = screen.getByRole("progressbar", { name: "Avancement global du workflow" });
  expect(progress).toHaveAttribute("aria-valuenow", String(percent));
  expect(heading.querySelector(".ui-flow-progress-pct")?.textContent).toBe(String(percent) + " %");
  expect(progress.firstElementChild).toHaveStyle({ width: String(percent) + "%" });
  expect(progress.firstElementChild).toHaveAttribute("data-status", signal);
}
it.each([
  {
    name: "préparation",
    states: ["prepared", "Préparé"],
    steps: ["active", "upcoming", "upcoming"],
    signal: "active",
    percent: 0,
  },
  {
    name: "en cours",
    states: ["running", "active", "En cours", "cancelling", "Annulation en cours"],
    steps: ["done", "active", "upcoming"],
    signal: "active",
    percent: 5,
  },
  {
    name: "en attente",
    states: [
      "paused",
      "waiting_approval",
      "blocked",
      "En pause",
      "Bloqué",
      "En attente d’approbation",
    ],
    steps: ["done", "paused", "upcoming"],
    signal: "paused",
    percent: 5,
  },
  {
    name: "interruption",
    states: ["failed", "cancelled", "aborted", "En erreur", "ÉCHEC", "Annulé"],
    steps: ["done", "failed", "upcoming"],
    signal: "failed",
    percent: 5,
  },
  {
    name: "achèvement",
    states: ["completed", "succeeded", "Réussi", "Terminé"],
    steps: ["done", "done", "done"],
    signal: "done",
    percent: 100,
  },
])(
  "synchronise les trois jalons et la barre dans les variantes de $name",
  ({ states, steps, signal, percent }) => {
    const view = render(<WorkflowRunFlowChart state="prepared" />);
    for (const state of states) {
      view.rerender(<WorkflowRunFlowChart state={state} />);
      stage(state, steps, percent, signal);
    }
  },
);

it("arrondit l’avancement des éléments puis attend la fin de l’étape, même quand tous les éléments ont été traités", () => {
  const view = render(<WorkflowRunFlowChart state="running" batchTotal={8} batchCompleted={0} />);
  const running = ["done", "active", "upcoming"];
  stage("running", running, 0, "active");
  for (const [count, percent] of [
    [1, 13],
    [5, 63],
    [7, 88],
    [8, 95],
  ] as const) {
    view.rerender(<WorkflowRunFlowChart state="En cours" batchTotal={8} batchCompleted={count} />);
    stage("En cours", running, percent, "active");
  }
  view.rerender(<WorkflowRunFlowChart state="Terminé" batchTotal={8} batchCompleted={8} />);
  stage("Terminé", ["done", "done", "done"], 100, "done");
});

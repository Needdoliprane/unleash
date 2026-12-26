// SPDX-License-Identifier: Apache-2.0

import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { WorkflowRunViewer } from "../components/WorkflowRunPanel";
import type { QueryResponse, TransportAdapter } from "../ipc/types";

const projectId = "11111111-1111-4111-8111-111111111111";
const runId = "22222222-2222-4222-8222-222222222222";
const stepId = "33333333-3333-4333-8333-333333333333";
const digest = "sha256:" + "a".repeat(64);
function makeLoop(
  loop_id: string,
  next_index: number,
  item_count: number,
  phase = "body",
  step_id = stepId,
) {
  return {
    loop_id,
    step_id,
    next_index,
    item_count,
    batch_start: phase === "body" ? next_index : 0,
    data_digest: digest,
    phase,
  };
}
type Loop = ReturnType<typeof makeLoop>;
const previous = makeLoop("analyse", 10, 10);
const current = makeLoop("verification", 2, 5);

afterEach(() => {
  vi.useRealTimers();
});

async function present(first: Loop[]) {
  let rows = first;
  const response = (): QueryResponse => ({
    request_id: runId,
    watermark: null,
    result: {
      project_id: projectId,
      run_id: runId,
      state: "running",
      purpose: "operational",
      revision: rows === first ? 1 : 2,
      mission_id: "44444444-4444-4444-8444-444444444444",
      workflow_version_id: "wf.lots@1",
      definition_hash: digest,
      effective_bundle_hash: digest,
      steps: [...new Set(rows.map((r) => r.step_id))].map((id) => ({
        step_id: id,
        definition_node_id: id === stepId ? "traitement" : "historique",
        state: id === stepId ? "running" : "succeeded",
      })),
      for_each_cursors: rows,
    },
  });
  const transport = {
    executeQuery: vi.fn((op: string) =>
      Promise.resolve(op === "GetRun" ? response() : { result: {} }),
    ),
    subscribeEvents: vi.fn(() => Promise.resolve({ close: vi.fn() })),
    isConnected: () => true,
    submitCommand: vi.fn(),
    close: vi.fn(),
  } as unknown as TransportAdapter;
  await act(async () => {
    render(
      <WorkflowRunViewer transport={transport} projectId={projectId} runId={runId} daemonReady />,
    );
    await Promise.resolve();
  });
  fireEvent.click(screen.getByText("Informations techniques du run"));
  return (next: Loop[]) => {
    rows = next;
  };
}
function active() {
  return screen.getByTestId("workflow-active-step-callout");
}
function lines() {
  return screen.getByTestId("run-foreach-progress");
}
function selected() {
  return lines().querySelector('[aria-current="true"]');
}
function select(label: string) {
  const option = screen.getByRole("option", { name: label });
  fireEvent.change(screen.getByRole("combobox", { name: "Lot du diagramme" }), {
    target: { value: option.getAttribute("value") },
  });
}
function bars(count: number, total: number) {
  const chart = screen.getByTestId("workflow-run-flow-chart");
  const ticks = Array.from(chart.querySelectorAll("svg text"), (e) => e.textContent);
  const numeric = ticks.filter((label) => /^\d+$/.test(label)).map(Number);
  expect(Math.max(...numeric), "les barres décrivent le lot identifié").toBe(total);
  expect(ticks.filter((label) => !/^\d+$/.test(label))).toEqual(["Réussis", "Échoués", "Restants"]);
  const width = (color: string) =>
    Number(
      chart
        .querySelector(".recharts-bar-rectangle path[fill='var(--color-" + color + ")']")
        ?.getAttribute("width") ?? 0,
    );
  const done = width("success"),
    rest = width("text-secondary");
  expect(done + rest).toBeGreaterThan(0);
  expect(done / (done + rest), "les barres décrivent le lot identifié").toBeCloseTo(
    count / total,
    6,
  );
  expect(width("danger")).toBe(0);
}

it.each([false, true])(
  "rattache le graphique et la liste à la seule boucle inachevée, ordre inversé %s",
  async (reverse) => {
    await present(reverse ? [current, previous] : [previous, current]);
    bars(2, 5);
    expect(active()).toHaveTextContent(/verification.*2 \/ 5/);
    expect(selected()).toHaveTextContent(/verification.*2 \/ 5/);
    expect(lines().children).toHaveLength(2);
    expect(Array.from(lines().children, (e) => e.textContent)).toEqual(
      reverse
        ? [
            expect.stringMatching(/verification.*2 \/ 5/),
            expect.stringMatching(/analyse.*10 \/ 10/),
          ]
        : [
            expect.stringMatching(/analyse.*10 \/ 10/),
            expect.stringMatching(/verification.*2 \/ 5/),
          ],
    );
  },
);
it("permet de comparer les lots sans réattribuer à l’étape active un lot terminé", async () => {
  await present([previous, current]);
  select("analyse");
  bars(10, 10);
  expect(selected()).toHaveTextContent(/analyse.*10 \/ 10/);
  expect(active()).toHaveTextContent(/verification.*2 \/ 5/);
  select("verification");
  bars(2, 5);
  expect(selected()).toHaveTextContent(/verification.*2 \/ 5/);
});
it("n’attribue aucun compteur arbitraire à une étape ambiguë puis suit une sélection explicite", async () => {
  vi.useFakeTimers();
  const replace = await present([makeLoop("analyse", 1, 4), current]);
  expect(
    screen.getByTestId("workflow-run-flow-chart").querySelectorAll(".recharts-bar-rectangle path"),
  ).toHaveLength(0);
  expect(active()).not.toHaveTextContent(/\d+ \/ \d+/);
  expect(selected()).toBeNull();
  select("verification");
  bars(2, 5);
  replace([makeLoop("verification", 3, 5), makeLoop("analyse", 1, 4)]);
  await act(() => vi.advanceTimersByTimeAsync(450));
  expect(selected()).toHaveTextContent(/verification.*3 \/ 5/);
  bars(3, 5);
});

it("distingue la boucle vide et une mesure nulle sur huit éléments", async () => {
  await present([makeLoop("vide", 0, 0), makeLoop("travail", 0, 8)]);
  bars(0, 8);
  expect(active()).toHaveTextContent("0 / 8");
  select("vide");
  expect(selected()).toHaveTextContent(/vide.*0 \/ 0/);
  expect(
    screen.getByTestId("workflow-run-flow-chart").querySelector(".recharts-bar-rectangle"),
  ).toBeNull();
});
it("préserve le dernier after_batch actif même si toute la collection est parcourue", async () => {
  await present([previous, makeLoop("validation", 5, 5, "after_batch")]);
  bars(5, 5);
  expect(active()).toHaveTextContent(/validation.*5 \/ 5/);
  expect(active()).toHaveAttribute("data-step-state", "running");
});
it("garde une projection mono-boucle sans sélecteur superflu", async () => {
  await present([current]);
  bars(2, 5);
  expect(active()).toHaveTextContent("2 / 5");
  expect(lines()).toHaveTextContent("2 / 5");
  expect(screen.queryByRole("combobox", { name: "Lot du diagramme" })).toBeNull();
});
it("respecte aussi la progression si les deux boucles appartiennent à deux étapes distinctes", async () => {
  await present([{ ...previous, step_id: "55555555-5555-4555-8555-555555555555" }, current]);
  bars(2, 5);
  expect(active()).toHaveTextContent(/verification.*2 \/ 5/);
  expect(screen.getByTestId("workflow-run-progress-bar")).toHaveAttribute("aria-valuenow", "50");
});

it("distingue deux propriétaires portant le même nom de boucle", async () => {
  const older = "55555555-5555-4555-8555-555555555555";
  await present([
    { ...previous, loop_id: "controle", step_id: older },
    { ...current, loop_id: "controle" },
  ]);
  bars(2, 5);
  select("controle · " + older);
  bars(10, 10);
  expect(selected()).toHaveTextContent("Lot sélectionné");
  expect(selected()).toHaveTextContent(older);
  select("controle · " + stepId);
  bars(2, 5);
  expect(selected()).toHaveTextContent(stepId);
});

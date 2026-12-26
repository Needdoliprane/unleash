// SPDX-License-Identifier: Apache-2.0
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { WorkflowScaleWorkbench } from "../components/workflows/WorkflowScaleWorkbench";
import { flattenWorkflowSteps } from "../components/workflows/workflowTierPresets";

const item = { kind: "action", id: "lire" };
function loop(maximum: number | undefined, size: number | undefined) {
  return {
    kind: "for_each",
    id: "lignes",
    max_items: maximum,
    batch_size: size,
    items: { source: "path", path: "/input/table" },
    body: item,
  };
}
function summary(body: unknown) {
  return flattenWorkflowSteps({ body })[0]?.summary;
}
it.each([
  [31, 2, "31 éléments au plus · 2 par lot"],
  [30, 10, "30 éléments au plus · 10 par lot"],
  [1, 1, "1 élément au plus · 1 par lot"],
  [10000, 1000, "10000 éléments au plus · 1000 par lot"],
] as const)("distingue la limite de %i éléments et les lots de %i", (maximum, size, expected) => {
  expect(summary(loop(maximum, size)), "le maximum porte sur les éléments de la collection").toBe(
    expected,
  );
});
it("n’attribue pas une valeur par défaut aux bornes d’un brouillon inachevé", () => {
  expect(summary(loop(undefined, 2))).toBe("Maximum non renseigné · 2 par lot");
  expect(summary(loop(19, undefined))).toBe("19 éléments au plus");
});
it("rend le nombre d’éléments et les retrouve avec le filtre de la liste structurée", () => {
  const definition = { body: loop(31, 2) };
  const update = vi.fn();
  render(
    <WorkflowScaleWorkbench
      definition={definition}
      sourceText={JSON.stringify(definition)}
      onUpdateDocument={update}
      onCloneWorkflow={vi.fn()}
      onImportWorkflowJson={vi.fn()}
      onDryRun={vi.fn()}
      dryRunReport={null}
      validationStatusLabel="Brouillon"
    />,
  );
  expect(screen.getByTestId("step-toggle-lignes")).toHaveTextContent(
    "31 éléments au plus · 2 par lot",
  );
  fireEvent.change(screen.getByTestId("workflow-step-search"), {
    target: { value: "31 éléments" },
  });
  expect(screen.getByTestId("workbench-step-row-lignes")).toBeVisible();
  expect(screen.queryByTestId("workbench-step-row-lire")).toBeNull();
  expect(update).not.toHaveBeenCalled();
});
it("conserve le libellé propre aux répétitions", () => {
  expect(summary({ kind: "repeat", id: "suite", max_iterations: 4, body: item })).toBe(
    "Répétition (max 4)",
  );
});

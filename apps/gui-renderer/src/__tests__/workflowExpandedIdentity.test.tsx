// SPDX-License-Identifier: Apache-2.0
import { useState } from "react";
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { WorkflowScaleWorkbench } from "../components/workflows/WorkflowScaleWorkbench";
import type { WorkflowDocument } from "../components/workflows/visualWorkflowEditorModel";
const item = (id: string) => ({ id, kind: "action", operation: { id: "analyse", version: 1 } });
const document = {
  workflow_id: "wf.courrier",
  body: {
    kind: "sequence",
    id: "depart",
    steps: [
      {
        kind: "parallel",
        id: "equipe",
        join: "all",
        branches: [
          { kind: "sequence", id: "gauche", steps: [item("lire"), item("copier")] },
          item("droite"),
          item("sud"),
        ],
      },
      item("publier"),
    ],
  },
};
function setup() {
  const select = vi.fn();
  function Page() {
    const [doc, update] = useState<WorkflowDocument>(document);
    return (
      <WorkflowScaleWorkbench
        definition={doc}
        sourceText={JSON.stringify(doc)}
        onUpdateDocument={update}
        onCloneWorkflow={vi.fn()}
        onImportWorkflowJson={vi.fn()}
        onDryRun={vi.fn()}
        onSelectStepOnGraph={select}
        dryRunReport={null}
        validationStatusLabel="Brouillon"
      />
    );
  }
  render(<Page />);
  return { select, user: userEvent.setup() };
}
function expanded(id: string) {
  return screen.getByTestId("step-toggle-" + id).getAttribute("aria-expanded");
}
it("suit le détail et le focus quand on déplace une branche entière", async () => {
  const { select, user } = setup();
  await user.click(screen.getByTestId("step-toggle-lire"));
  await user.click(screen.getByTestId("step-toggle-gauche"));
  await user.click(screen.getByTestId("step-move-down-gauche"));
  expect(expanded("gauche"), "le volet reste associé à son étape").toBe("true");
  expect(expanded("lire")).toBe("true");
  expect(expanded("droite")).toBe("false");
  expect(screen.getByTestId("step-move-down-gauche")).toHaveFocus();
  const row = within(screen.getByTestId("workbench-step-row-lire"));
  await user.click(row.getByRole("button", { name: "Sélectionner sur le graphe" }));
  expect(select).toHaveBeenCalledExactlyOnceWith("/body/steps/0/branches/1/steps/0");
});
it("garde une carte ouverte lors de la duplication au-dessus et ouvre la copie", async () => {
  const { user } = setup();
  await user.click(screen.getByTestId("step-toggle-copier"));
  await user.click(screen.getByTestId("step-duplicate-lire"));
  expect(expanded("copier"), "le volet reste associé à son étape").toBe("true");
  expect(expanded("lire_copie")).toBe("true");
  expect(expanded("lire")).toBe("false");
});
it("conserve un repli explicite après déplacement depuis une vue filtrée", async () => {
  const { user } = setup();
  await user.click(screen.getByTestId("workflow-expand-all"));
  await user.click(screen.getByTestId("step-toggle-copier"));
  const input = screen.getByTestId("workflow-step-search");
  fireEvent.change(input, { target: { value: "copier" } });
  await user.click(screen.getByTestId("step-move-up-copier"));
  expect(expanded("copier"), "le volet reste associé à son étape").toBe("false");
  fireEvent.change(input, { target: { value: "" } });
  expect(expanded("lire")).toBe("true");
});
it("préserve le détail par simple filtrage sans réorganisation", async () => {
  const { user } = setup();
  await user.click(screen.getByTestId("step-toggle-lire"));
  await user.click(screen.getByTestId("workflow-filter-parallel"));
  expect(screen.queryByTestId("step-toggle-lire")).toBeNull();
  await user.click(screen.getByTestId("workflow-filter-all"));
  expect(expanded("lire")).toBe("true");
  expect(expanded("copier")).toBe("false");
});

// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { VisualWorkflowEditor } from "../components/workflows/VisualWorkflowEditor";
import { removeWorkflowNode } from "../components/workflows/visualWorkflowEditorModel";
import {
  duplicateWorkflowStepAtPath,
  flattenWorkflowSteps,
} from "../components/workflows/workflowTierPresets";
import { FixtureTransport } from "../test/fixtureTransport";

function group(count: number, required?: number) {
  return {
    body: {
      kind: "parallel",
      id: "groupe",
      join: required ? "quorum" : "all",
      ...(required ? { required_successes: required } : {}),
      branches: Array.from({ length: count }, (_, i) => ({
        id: "acteur" + String(i + 1),
        kind: "action",
      })),
    },
  };
}
const first = "/body/branches/0";
function show(doc: ReturnType<typeof group>, path: string) {
  const update = vi.fn<(s: string) => void>();
  render(
    <VisualWorkflowEditor
      source={JSON.stringify(doc)}
      projectId={null}
      transport={new FixtureTransport({})}
      selectedPath={path}
      onSourceChange={update}
    />,
  );
  return update;
}
it("ne supprime pas une réussite indispensable au quorum", async () => {
  const initial = group(3, 3);
  const update = show(initial, first);
  const remove = screen.getByRole("button", { name: "Supprimer l’étape" });
  expect(remove.hasAttribute("disabled"), "le nombre de branches reste admissible").toBe(true);
  await userEvent.setup().click(remove);
  expect(update).not.toHaveBeenCalled();
  expect(removeWorkflowNode(initial, first)).toBe(initial);
});
it("supprime une branche lorsque les deux autres suffisent, sans changer le seuil", async () => {
  const initial = group(3, 2);
  const update = show(initial, first);
  await userEvent.setup().click(screen.getByRole("button", { name: "Supprimer l’étape" }));
  expect(update).toHaveBeenCalledTimes(1);
  const result: unknown = JSON.parse(update.mock.lastCall?.[0] ?? "null");
  expect(result).toEqual({ body: { ...initial.body, branches: initial.body.branches.slice(1) } });
  expect(initial.body.branches).toHaveLength(3);
});
it("garde les deux branches minimales sans quorum", () => {
  const initial = group(2);
  expect(removeWorkflowNode(initial, first)).toBe(initial);
});
it.each([49, 50])("applique le maximum de cinquante lors d’un ajout à %i branches", async (n) => {
  const update = show(group(n), "/body");
  const add = screen.getByRole("button", { name: "Ajouter une branche parallèle" });
  expect(add.hasAttribute("disabled"), "le nombre de branches reste admissible").toBe(n === 50);
  await userEvent.setup().click(add);
  expect(update).toHaveBeenCalledTimes(n === 50 ? 0 : 1);
  if (n === 49) {
    const next = JSON.parse(update.mock.lastCall?.[0] ?? "null") as ReturnType<typeof group>;
    expect(next.body.branches).toHaveLength(50);
  }
});
it("n’offre pas la duplication au bord du bloc mais autorise la copie d’un enfant de séquence", () => {
  const full = group(50);
  expect(
    flattenWorkflowSteps(full).find((s) => s.path === first)?.canDuplicate,
    "le nombre de branches reste admissible",
  ).toBe(false);
  expect(duplicateWorkflowStepAtPath(full, first)).toBeNull();
  const almost = group(49);
  expect(
    flattenWorkflowSteps(duplicateWorkflowStepAtPath(almost, first)?.document ?? null).filter(
      (s) => s.kind === "action",
    ),
  ).toHaveLength(50);
  const nested = {
    body: {
      ...full.body,
      branches: [
        { id: "sous", kind: "sequence", steps: [{ id: "fils", kind: "action" }] },
        ...full.body.branches.slice(1),
      ],
    },
  };
  const inserted = duplicateWorkflowStepAtPath(nested, first + "/steps/0");
  expect(inserted?.insertedPath).toBe(first + "/steps/1");
  expect(
    flattenWorkflowSteps(inserted?.document ?? null).find((s) => s.path === first + "/steps/0")
      ?.canDuplicate,
  ).toBe(true);
});

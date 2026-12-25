// SPDX-License-Identifier: Apache-2.0
import { expect, it } from "vitest";
import {
  flattenWorkflowSteps,
  moveWorkflowStepAtPath,
} from "../components/workflows/workflowTierPresets";
import { workflowNodeAt } from "../components/workflows/visualWorkflowEditorModel";
const action = {
  id: "collecte",
  kind: "action",
  inputs: { label: { source: "literal", value: "Lire les courriers" } },
};
const task = { id: "controle", kind: "task", inputs: { label: "Contrôle des noms" } };
const pair = { id: "lots", kind: "parallel", join: "all", branches: [action, task] };
const repeat = {
  id: "examiner",
  kind: "repeat",
  body: { ...action, id: "later" },
  max_iterations: 3,
};
const choice = {
  id: "regle",
  kind: "choice",
  cases: [{ when: { op: "exists", path: "/input/v" }, then: repeat }],
  otherwise: { id: "stop", kind: "fail", code: "STOP", message: "Valeur absente" },
};
const each = {
  id: "chaque",
  kind: "for_each",
  body: { id: "poste_1", kind: "action" },
  after_batch: { id: "trier", kind: "task", label: "Tri" },
  max_items: 3,
  batch_size: 2,
};
const definition = { body: { kind: "sequence", id: "premier", steps: [pair, choice, each] } };

it("rend tous les chemins de branche, de choix, de boucle et de clôture dans l’ordre", () => {
  const steps = flattenWorkflowSteps(definition);
  expect(steps.map((s) => [s.path, s.id, s.filterCategory, s.depth])).toEqual([
    ["/body/steps/0", "lots", "parallel", 0],
    ["/body/steps/0/branches/0", "collecte", "action", 1],
    ["/body/steps/0/branches/1", "controle", "action", 1],
    ["/body/steps/1", "regle", "choice", 0],
    ["/body/steps/1/cases/0/then", "examiner", "loop", 1],
    ["/body/steps/1/cases/0/then/body", "later", "action", 2],
    ["/body/steps/1/otherwise", "stop", "other", 1],
    ["/body/steps/2", "chaque", "loop", 0],
    ["/body/steps/2/body", "poste_1", "action", 1],
    ["/body/steps/2/after_batch", "trier", "action", 1],
  ]);
  for (const step of steps) expect(workflowNodeAt(definition, step.path)?.id).toBe(step.id);
});
it("privilégie le libellé de la donnée déclarée et conserve le message d’arrêt", () => {
  const steps = flattenWorkflowSteps(definition);
  expect(steps.map((s) => s.label)).toEqual([
    "lots",
    "Lire les courriers",
    "Contrôle des noms",
    "regle",
    "examiner",
    "Lire les courriers",
    "Valeur absente",
    "chaque",
    "poste 1",
    "Tri",
  ]);
  expect(
    flattenWorkflowSteps({
      body: {
        ...action,
        inputs: { label: { source: "path", path: "/input/nom" } },
        label: "À vérifier",
      },
    })[0]?.label,
  ).toBe("À vérifier");
});
it("conserve l’identité et les commandes disponibles des branches parallèles racines", () => {
  const root = { body: pair };
  expect(
    flattenWorkflowSteps(root).map((s) => [s.canMoveUp, s.canMoveDown]),
    "seules les branches voisines peuvent permuter",
  ).toEqual([
    [false, false],
    [false, true],
    [true, false],
  ]);
  const first = "/body/branches/0",
    second = "/body/branches/1";
  expect(moveWorkflowStepAtPath(root, first, -1)).toBeNull();
  expect(moveWorkflowStepAtPath(root, second, 1)).toBeNull();
  const moved = moveWorkflowStepAtPath(root, first, 1);
  if (!moved) throw new Error("Permutation attendue");
  expect(moved.movedPath).toBe(second);
  expect(workflowNodeAt(moved.document, second)).toEqual(action);
  expect(workflowNodeAt(moved.document, first)).toEqual(task);
  expect(moveWorkflowStepAtPath(moved.document, second, -1)).toEqual({
    document: root,
    movedPath: first,
  });
  expect(root.body.branches[0]).toBe(action);
});
it("ne déplace pas une étape obligatoire ni un ultime enfant isolé", () => {
  for (const path of [
    "/body",
    "/body/steps/1/otherwise",
    "/body/steps/2/body",
    "/body/steps/2/after_batch",
  ]) {
    for (const direction of [-1, 1] as const)
      expect(moveWorkflowStepAtPath(definition, path, direction)).toBeNull();
  }
  const rows = flattenWorkflowSteps({ body: { kind: "sequence", id: "seule", steps: [task] } });
  expect(rows[0]).toMatchObject({ canMoveUp: false, canMoveDown: false });
});

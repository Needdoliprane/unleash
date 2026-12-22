// SPDX-License-Identifier: Apache-2.0
import { expect, it } from "vitest";
import {
  buildWorkflowGraph,
  overlayRunObservations,
} from "../components/workflows/workflowGraphModel";

it("FIAB-946: indexe les observations sans relire tous les identifiants pour chaque étape", () => {
  const measured: Array<[number, number]> = [];
  for (const n of [0, 1, 10, 100, 500, 998]) {
    const steps = Array.from({ length: n }, (_, i) => ({
      id: `n${String(i)}`,
      kind: "task",
      task_type: "execute_skill",
    }));
    const graph = buildWorkflowGraph({ body: { id: "root", kind: "sequence", steps } });
    expect(graph).not.toBeNull();
    if (!graph) throw new Error("Graphe attendu");
    expect(graph.truncated).toBe(false);
    let reads = 0;
    const records = steps.map(({ id }, i) => ({
      get definition_node_id() {
        reads += 1;
        return id;
      },
      step_id: `step${String(i)}`,
      state: "running",
      step_attempt: i + 1,
    }));
    const output = overlayRunObservations(graph, { state: "running", steps: records });
    expect(output.nodes.filter((node) => node.observation?.instances === 1)).toHaveLength(n);
    measured.push([n, reads]);
  }

  const graph = buildWorkflowGraph({
    body: { id: "repeat", kind: "task", task_type: "execute_skill" },
  });
  expect(graph).not.toBeNull();
  if (!graph) throw new Error("Graphe unitaire attendu");

  const merged = overlayRunObservations(graph, {
    steps: [
      { definition_node_id: "repeat", step_id: "A", state: "running", step_attempt: 2 },
      { definition_node_id: "unrelated", step_id: "C", state: "failed" },
      { definition_node_id: "repeat", step_id: "B", state: "completed", step_attempt: 4 },
    ],
  });
  const task = merged.nodes.find((node) => node.kind === "task");
  expect(task).toBeDefined();
  if (!task) throw new Error("Nœud tâche attendu");
  expect(task.state).toBe("multiple");
  expect(task.observation).toMatchObject({ instances: 2, attempts: 4 });
  expect(task.technical?.instances).toMatchObject([{ step_id: "A" }, { step_id: "B" }]);
  expect(measured.map((row) => row[1])).toEqual(measured.map((row) => row[0]));
});

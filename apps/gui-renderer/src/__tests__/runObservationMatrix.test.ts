// SPDX-License-Identifier: Apache-2.0
import { expect, it } from "vitest";
import {
  overlayRunObservations,
  type WorkflowGraphData,
} from "../components/workflows/workflowGraphModel";

const graph: WorkflowGraphData = {
  nodes: [
    { id: "a", label: "Lire", kind: "action", row: 0, column: 0, technical: { id: "read" } },
    { id: "b", label: "Livrer", kind: "action", row: 0, column: 1, technical: { id: "ship" } },
    { id: "c", label: "Sans référence", kind: "task", row: 0, column: 2, state: "draft" },
  ],
  edges: [],
};

it("agrège les sorties de rejeu de la seule feuille observée et garde le terminal isolé", () => {
  const terminal = { definition_node_id: "ship", state: "blocked" };
  const worker = { replay_worker_id: "worker-a" };
  const actions = [
    { definition_node_id: "read", replay_worker_id: "worker-a", state: "observed_success" },
    { definition_node_id: "read", replay_worker_id: "worker-a", state: "observed_failure" },
  ];
  const { nodes } = overlayRunObservations(graph, {
    state: "running",
    replay_actions: actions,
    replay_workers: [worker, { replay_worker_id: "worker-b" }],
    terminal_observation: terminal,
  });
  expect(nodes[0]).toMatchObject({
    state: "multiple",
    observation: { workers: 1, actions: 2, instances: 0 },
    technical: { workers: [worker], actions, instances: [] },
  });
  expect(nodes[1]).toMatchObject({
    state: "blocked",
    technical: { terminal_observation: terminal },
  });
  expect(nodes[2]).not.toHaveProperty("state");
  expect(graph.nodes[2]?.state).toBe("draft");
});

it("ignore les étapes anonymes et conserve la dernière tentative numérotée connue", () => {
  const steps = [
    { step_id: "s1", definition_node_id: "read", state: "failed", step_attempt: 3 },
    { step_id: "s2", definition_node_id: "read", state: "running" },
  ];
  const { nodes } = overlayRunObservations(graph, {
    steps: [...steps, { step_id: "orphan", state: "succeeded", step_attempt: 99 }],
    replay_workers: [{ step_id: "s2" }, { step_id: "orphan" }],
  });
  expect(nodes[0]).toMatchObject({
    state: "multiple",
    observation: { attempts: 3, instances: 2, workers: 1, actions: 0 },
    technical: { instances: steps, workers: [{ step_id: "s2" }] },
  });
  expect(nodes[1]).not.toHaveProperty("state");
  expect(nodes[2]).not.toHaveProperty("observation");
});

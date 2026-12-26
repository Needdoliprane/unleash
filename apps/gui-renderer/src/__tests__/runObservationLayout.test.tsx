// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { WorkflowGraph } from "../components/workflows/WorkflowGraph";
import { buildRunObservationGraph } from "../components/workflows/workflowGraphModel";

function groupedRun() {
  const action = (id: string, worker: string, duration?: number) => ({
    action_id: id,
    action_type: "calcul_" + id,
    replay_worker_id: worker,
    state: "observed_success",
    ...(duration === undefined ? {} : { duration_ms: duration }),
  });
  return buildRunObservationGraph({
    state: "succeeded",
    mission_id: "mission",
    automation: { data_revision_id: "revision" },
    replay_workers: [
      { replay_worker_id: "nord", state: "ended" },
      { replay_worker_id: "sud", state: "ended" },
    ],
    replay_actions: [
      action("a", "sud", 0),
      action("b", "nord", 21),
      action("c", "absent"),
      action("d", "sud", 507),
      action("e", "nord", 3),
    ],
    for_each_cursors: [{ step_id: "lot", loop_id: "factures", next_index: 2, item_count: 5 }],
  });
}

it("avance les colonnes de chaque traitement indépendamment et garde les actions isolées", () => {
  const { nodes, edges } = groupedRun();
  expect(nodes.map((n) => [n.id, n.column, n.row])).toEqual([
    ["run", 0, 0],
    ["nord", 1, 0],
    ["sud", 1, 1],
    ["a", 2, 1],
    ["b", 2, 0],
    ["c", 1, 2],
    ["d", 3, 1],
    ["e", 3, 0],
    ["lot/loop/factures", 1, 3],
  ]);
  expect(edges.map((e) => [e.from, e.to])).toEqual([
    ["run", "nord"],
    ["run", "sud"],
    ["sud", "a"],
    ["nord", "b"],
    ["run", "c"],
    ["sud", "d"],
    ["nord", "e"],
    ["run", "lot/loop/factures"],
  ]);
  expect(nodes[0]?.inputs).toEqual({
    Mission: "Mission enregistrée",
    Données: "Révision de données engagée",
  });
  expect(nodes.at(-1)?.outputs).toEqual({ Traitées: 2, Total: 5 });
});

it("retrouve les durées du bon traitement au fil des sélections", async () => {
  const user = userEvent.setup();
  render(<WorkflowGraph graph={groupedRun()} title="Rapport de calcul" />);
  const buttons = Array.from(document.querySelectorAll("button[data-kind=action]"));
  expect(buttons).toHaveLength(5);
  const details = [];
  for (const button of buttons) {
    await user.click(button);
    details.push(screen.getByRole("complementary", { name: "Détail du graphe" }).textContent);
  }
  for (const [index, text] of ["0 ms", "21 ms", "Durée non observée", "507 ms", "3 ms"].entries()) {
    expect(details[index]).toContain(
      "calcul_" + "abcde".charAt(index) + " · Succès observé · " + text,
    );
  }
});

it("écarte les identités absentes sans créer de lien vide et garde une boucle sans nom", () => {
  const graph = buildRunObservationGraph({
    replay_workers: [{}],
    replay_actions: [{ action_type: "sans_id" }],
    for_each_cursors: [{}, { step_id: "lecture", next_index: 0, item_count: 7 }],
  });
  expect(graph.nodes.map((n) => n.id)).toEqual(["run", "lecture"]);
  expect(graph.edges).toEqual([{ from: "run", to: "lecture", label: "Avancement enregistré" }]);
  expect(graph.nodes[1]).toMatchObject({
    label: "Traitement par ligne",
    outputs: { Traitées: 0, Total: 7 },
  });
  expect(graph.nodes[0]?.inputs).toEqual({ Mission: "Non renseignée" });
});

it("distingue la projection vide d’un élément non structuré", () => {
  const empty = buildRunObservationGraph({});
  expect(empty.nodes.map((n) => n.id)).toEqual(["run"]);
  expect(empty.edges).toEqual([]);
  expect(() => buildRunObservationGraph({ replay_actions: [null] })).toThrow(
    "Projection IPC illisible",
  );
});

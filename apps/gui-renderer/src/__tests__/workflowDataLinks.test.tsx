// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { WorkflowGraph } from "../components/workflows/WorkflowGraph";
import {
  buildWorkflowGraph,
  overlayRunObservations,
  type WorkflowGraphData,
} from "../components/workflows/workflowGraphModel";

const sourcePath = "/results/read/outputs/table~1notes/~0tag";
const pathInput = (path: string) => ({ source: "path", path });
const action = (id: string, inputs: Record<string, unknown> = {}) => ({
  id,
  kind: "action",
  inputs,
});
const sequence = (id: string, ...steps: unknown[]) => ({ id, kind: "sequence", steps });

function graphFor(body: unknown): WorkflowGraphData {
  const graph = buildWorkflowGraph({ schema_version: "unleash.workflow.v1.2", body });
  if (!graph) throw new Error("Graphe attendu");
  return graph;
}

function dataEdges(graph: WorkflowGraphData) {
  return graph.edges.filter((edge) => edge.label === "Données");
}

function directGraph() {
  return graphFor(
    sequence(
      "route",
      action("read"),
      action("write", { "table source": pathInput(sourcePath), note: pathInput(sourcePath) }),
    ),
  );
}

describe("Passages de données du graphe", () => {
  it("regroupe les entrées de la même paire et conserve leurs pointeurs dans le graphe du run", () => {
    const graph = directGraph();
    expect(graph.edges).toContainEqual({
      from: "/body/steps/0",
      to: "/body/steps/1",
      label: "Puis",
    });
    expect(dataEdges(graph)).toEqual([
      {
        from: "/body/steps/0",
        to: "/body/steps/1",
        label: "Données",
        bindings: [
          { input: "table source", path: sourcePath },
          { input: "note", path: sourcePath },
        ],
      },
    ]);
    expect(dataEdges(overlayRunObservations(graph, { state: "running" }))).toEqual(
      dataEdges(graph),
    );
  });

  it("affiche les pointeurs au clavier et sépare le tracé des deux arêtes", async () => {
    const user = userEvent.setup();
    render(
      <WorkflowGraph
        graph={directGraph()}
        selectedNodeId="/body/steps/0"
        onSelectNode={vi.fn()}
        title="Flux de données"
      />,
    );
    const data = screen.getByRole("button", { name: "Read → Write · Données" });
    const control = screen.getByRole("button", { name: "Read → Write · Puis" });
    expect(data).toHaveAttribute("data-edge-kind", "data");
    expect(data.querySelector("path")?.getAttribute("d")).not.toBe(
      control.querySelector("path")?.getAttribute("d"),
    );
    data.focus();
    await user.keyboard("{Enter}");
    const inspector = screen.getByRole("complementary", { name: "Détail du graphe" });
    expect(within(inspector).getByRole("heading", { name: "Données", exact: true })).toBeVisible();
    expect(within(inspector).getByText("table source")).toBeVisible();
    expect(within(inspector).getAllByText(sourcePath)).toHaveLength(2);
    await user.keyboard("{Escape}");
    expect(inspector).not.toBeInTheDocument();
    expect(data).toHaveFocus();
  });

  it("suit les portées des séquences, des branches et des phases d’itération", () => {
    const graph = graphFor(
      sequence(
        "root",
        sequence("load", action("read")),
        {
          id: "split",
          kind: "parallel",
          branches: [
            sequence("left", action("a", { read: pathInput("/results/read") })),
            action("b", { left: pathInput("/results/a"), read: pathInput("/results/read") }),
          ],
        },
        {
          id: "choice",
          kind: "choice",
          cases: [{ when: { op: "exists", path: "/results/read" }, then: action("when") }],
          otherwise: action("otherwise", { sibling: pathInput("/results/when") }),
        },
        {
          id: "batch",
          kind: "for_each",
          items: pathInput("/input/rows"),
          body: sequence(
            "row",
            action("transform"),
            action("row-report", { current: pathInput("/results/transform") }),
          ),
          after_batch: action("batch-report", {
            row: pathInput("/results/transform"),
            upstream: pathInput("/results/load"),
          }),
        },
        action("done", {
          joined: pathInput("/results/split"),
          leakedBranch: pathInput("/results/a"),
          leakedBatch: pathInput("/results/batch-report"),
          aggregate: pathInput("/results/batch"),
        }),
      ),
    );
    const identities = new Map(graph.nodes.map((node) => [node.id, node.technical?.id]));
    expect(
      dataEdges(graph).map(({ from, to }) => [identities.get(from), identities.get(to)]),
    ).toEqual([
      ["read", "a"],
      ["read", "b"],
      ["transform", "row-report"],
      ["load", "batch-report"],
      ["split", "done"],
      ["batch", "done"],
    ]);
  });

  it("laisse les littéraux, les pointeurs invalides et les producteurs ambigus sans liaison", () => {
    const graph = graphFor(
      sequence(
        "root",
        action("read"),
        action("duplicate"),
        {
          id: "run-agent",
          kind: "task",
          inputs: { work: pathInput("/results/read") },
        },
        action("write", {
          absent: pathInput("/results/missing"),
          literal: { source: "literal", value: pathInput("/results/read") },
          string: "/results/read",
          future: pathInput("/results/last"),
          own: pathInput("/results/write"),
          duplicate: pathInput("/results/duplicate"),
          short: pathInput("/results"),
          malformed: pathInput("/results/read/outputs/bad~2escape"),
          fragment: pathInput("#/results/read"),
          escaped: pathInput("/results/read~1outputs"),
          launch: pathInput("/input/read"),
          item: pathInput("/items/read/value"),
          fact: pathInput("/facts/read"),
        }),
        action("duplicate"),
        action("last"),
      ),
    );
    expect(dataEdges(graph)).toEqual([]);
  });
});

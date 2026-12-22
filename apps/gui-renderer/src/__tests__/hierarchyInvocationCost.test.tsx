// SPDX-License-Identifier: Apache-2.0
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { HierarchyDiagram } from "../components/HierarchyDiagram";
import type { HierarchyAgent, InvocationRow } from "../components/hierarchyData";

vi.mock("../components/Icons", () => ({ Icon: () => null }));
vi.mock("../spaces/shared", () => ({ formatEnumLabel: (s: string) => s }));
vi.mock("../components/useRoleModelPolicy", () => ({
  useRoleModelPolicy: () => ({ kind: "empty" }),
  rolePolicyLabel: () => "",
}));
vi.mock("../components/hierarchyData", () => ({
  HIERARCHY_LEVELS: ["N+2", "N+1", "N"],
  LEVEL_ROLE: { "N+2": "Stratégie", "N+1": "Pilotage", N: "Exécution" },
}));

describe("FIAB-1061 — HierarchyDiagram compte les exécutions en une passe", () => {
  it("lit agentId au plus une fois par exécution chargée quel que soit le nombre de cartes", () => {
    const series: Array<[number, number, number]> = [];
    for (const [agentCount, rows] of [
      [0, 0],
      [1, 1],
      [3, 3],
      [3, 25],
      [6, 50],
      [9, 100],
    ] as const) {
      const agents: HierarchyAgent[] = Array.from({ length: agentCount }, (_, i) => ({
        name: `Agent ${String(i)}`,
        projectId: null,
        revision: null,
        node: {
          id: `worker-${String(i)}`,
          parentId: i < 3 ? null : `worker-${String(i - 3)}`,
          name: `Agent ${String(i)}`,
          level: i < 3 ? "N+2" : i < 6 ? "N+1" : "N",
          role: "",
          model: "",
          logicalState: "active",
          invocationState: "idle",
          depth: Math.floor(i / 3),
          hasChildren: i + 3 < agentCount,
          blockedReason: null,
        },
      }));
      let reads = 0;
      const invocations: InvocationRow[] = Array.from({ length: rows }, (_, i) => ({
        id: String(i),
        get agentId() {
          reads++;
          return i === 0 ? "worker-0" : i % 2 ? "worker-1" : "other";
        },
        sessionId: null,
        runId: null,
        waitReason: null,
        state: "running",
        attempt: 1,
        revision: null,
      }));
      const html = renderToStaticMarkup(
        <HierarchyDiagram
          agents={agents}
          invocations={invocations}
          selected={null}
          onSelect={() => {}}
        />,
      );
      expect(html.match(/data-agent-id=/g)?.length ?? 0).toBe(agentCount);
      if (agentCount > 0) expect(html).toContain("1 exécution chargée");
      if (agentCount > 1) expect(html).toContain("Aucune exécution chargée");
      if (rows >= 25) expect(html).toContain(`${String(Math.floor(rows / 2))} exécutions chargées`);
      series.push([agentCount, rows, reads]);
    }
    expect(series.map((entry) => entry[2])).toEqual(series.map((entry) => entry[1]));
  });
});

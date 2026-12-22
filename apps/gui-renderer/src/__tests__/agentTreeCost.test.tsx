// SPDX-License-Identifier: Apache-2.0
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { AgentTreePanel } from "../components/AgentTreePanel";
import type { AgentNode } from "../ipc/types";
import { buildAgentTree } from "../data/m0Fixtures";

vi.mock("@tanstack/react-virtual", () => ({
  useVirtualizer: ({ count }: { count: number }) => ({
    getVirtualItems: () =>
      Array.from({ length: Math.min(count, 8) }, (_, index) => ({ index, start: index * 36 })),
    getTotalSize: () => count * 36,
  }),
}));
vi.mock("react-aria-components", () => ({
  Input: () => null,
  Label: () => null,
  SearchField: () => null,
}));
vi.mock("../components/Skeleton", () => ({ Skeleton: () => null }));
vi.mock("../components/ui/EmptyState", () => ({ EmptyState: () => null }));
vi.mock("../spaces/shared", () => ({ formatEnumLabel: (text: string) => text }));
vi.mock("../components/hierarchyData", () => ({
  toHierarchyAgents: (nodes: AgentNode[]) => nodes.map((node) => ({ node, name: node.name })),
}));

describe("FIAB-1063 — AgentTreePanel agrège les compteurs en une seule passe", () => {
  it("ne lit logicalState qu’une seule fois par agent hors fenêtre virtualisée", () => {
    const series: Array<[number, number]> = [];
    for (const count of [0, 1, 8, 9, 30, 100, 1000]) {
      const source = buildAgentTree(count);
      let reads = 0;
      const rows: AgentNode[] = source.map((agent, i) => ({
        ...agent,
        get logicalState() {
          if (i >= 8) reads++;
          return agent.logicalState;
        },
      }));
      const html = renderToStaticMarkup(
        <AgentTreePanel
          agents={rows}
          pool={null}
          selectedAgentId={null}
          onSelectAgent={() => {}}
        />,
      );
      expect(html.match(/role="treeitem"/g)?.length ?? 0).toBe(Math.min(8, count));
      expect(html).toContain(
        `Actifs : ${String(source.filter((row) => row.logicalState === "active").length)}`,
      );
      expect(html).toContain(
        `Dormants : ${String(source.filter((row) => row.logicalState === "dormant").length)}`,
      );
      expect(html).toContain(
        `Bloqués : ${String(source.filter((row) => row.logicalState === "blocked").length)}`,
      );
      series.push([count, reads]);
    }
    expect(series.map((entry) => entry[1])).toEqual(
      series.map((entry) => Math.max(0, entry[0] - 8)),
    );
  });
});

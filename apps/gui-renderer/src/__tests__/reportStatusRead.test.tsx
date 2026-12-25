// SPDX-License-Identifier: Apache-2.0
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ReportsSpace } from "../spaces/ReportsSpace";
import { FixtureTransport } from "../test/fixtureTransport";
import type { QueryResponse } from "../ipc/types";

// Only the status of the catalogue and its independently fetched detail is exercised.
vi.mock("../components/DiffAndReportPanel", () => ({ DiffAndReportPanel: () => null }));
const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const reply = (result: unknown): QueryResponse => ({ request_id: id(1), watermark: null, result });
const row = (n: number, status: string) => ({
  report_id: id(n),
  scope: "project",
  title: "Rapport " + String(n),
  format: "json",
  status,
  revision: 1,
  created_at_ms: 1796423798535 - n,
});

it.each([
  ["complete", "partial", "Partiel"],
  ["partial", "complete", "Complet"],
  ["complete", "complete", "Complet"],
])(
  "restitue le statut du détail chargé après une liste %s et un détail %s",
  async (listed, latest, label) => {
    const bus = new FixtureTransport({
      queries: {
        ListProjects: reply([{ project_id: id(9), name: "Bilan" }]),
        ListReports: reply({ items: [row(2, listed), row(3, "complete")] }),
        SearchAutomations: reply({ items: [] }),
        GetReportSnapshot: ({ payload }) => {
          const current = payload.report_id === id(2) ? latest : "complete";
          return reply({
            ...row(payload.report_id === id(2) ? 2 : 3, current),
            sections: {},
            rows: [],
            missing_sources: current === "partial" ? ["documents", "livrables"] : [],
          });
        },
      },
    });
    bus.hold("GetReportSnapshot");
    await act(async () => {
      render(<ReportsSpace transport={bus} />);
      await Promise.resolve();
    });
    const catalogue = within(screen.getByRole("region", { name: "Rapports disponibles" }));
    const first = () => catalogue.getByRole("button", { name: /Rapport 2/u });
    expect(first()).toHaveTextContent(listed === "complete" ? "Complet" : "Partiel");
    await act(async () => {
      await bus.release("GetReportSnapshot");
    });
    expect(bus.queries("GetReportSnapshot").at(-1)?.request.payload.report_id).toBe(id(2));
    if (latest === "partial")
      expect(screen.getByText("2 sources indisponibles pour ce rapport.")).toBeVisible();
    expect.soft(first().textContent, "état confirmé du rapport choisi").toContain(label);
    expect
      .soft(screen.getByText("Statut").nextElementSibling?.textContent, "statut du détail")
      .toBe(latest);
    const other = catalogue.getByRole("button", { name: /Rapport 3/u });
    expect(other).toHaveTextContent("Complet");
    await act(async () => {
      fireEvent.click(other);
      await Promise.resolve();
    });
    expect(screen.queryByText("2 sources indisponibles pour ce rapport.")).toBeNull();
    expect(screen.getByText("Statut").nextElementSibling).toHaveTextContent("complete");
  },
);

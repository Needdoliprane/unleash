// SPDX-License-Identifier: Apache-2.0
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import type { QueryResponse } from "../ipc/types";
import { ReportsSpace } from "../spaces/ReportsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

// The catalogue owns page requests and selection. Its document viewer is unrelated.
vi.mock("../components/DiffAndReportPanel", () => ({ DiffAndReportPanel: () => null }));

const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const project = id(501);
const reply = (result: unknown): QueryResponse => ({
  request_id: project,
  watermark: null,
  result,
});
const row = (n: number) => ({
  report_id: id(n),
  scope: "project",
  title: "Relevé " + String(n),
  format: "json",
  status: "complete",
  revision: 1,
  created_at_ms: 1796423798535 - n,
});
async function openReports(target: number | null, mode: "overlap" | "retry" | "single") {
  let retried = false;
  const bus = new FixtureTransport({
    queries: {
      ListProjects: reply([{ project_id: project, name: "Atlas" }]),
      ListReports: ({ payload }) => {
        if (mode === "single") return reply({ items: [row(1)] });
        if (!payload.opaque_cursor)
          return reply({
            items: Array.from({ length: 50 }, (_, i) => row(i + 1)),
            next_cursor: "off:50",
          });
        if (mode === "retry" && !retried) {
          retried = true;
          throw new Error("Page non disponible");
        }
        return reply({ items: [...(mode === "overlap" ? [row(50)] : []), row(51), row(52)] });
      },
      SearchAutomations: reply({ items: [] }),
      GetReportSnapshot: ({ payload }) =>
        reply({
          report_id: payload.report_id,
          scope: "project",
          title: "Bilan",
          status: "complete",
          sections: {},
          rows: [],
        }),
    },
  });
  await act(async () => {
    render(
      <NavigationTargetContext.Provider
        value={
          target === null ? null : { kind: "report", projectId: project, id: id(target), nonce: 1 }
        }
      >
        <ReportsSpace transport={bus} />
      </NavigationTargetContext.Provider>,
    );
    await Promise.resolve();
  });
  return bus;
}

function catalogue() {
  return within(screen.getByRole("region", { name: "Rapports disponibles" }));
}
async function press(button: HTMLElement) {
  await act(async () => {
    fireEvent.click(button);
    await Promise.resolve();
  });
}
function more() {
  const control = catalogue().queryByRole("button", { name: "Charger les rapports suivants" });
  expect(control, "suite du catalogue ListReports").not.toBeNull();
  if (!control) throw new Error("Page attendue");
  return control;
}

it("retrouve le rapport demandé sur la deuxième page sans ouvrir de substitut ni dupliquer le chevauchement", async () => {
  const bus = await openReports(52, "overlap");
  expect(bus.queries("GetReportSnapshot")).toHaveLength(0);
  expect(catalogue().getAllByRole("listitem")).toHaveLength(50);
  await press(more());
  expect(bus.queries("ListReports").map((c) => c.request.payload.opaque_cursor)).toEqual([
    undefined,
    "off:50",
  ]);
  expect(catalogue().getAllByRole("listitem")).toHaveLength(52);
  expect(catalogue().getByRole("button", { name: /Relevé 52/u })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
  expect(bus.queries("GetReportSnapshot").map((c) => c.request.payload.report_id)).toEqual([
    id(52),
  ]);
  expect(catalogue().queryByRole("button", { name: "Charger les rapports suivants" })).toBeNull();
});

it("réessaie la page en erreur et conserve le rapport initial jusqu’au choix suivant", async () => {
  const bus = await openReports(null, "retry");
  expect(bus.queries("GetReportSnapshot")[0]?.request.payload.report_id).toBe(id(1));
  await press(more());
  await press(catalogue().getByRole("button", { name: "Réessayer la lecture" }));
  expect(bus.queries("ListReports").map((c) => c.request.payload.opaque_cursor)).toEqual([
    undefined,
    "off:50",
    "off:50",
  ]);
  expect(catalogue().getAllByRole("listitem")).toHaveLength(52);
  expect(catalogue().getByRole("button", { name: /Relevé 1\D/u })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
  await press(catalogue().getByRole("button", { name: /Relevé 51/u }));
  expect(bus.queries("GetReportSnapshot").at(-1)?.request.payload.report_id).toBe(id(51));
});

it("ne propose pas de page fantôme après une réponse complète", async () => {
  const bus = await openReports(null, "single");
  expect(catalogue().getAllByRole("listitem")).toHaveLength(1);
  expect(catalogue().queryByRole("button", { name: "Charger les rapports suivants" })).toBeNull();
  expect(bus.queries("ListReports")).toHaveLength(1);
});

it("reprend au début en actualisant le catalogue et n’invente pas de rapport cible", async () => {
  const bus = await openReports(52, "overlap");
  await press(more());
  expect(bus.queries("GetReportSnapshot").at(-1)?.request.payload.report_id).toBe(id(52));
  await press(screen.getByRole("button", { name: "Actualiser" }));
  expect(bus.queries("ListReports").at(-1)?.request.payload).toEqual({});
  expect(catalogue().getAllByRole("listitem")).toHaveLength(50);
  expect(catalogue().getByRole("status")).toHaveTextContent("absent de cette page");
  expect(
    bus.queries("GetReportSnapshot").every((c) => c.request.payload.report_id === id(52)),
  ).toBe(true);
});

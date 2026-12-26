// SPDX-License-Identifier: Apache-2.0

import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ModelCostComparisonChart } from "../components/charts/ModelCostComparisonChart";
import type { ProviderProfileRow } from "../ipc/providerProfileViews";

beforeEach(() => {
  vi.stubGlobal("matchMedia", (query: string) => ({
    media: query,
    matches: true,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
});
afterEach(() => {
  vi.unstubAllGlobals();
});

function fixture(model: string, local = false): ProviderProfileRow {
  return {
    id: (local ? "local-" : "externe-") + model,
    version: 1,
    reference: "simulation",
    model,
    provider: "exemple",
    dataLocality: local ? "local_only" : "approved_remote",
    placementClass: local ? "local_loopback" : "external_cloud",
    tls: null,
    maxInflight: null,
    extraHeaders: {},
    declaredCapabilities: [],
    qualification: "qualified",
    subjectStatus: null,
  };
}

const mini = fixture("atelier-tarif-alpha-mini");
const standard = fixture("atelier-tarif-beta");

function columns() {
  return Array.from(document.querySelectorAll("svg text")).filter(
    (node) => !node.textContent.endsWith("$"),
  );
}
function axis() {
  return columns().map((node) => node.textContent);
}
function matrix() {
  const table = screen.getByRole("table", { name: "Tarifs indicatifs en USD / 1M jetons" });
  return Array.from(table.querySelectorAll("tr"), (row) =>
    Array.from(row.cells, (cell) => cell.textContent),
  );
}

function checkBars(inputs: readonly number[], outputs: readonly number[]) {
  const groups = Array.from(columns(), (el) => Number(el.getAttribute("x")));
  const values = Array.from(document.querySelectorAll("svg text"), (el) => el.textContent).filter(
    (label) => label.endsWith("$"),
  );
  expect(values).toEqual(["0$", "2$", "4$", "6$", "8$"]);
  expect(screen.getByText("Jetons d’entrée").querySelector(".ui-chart-dot-indigo")).toBeTruthy();
  expect(screen.getByText("Jetons de sortie").querySelector(".ui-chart-dot-primary")).toBeTruthy();
  const firstOutputHeight = Number(
    document
      .querySelector('path[name="Sortie (USD/1M)"][fill="var(--chart-series-primary)"]')
      ?.getAttribute("height"),
  );
  const bars = Array.from(document.querySelectorAll(".recharts-bar-rectangle path"));
  expect(bars).toHaveLength(inputs.length + outputs.length);
  const reference = Math.max(...bars.map((el) => Number(el.getAttribute("height"))));
  expect(firstOutputHeight).toBeGreaterThan(0);
  expect(reference).toBeGreaterThan(0);
  for (const [name, color, expected] of [
    ["Entrée", "indigo", inputs],
    ["Sortie", "primary", outputs],
  ] as const) {
    const series = bars.filter((el) => el.getAttribute("name") === name + " (USD/1M)");
    expect(series).toHaveLength(expected.length);
    series.forEach((rect, i) => {
      expect(rect.getAttribute("fill")).toBe("var(--chart-series-" + color + ")");
      const x = Number(rect.getAttribute("x")) + Number(rect.getAttribute("width")) / 2;
      const nearest = groups.map((t) => Math.abs(t - x));
      expect(nearest.indexOf(Math.min(...nearest))).toBe(i);
      expect((Number(rect.getAttribute("height")) * 8) / reference).toBeCloseTo(
        expected[i] ?? Number.NaN,
        6,
      );
    });
  }
}

const header = ["Repère", "Modèle", "Placement", "Entrée", "Sortie"];
it.each([false, true])(
  "rattache les barres aux tarifs des modèles dont le début coïncide, ordre inversé %s",
  (reverse) => {
    const order = reverse ? [standard, mini] : [mini, standard];
    render(<ModelCostComparisonChart profiles={order} />);
    checkBars(reverse ? [2, 0.3] : [0.3, 2], reverse ? [8, 1.2] : [1.2, 8]);
    expect(axis(), "chaque groupe renvoie à un modèle identifiable").toEqual(["M1", "M2"]);
    const first = [mini.model, "Cloud", "0,3", "1,2"];
    const second = [standard.model, "Cloud", "2", "8"];
    expect(matrix(), "chaque groupe renvoie à un modèle identifiable").toEqual([
      header,
      ["M1", ...(reverse ? second : first)],
      ["M2", ...(reverse ? first : second)],
    ]);
  },
);

it("distingue deux variantes compactées par le nom de famille", () => {
  const a = fixture("qwen2.5-coder-grand");
  const b = fixture("qwen2.5-coder-mini");
  render(<ModelCostComparisonChart profiles={[a, b]} />);
  checkBars([2, 0.3], [8, 1.2]);
  expect(axis()).toEqual(["M1", "M2"]);
  expect(matrix()).toEqual([
    header,
    ["M1", a.model, "Cloud", "2", "8"],
    ["M2", b.model, "Cloud", "0,3", "1,2"],
  ]);
});

it("garde le prix nul du même identifiant en local et restaure les graduations courtes sans collision", () => {
  const low = fixture("court", true);
  const paid = fixture("court");
  const view = render(<ModelCostComparisonChart profiles={[low, paid]} />);
  expect(axis()).toEqual(["M1", "M2"]);
  expect(matrix()).toEqual([
    header,
    ["M1", "court", "Local", "0", "0"],
    ["M2", "court", "Cloud", "2", "8"],
  ]);
  expect(screen.getByText("1 / 2")).toBeVisible();
  view.rerender(<ModelCostComparisonChart profiles={[low, fixture("grand")]} />);
  expect(axis()).toEqual(["court", "grand"]);
  expect(screen.queryByRole("table")).toBeNull();
});

it("laisse les libellés lisibles et les séries correctement ordonnées quand les noms diffèrent", () => {
  render(<ModelCostComparisonChart profiles={[fixture("grand"), fixture("mini")]} />);
  checkBars([2, 0.3], [8, 1.2]);
  expect(axis()).toEqual(["grand", "mini"]);
  expect(screen.queryByRole("table")).toBeNull();
});

it("numérote aussi les références de comparaison sans les confondre avec les entrées à zéro", () => {
  const a = fixture("atelier-tarif-alpha", true);
  const b = {
    ...fixture("atelier-tarif-beta", true),
    placementClass: "self_hosted_private" as const,
  };
  render(<ModelCostComparisonChart profiles={[a, b]} />);
  expect(axis()).toEqual(["M1", "M2", "M3", "M4", "M5"]);
  expect(matrix()).toEqual([
    header,
    ["M1", a.model, "Local", "0", "0"],
    ["M2", b.model, "Auto-hébergé", "0", "0"],
    ["M3", "Gemini Flash (réf.)", "Référence", "0,15", "0,6"],
    ["M4", "GPT-6 Luna (réf.)", "Référence", "0,4", "1,6"],
    ["M5", "Claude Haiku (réf.)", "Référence", "0,8", "4"],
  ]);
});

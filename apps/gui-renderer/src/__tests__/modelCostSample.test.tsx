// SPDX-License-Identifier: Apache-2.0

import { render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { ModelCostComparisonChart } from "../components/charts/ModelCostComparisonChart";
import type { ProviderProfileRow } from "../ipc/providerProfileViews";
import { RuntimeContext, useRuntimeContext } from "../ipc/runtimeContext";

function entry(index: number): ProviderProfileRow {
  const model = "local-" + String(index);
  return {
    id: model,
    version: 1,
    reference: "simulation",
    model,
    provider: "exemple",
    dataLocality: "local_only",
    placementClass: "local_loopback",
    tls: null,
    maxInflight: null,
    extraHeaders: {},
    declaredCapabilities: [],
    qualification: "qualified",
    subjectStatus: null,
  };
}

const fixtures = Array.from({ length: 7 }, (_, i) => entry(i + 1));
const refs = ["Gemini Flash (réf.)", "GPT-6 Luna (réf.)", "Claude Haiku (réf.)"];
const three = "Graphique limité aux trois premiers profils.";
const six = "Graphique limité aux six premiers profils.";

function Comparison({ rows, only }: { rows: readonly ProviderProfileRow[]; only: boolean }) {
  const runtime = useRuntimeContext();
  return (
    <RuntimeContext.Provider value={{ ...runtime, localOnlyEnforced: only }}>
      <ModelCostComparisonChart profiles={rows} />
    </RuntimeContext.Provider>
  );
}
function labels() {
  return Array.from(document.querySelectorAll("svg text"), (e) => e.textContent).filter(
    (t) => !t.endsWith("$"),
  );
}
it.each([
  [false, 3, 3, null],
  [false, 4, 3, three],
  [false, 7, 3, three],
  [true, 4, 4, null],
  [true, 6, 6, null],
  [true, 7, 6, six],
] as const)(
  "mode local seul %s, %i entrées à zéro et %i entrées tracées",
  (only, n, shown, notice) => {
    const rows = fixtures.slice(0, n);
    render(<Comparison rows={rows} only={only} />);
    expect(screen.getByText("0,00 $")).toBeVisible();
    expect(labels()).toEqual([
      ...rows.slice(0, shown).map((row) => row.model),
      ...(only ? [] : refs),
    ]);
    expect(
      screen.queryByText(/^Graphique limité/)?.textContent ?? null,
      "le périmètre tronqué du dessin doit être annoncé",
    ).toBe(notice);
  },
);

it("réévalue l’échantillon et le bilan lors d’un changement d’ordre puis du passage à trois lignes", () => {
  const view = render(<Comparison rows={fixtures} only={false} />);
  expect(labels()).toEqual(["local-1", "local-2", "local-3", ...refs]);
  view.rerender(<Comparison rows={[...fixtures].reverse()} only={false} />);
  expect(labels()).toEqual(["local-7", "local-6", "local-5", ...refs]);
  expect(screen.getByText("0,00 $")).toBeVisible();
  expect(
    screen.queryByText(/^Graphique limité/)?.textContent,
    "le périmètre tronqué du dessin doit être annoncé",
  ).toBe(three);
  view.rerender(<Comparison rows={fixtures.slice(0, 3)} only={false} />);
  expect(screen.queryByText(/^Graphique limité/)).toBeNull();
  expect(labels()).toEqual(["local-1", "local-2", "local-3", ...refs]);
});

it("sépare les références par défaut, le prix observé nul et le bilan complet quand la septième ligne est tarifée", () => {
  const view = render(<Comparison rows={[]} only={false} />);
  expect(labels()).toEqual(["Modèle local", ...refs]);
  expect(screen.getByText("en local (références cloud affichées)")).toBeVisible();
  expect(screen.queryByText(/^Graphique limité/)).toBeNull();
  view.rerender(<Comparison rows={[]} only />);
  expect(labels()).toEqual(["Modèle local"]);
  expect(screen.queryByText(/^Graphique limité/)).toBeNull();
  const paid: ProviderProfileRow = {
    ...entry(8),
    model: "grand",
    placementClass: "external_cloud",
    dataLocality: "approved_remote",
  };
  view.rerender(<Comparison rows={[...fixtures.slice(0, 6), paid]} only={false} />);
  expect(screen.getByText("6 / 7")).toBeVisible();
  expect(screen.getByText(six)).toBeVisible();
  expect(labels()).toEqual(["local-1", "local-2", "local-3", "local-4", "local-5", "local-6"]);
});

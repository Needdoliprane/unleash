// SPDX-License-Identifier: Apache-2.0

import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { CapacityGaugeChart } from "../components/charts/CapacityGaugeChart";
import { readFileSync } from "node:fs";
const styles = readFileSync("src/styles/ui2026.css", "utf8");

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

function activeArc() {
  return screen
    .getByTestId("capacity-gauge-chart")
    .querySelector('path.recharts-radial-bar-sector[name="Exécutions actives"]');
}

function legendColor(text: string) {
  const marker = screen.getByText(text).querySelector<HTMLElement>(".ui-chart-dot");
  expect(marker).toBeInTheDocument();
  if (marker?.style.backgroundColor) return marker.style.backgroundColor;
  // jsdom n'applique pas les var() de la feuille globale. Lire la règle du marqueur effectivement rendu.
  for (const rule of styles.matchAll(/\.(ui-chart-dot-[a-z]+)\s*\{\s*background:\s*([^;]+);/g)) {
    if (rule[1] && marker?.classList.contains(rule[1])) return rule[2];
  }
  return undefined;
}

it.each([
  [12, 20, "success"],
  [13, 20, "attention"],
  [16, 20, "attention"],
  [17, 20, "danger"],
  [20, 20, "danger"],
  [11, 17, "attention"],
  [11, 13, "danger"],
] as const)(
  "à %i sur %i, associe le même signal à la légende et à l’arc %s",
  (active, limit, tone) => {
    render(<CapacityGaugeChart activeSlots={active} configuredLimit={limit} hardMaxLimit={50} />);
    const color = "var(--color-" + tone + ")";
    expect(activeArc()).toHaveAttribute("fill", color);
    expect(legendColor("Limite : " + String(limit) + " sur 50")).toBe(
      "var(--chart-series-primary)",
    );
    expect(
      legendColor("En cours : " + String(active)),
      "la légende suit la couleur de l’arc actif",
    ).toBe(color);
  },
);

it("change la couleur avec le taux d’occupation et garde l’arc proportionnel au plafond absolu", () => {
  const view = render(
    <CapacityGaugeChart activeSlots={13} configuredLimit={15} hardMaxLimit={50} />,
  );
  const data = activeArc()?.getAttribute("d");
  expect(data).toBeTruthy();
  expect(activeArc()).toHaveAttribute("fill", "var(--color-danger)");
  view.rerender(<CapacityGaugeChart activeSlots={13} configuredLimit={25} hardMaxLimit={50} />);
  expect(screen.getByText("50% du plafond")).toBeVisible();
  expect(activeArc()?.getAttribute("d")).toBe(data);
  expect(activeArc()).toHaveAttribute("fill", "var(--color-success)");
  expect(legendColor("En cours : 13")).toBe("var(--color-success)");
  view.rerender(<CapacityGaugeChart activeSlots={13} configuredLimit={25} hardMaxLimit={40} />);
  expect(screen.getByText("63% du plafond")).toBeVisible();
  expect(activeArc()?.getAttribute("d")).toBeTruthy();
  expect(activeArc()?.getAttribute("d")).not.toBe(data);
});

it("distingue la mesure absente du zéro observé et conserve la réserve nulle", () => {
  const view = render(
    <CapacityGaugeChart
      activeSlots={null}
      configuredLimit={7}
      controlReservedUnits={0}
      controlReserveMode="soft"
    />,
  );
  expect(screen.queryByText(/^En cours/)).toBeNull();
  expect(screen.getByText("7 / 50")).toBeVisible();
  expect(screen.getByText("Réserve : 0 (souple)")).toBeVisible();
  expect(activeArc()).toBeNull();
  view.rerender(
    <CapacityGaugeChart
      activeSlots={0}
      configuredLimit={7}
      controlReservedUnits={2}
      controlReserveMode="hard"
      compact
    />,
  );
  expect(screen.getByText("0 / 7")).toBeVisible();
  expect(screen.getByText("En cours : 0")).toBeVisible();
  expect(screen.getByText("Réserve : 2 (dure)")).toBeVisible();
  expect(activeArc()).toBeNull();
  view.rerender(<CapacityGaugeChart activeSlots={null} configuredLimit={7} />);
  expect(screen.queryByText(/^Réserve/)).toBeNull();
  expect(screen.queryByText(/^En cours/)).toBeNull();
});

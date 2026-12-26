// SPDX-License-Identifier: Apache-2.0

import { act, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ChartFrame } from "../components/charts/ChartFrame";
import { CapacityGaugeChart } from "../components/charts/CapacityGaugeChart";
import { WorkflowRunFlowChart } from "../components/charts/WorkflowRunFlowChart";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function watch() {
  const monitored = new Map<Element, () => void>();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      private node?: Element;
      constructor(private readonly callback: () => void) {}
      observe(node: Element) {
        this.node = node;
        monitored.set(node, this.callback);
      }
      disconnect() {
        if (this.node) monitored.delete(this.node);
      }
    },
  );
  return monitored;
}

function measured(width: number) {
  return new DOMRect(0, 0, width, 150);
}
function change(registry: Map<Element, () => void>, node: Element, width: number) {
  const notify = registry.get(node);
  if (!notify) throw new Error("Conteneur non observé");
  vi.spyOn(node, "getBoundingClientRect").mockReturnValue(measured(width));
  act(() => {
    notify();
  });
}

it("prend la largeur entière inférieure au premier dessin même sans observateur", () => {
  vi.stubGlobal("ResizeObserver", undefined);
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(measured(391.99));
  render(
    <ChartFrame height={184}>
      {({ width, height }) => <svg aria-label="Rendu" width={width} height={height} />}
    </ChartFrame>,
  );
  const chart = screen.getByLabelText("Rendu");
  expect(chart.getAttribute("width"), "largeur disponible sans dépassement").toBe("391");
  expect(chart).toHaveAttribute("height", "184");
  expect(chart.parentElement).toHaveStyle({ minHeight: "184px" });
});

it("garde la dernière largeur exploitable quand un panneau devient trop étroit et se rétablit à sa réouverture", () => {
  const registry = watch();
  const view = render(
    <ChartFrame height={156} className="mesure">
      {({ width }) => <output>{width}</output>}
    </ChartFrame>,
  );
  const out = screen.getByRole("status");
  const panel = out.parentElement;
  if (!panel) throw new Error("Panneau absent");
  expect(panel).toHaveClass("ui-chart-canvas", "mesure");
  expect(out.textContent).toBe("320");
  change(registry, panel, 40.9);
  expect(out.textContent).toBe("320");
  change(registry, panel, 41);
  expect(out.textContent).toBe("41");
  change(registry, panel, 678);
  expect(out.textContent).toBe("678");
  change(registry, panel, 0);
  expect(out.textContent).toBe("678");
  Object.defineProperty(panel, "clientWidth", { configurable: true, value: 219 });
  change(registry, panel, 0);
  expect(out.textContent).toBe("219");
  change(registry, panel, 412);
  expect(out.textContent).toBe("412");
  view.unmount();
  expect(registry.has(panel)).toBe(false);
});

it("redimensionne indépendamment la jauge et le graphique des lots, sans modifier les quantités", () => {
  const registry = watch();
  const view = render(
    <>
      <CapacityGaugeChart compact activeSlots={3} configuredLimit={8} />
      <WorkflowRunFlowChart state="running" batchTotal={8} batchCompleted={3} />
    </>,
  );
  const gauge = screen.getByTestId("capacity-gauge-chart").querySelector(".ui-chart-canvas");
  const flow = screen.getByTestId("workflow-run-flow-chart").querySelector(".ui-chart-canvas");
  if (!gauge || !flow) throw new Error("Graphiques absents");
  const dimensions = (node: Element) =>
    ["width", "height"].map((k) => node.querySelector(".recharts-surface")?.getAttribute(k));
  expect(dimensions(gauge)).toEqual(["260", "156"]);
  expect(dimensions(flow)).toEqual(["320", "110"]);
  change(registry, flow, 501);
  expect(dimensions(flow)).toEqual(["501", "110"]);
  expect(dimensions(gauge)).toEqual(["260", "156"]);
  change(registry, gauge, 333);
  expect(dimensions(gauge)).toEqual(["333", "156"]);
  expect(dimensions(flow)).toEqual(["501", "110"]);
  expect(screen.getByText("En cours : 3")).toBeVisible();
  expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "38");
  view.unmount();
  expect(registry.has(flow) || registry.has(gauge)).toBe(false);
});

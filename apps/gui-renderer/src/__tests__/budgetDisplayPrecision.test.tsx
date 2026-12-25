// SPDX-License-Identifier: Apache-2.0
import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { BudgetSettings } from "../spaces/settings/BudgetSettings";
import { summarizeWorkflowScale } from "../components/workflows/workflowTierPresets";
import type { GuiCommandInput, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const id = "00000000-0000-4000-8000-000000000221";
const query = (result: unknown): QueryResponse => ({ request_id: id, watermark: null, result });
const numberPart = (s: string) => s.replace(/[^0-9,]/gu, "");

it.each([
  ["0", "0,00", 0],
  ["0,000001", "0,000001", 1],
  ["0.004999", "0,004999", 4999],
  ["1,005", "1,005", 1005000],
  ["12,345678", "12,345678", 12345678],
  ["9007199254,740991", "9007199254,740991", Number.MAX_SAFE_INTEGER],
] as const)("affiche et transmet le même plafond pour %s USD", async (text, expected, micros) => {
  const bus = new FixtureTransport({
    queries: {
      GetDaemonStatus: query({ authority_generation: id }),
      ReadSettings: query({
        revision: 2,
        execution_pool: {
          max_active_executions: 5,
          control_reserve_mode: "soft",
          control_reserved_units: 1,
          control_burst_limit: 1,
          checkpoint_escalation_s: 30,
          project_weight: 1,
        },
      }),
      ListProviderProfiles: query({ profiles: [] }),
    },
    commands: {
      SetSettings: (req: GuiCommandInput) => ({
        receipt_id: id,
        command_id: req.command_id,
        aggregate_id: req.aggregate_id,
        state: "completed",
        new_revision: req.expected_revision + 1,
        operation_id: null,
        event_cursor: { stream_id: id, sequence: 1 },
        accepted_at: "2026-12-11T09:00:00Z",
      }),
    },
  });
  await act(async () => {
    render(<BudgetSettings transport={bus} />);
    await Promise.resolve();
  });
  fireEvent.change(screen.getByLabelText("Nouveau plafond en USD"), { target: { value: text } });
  const chart = screen.getByTestId("budget-allocation-chart");
  const metric = numberPart(chart.querySelector("strong")?.textContent ?? "");
  const label = numberPart(chart.getAttribute("aria-label") ?? "");
  const thresholds = chart.getAttribute("aria-description");
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Enregistrer le budget" }));
    await Promise.resolve();
  });
  expect(bus.commands("SetSettings")).toHaveLength(1);
  expect(bus.commands("SetSettings")[0]?.request.payload.patch).toMatchObject({
    budget_account: { limit_micros: micros },
  });
  expect(metric, "plafond visible en USD").toBe(expected);
  expect(label, "plafond accessible en USD").toBe(expected);
  if (micros === 1) {
    expect(thresholds).toContain("0,0000007");
    expect(thresholds).toContain("0,0000009");
  }
});

it("conserve chaque unité des 256 derniers plafonds du schéma de workflow", () => {
  const errors: string[] = [];
  for (let n = Number.MAX_SAFE_INTEGER - 255; n <= Number.MAX_SAFE_INTEGER; n += 1) {
    const digits = String(n);
    const expected =
      digits.slice(0, -6) + "," + digits.slice(-6).replace(/0+$/u, "").padEnd(2, "0");
    const actual = numberPart(
      summarizeWorkflowScale({ budget: { max_cost_microusd: n } }).maxCostUsd,
    );
    if (actual !== expected) errors.push(expected + " → " + actual);
  }
  expect(errors.length, "plafonds distincts altérés").toBe(0);
});

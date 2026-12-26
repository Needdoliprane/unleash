// SPDX-License-Identifier: Apache-2.0
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { ReportComparison } from "../spaces/ReportComparison";
import { decodeReportChoices, decodeReportSnapshot } from "../spaces/reportPresentation";
import type { QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const project = "00000000-0000-4000-8000-000000000101";
const left = "00000000-0000-4000-8000-000000000102";
const right = "00000000-0000-4000-8000-000000000103";
const stream = "00000000-0000-4000-8000-000000000104";
const reply = (result: unknown): QueryResponse => ({
  request_id: stream,
  watermark: { stream_id: stream, sequence: 11 },
  result,
});
function report(id: string, second: boolean) {
  return {
    report_id: id,
    status: "complete",
    title: id === left ? "Origine" : "Comparaison",
    scope: "project",
    format: "json",
    created_at_ms: second ? 1000 : 2000,
    sections: {
      outcome: {
        runs: second
          ? { succeeded: 3, failed: 1, total: 4 }
          : { succeeded: 1, failed: 2, total: 3 },
      },
      evidence: { missing_count: second ? 1 : 0, observations_count: second ? 5 : 3 },
      uncertainties: {
        blocking_alerts_count: second ? 0 : 1,
        unknown_actions_count: second ? 2 : 1,
      },
    },
  };
}
async function compare(reverse = false) {
  const first = report(left, reverse),
    second = report(right, !reverse);
  const transport = new FixtureTransport({
    queries: {
      GetReportSnapshot: reply(second),
      CompareReports: ({ payload }) =>
        reply(
          payload.opaque_cursor
            ? {
                entries: [
                  { key: "discovery", summary: "discovery (unavailable)" },
                  { key: "autre", summary: "libellé externe" },
                  { key: "suite", summary: "suite (brouillon" },
                ],
                missing_sections: ["archive"],
                truncated: false,
              }
            : {
                entries: [
                  { key: "outcome", summary: "outcome (modified)" },
                  { key: "evidence", summary: "evidence (modified)" },
                  { key: "uncertainties", summary: "uncertainties (modified)" },
                  { key: "deliverables", summary: "deliverables (unchanged)" },
                ],
                missing_sections: ["rapport", "ligne"],
                truncated: true,
                next_cursor: "suite",
              },
        ),
    },
  });
  const user = userEvent.setup();
  render(
    <ReportComparison
      reports={decodeReportChoices({ items: [first, second] })}
      projectId={project}
      reportId={left}
      projectName="Projet"
      leftSnapshot={decodeReportSnapshot(first)}
      attempt={0}
      transport={transport}
    />,
  );
  await user.click(screen.getByText("Comparer avec un autre rapport", { selector: "summary" }));
  await user.click(screen.getByRole("combobox", { name: "Rapport de comparaison" }));
  await user.keyboard("{ArrowDown}");
  await user.click(await screen.findByRole("option", { name: /Comparaison/ }));
  const results = await screen.findByRole("region", { name: "Résultats de la comparaison" });
  return { user, transport, results };
}
it.each([false, true])(
  "distingue la direction de lecture et la signification des variations, valeurs inversées %s",
  async (reverse) => {
    const { results } = await compare(reverse);
    const statuses = [
      ["Exécutions réussies", 2, "success", "neutral"],
      ["Exécutions échouées", -1, "success", "danger"],
      ["Exécutions recensées", 1, "neutral", "neutral"],
      ["Sources manquantes", 1, "danger", "success"],
      ["Observations", 2, "neutral", "neutral"],
      ["Alertes bloquantes", -1, "success", "danger"],
      ["Actions au résultat inconnu", 1, "danger", "success"],
    ] as const;
    await within(results).findByLabelText("Évolution de Exécutions réussies");
    for (const [name, value, direct, inverse] of statuses) {
      const delta = reverse ? -value : value;
      const target = within(results).getByLabelText("Évolution de " + name);
      expect(target.textContent).toBe((delta > 0 ? "+" : "−") + String(Math.abs(delta)));
      expect(target.getAttribute("data-tone"), "le signal suit la nature de la mesure").toBe(
        reverse ? inverse : direct,
      );
      expect(target.getAttribute("data-direction")).toBe(delta > 0 ? "increase" : "decrease");
    }
    expect(within(results).getByLabelText("Bilan de cette page de comparaison")).toHaveTextContent(
      "3 sections modifiées · 1 section inchangée",
    );
    expect(within(results).getByText("2 sources indisponibles pour la comparaison.")).toBeVisible();
  },
);
it("remplace les mesures et la synthèse de la page, garde l’ordre demandé puis revient en tête", async () => {
  const { results, user, transport } = await compare();
  await user.click(within(results).getByRole("button", { name: "Page suivante" }));
  const next = await screen.findByRole("region", { name: "Résultats de la comparaison" });
  expect(within(next).getByLabelText("Bilan de cette page de comparaison")).toHaveTextContent(
    "1 section indisponible",
  );
  expect(within(next).getByText("libellé externe")).toBeVisible();
  expect(within(next).getByText("suite (brouillon")).toBeVisible();
  expect(within(next).queryByLabelText("Évolution de Exécutions réussies")).toBeNull();
  expect(within(next).getByText("Une source indisponible pour la comparaison.")).toBeVisible();
  await user.click(within(next).getByRole("button", { name: "Première page" }));
  expect(await screen.findByLabelText("Évolution de Exécutions réussies")).toHaveTextContent("+2");
  const request = { left_report_id: left, right_report_id: right };
  expect(transport.queries("CompareReports").map((call) => call.request.payload)).toEqual([
    request,
    { ...request, opaque_cursor: "suite" },
    request,
  ]);
  expect(transport.queries("GetReportSnapshot")).toHaveLength(1);
});

// SPDX-License-Identifier: Apache-2.0
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { ReportComparison } from "../spaces/ReportComparison";
import { decodeReportSnapshot, decodeReportChoices } from "../spaces/reportPresentation";
import { FixtureTransport } from "../test/fixtureTransport";

const project = "00000000-0000-4000-8000-000000000101";
const leftId = "00000000-0000-4000-8000-000000000102";
const rightId = "00000000-0000-4000-8000-000000000103";
const unavailable = "Précision insuffisante";

function costReport(id: string, field: string, amount: string) {
  const section = JSON.parse('{"status":"complete","' + field + '":' + amount + "}") as unknown;
  return {
    report_id: id,
    status: "complete",
    scope: "project",
    sections: { costs: section },
    rows: [],
  };
}

it.each(["reported_micros", "reserved_micros"])(
  "ne publie pas une valeur arrondie pour %s",
  (field) => {
    const read = (raw: string) =>
      decodeReportSnapshot(costReport(leftId, field, raw)).sections[0]?.measures[0]?.value;
    expect(read("0")).toBe(0);
    expect(read("null")).toBeUndefined();
    expect(read("9007199254740991")).toBe(Number.MAX_SAFE_INTEGER);
    expect(read("9007199254740993"), "coût entier non représentable").toBe(unavailable);
    expect(read("9223372036854775807")).toBe(unavailable);
  },
);

const cases = [
  {
    left: "9007199254740990",
    right: "9007199254740991",
    pair: "9007199254740990 → 9007199254740991",
    delta: "+1",
    reverse: false,
  },
  {
    left: "9007199254740991",
    right: "9007199254740990",
    pair: "9007199254740991 → 9007199254740990",
    delta: "−1",
    reverse: true,
  },
  {
    left: "9007199254740991",
    right: "9007199254740993",
    pair: "9007199254740991 → Précision insuffisante",
    delta: null,
    reverse: false,
  },
  {
    left: "9007199254740993",
    right: "9007199254740991",
    pair: "Précision insuffisante → 9007199254740991",
    delta: null,
    reverse: true,
  },
  {
    left: "0",
    right: "9007199254740993",
    pair: "0 → Précision insuffisante",
    delta: null,
    reverse: false,
  },
  {
    left: "9007199254740993",
    right: "0",
    pair: "Précision insuffisante → 0",
    delta: null,
    reverse: true,
  },
  {
    left: "9007199254740992",
    right: "9007199254740993",
    pair: "Précision insuffisante → Précision insuffisante",
    delta: null,
    reverse: false,
  },
  {
    left: "9007199254740993",
    right: "9007199254740992",
    pair: "Précision insuffisante → Précision insuffisante",
    delta: null,
    reverse: true,
  },
] as const;

for (const [field, label] of [
  ["reported_micros", "Coût déclaré (µUSD)"],
  ["reserved_micros", "Budget réservé (µUSD)"],
] as const) {
  it.each(cases)(
    field + " : rapport ouvert $left vers rapport comparé $right",
    async ({ left, right, pair, delta, reverse }) => {
      const user = userEvent.setup();
      const [opened, compared] = reverse
        ? ([rightId, leftId] as const)
        : ([leftId, rightId] as const);
      const rows = [
        { report_id: leftId, title: "Janvier" },
        { report_id: rightId, title: "Mars" },
      ].map((r) => ({ ...r, status: "complete", scope: "project", format: "json", revision: 1 }));
      const reply = (result: unknown) => ({ request_id: project, watermark: null, result });
      const fixture = new FixtureTransport({
        queries: {
          GetReportSnapshot: reply(costReport(compared, field, right)),
          CompareReports: reply({
            left_report_id: opened,
            right_report_id: compared,
            entries: [{ key: "costs", summary: "costs (modified)" }],
            missing_sections: [],
            truncated: false,
          }),
        },
      });
      render(
        <ReportComparison
          projectId={project}
          projectName="Essais"
          transport={fixture}
          reportId={opened}
          reports={decodeReportChoices({ items: rows })}
          attempt={0}
          leftSnapshot={decodeReportSnapshot(costReport(opened, field, left))}
        />,
      );
      await user.click(screen.getByText("Comparer avec un autre rapport", { selector: "summary" }));
      await user.click(screen.getByRole("combobox", { name: "Rapport de comparaison" }));
      await user.keyboard("{ArrowDown}");
      await user.click(await screen.findByRole("option", { name: reverse ? /Janvier/u : /Mars/u }));
      const comparison = within(
        await screen.findByRole("region", { name: "Résultats de la comparaison" }),
      );
      expect(fixture.queries("CompareReports").map((c) => c.request.payload)).toEqual([
        { left_report_id: opened, right_report_id: compared },
      ]);
      expect(fixture.queries("GetReportSnapshot").map((c) => c.request.payload)).toEqual([
        { report_id: compared },
      ]);
      const values = comparison.getByText(label).nextElementSibling;
      expect(values?.tagName).toBe("DD");
      expect(values?.firstElementChild?.textContent, "montants dans le sens ouvert → comparé").toBe(
        pair,
      );
      const deltaNode = comparison.queryByLabelText("Évolution de " + label);
      if (delta === null) {
        expect(deltaNode, "aucune différence chiffrée").toBeNull();
        expect(values?.textContent).toBe(pair);
      } else {
        expect(deltaNode?.textContent).toBe(delta);
        expect(deltaNode).toHaveAttribute("data-direction", reverse ? "decrease" : "increase");
        expect(values?.textContent).toBe(pair + delta);
      }
    },
  );
}

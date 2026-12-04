// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { GuiQueryInput, QueryResponse } from "../ipc/types";
import { ReportsSpace } from "../spaces/ReportsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "0de5eed0-0000-4000-8000-000000000001";
const LEFT = "000001d1-01ff-4a6b-8000-000000000004";
const RIGHT = "000001d1-01ff-4a6b-8000-00000000000d";
const STREAM = "000001e4-c7ef-4676-8000-000000000002";
const BEFORE_DIGEST = `sha256:${"a".repeat(64)}`;
const AFTER_DIGEST = `sha256:${"b".repeat(64)}`;

function reply(result: unknown): QueryResponse {
  return { request_id: STREAM, watermark: { stream_id: STREAM, sequence: 23 }, result };
}

function summary(reportId: string, createdAt: number) {
  return {
    report_id: reportId,
    title: `project ${PROJECT}`,
    scope: "project",
    status: "complete",
    format: "json",
    revision: 1,
    created_at_ms: createdAt,
  };
}

function snapshot({ payload }: GuiQueryInput) {
  const second = payload.report_id === RIGHT;
  return reply({
    ...summary(second ? RIGHT : LEFT, second ? 1796423813437 : 1796423798535),
    subject_kind: "project",
    subject_id: PROJECT,
    project_id: PROJECT,
    as_of_sequence: second ? 23 : 21,
    sections: {
      outcome: {
        status: "complete",
        runs: { total: 1, active: second ? 0 : 1, cancelled: second ? 1 : 0 },
      },
      evidence: { status: "complete", observations_count: 0 },
    },
    rows: [],
    missing_sources: [],
    content_hash: second ? AFTER_DIGEST : BEFORE_DIGEST,
  });
}

function transport(withComparison: boolean, leftIsMarkdown = false) {
  return new FixtureTransport({
    queries: {
      ListProjects: reply([{ project_id: PROJECT, name: "Atlas" }]),
      ListReports: reply({
        items: [
          { ...summary(LEFT, 1796423798535), format: leftIsMarkdown ? "markdown" : "json" },
          ...(withComparison ? [summary(RIGHT, 1796423813437)] : []),
        ],
      }),
      GetReportSnapshot: (request) =>
        leftIsMarkdown && request.payload.report_id === LEFT
          ? reply({
              ...summary(LEFT, 1796423798535),
              subject_id: PROJECT,
              project_id: PROJECT,
              format: "markdown",
              sections: { requested: ["outcome", "evidence"] },
              rows: [],
              missing_sources: [],
            })
          : snapshot(request),
      CompareReports: ({ payload }) => {
        const markdownFirst = payload.left_report_id === LEFT;
        const status = leftIsMarkdown ? (markdownFirst ? "added" : "removed") : "modified";
        return reply({
          left_report_id: payload.left_report_id,
          right_report_id: payload.right_report_id,
          entries: [
            {
              key: "outcome",
              summary: `outcome (${status})`,
              left_verdict: leftIsMarkdown && markdownFirst ? undefined : BEFORE_DIGEST,
              right_verdict: leftIsMarkdown && !markdownFirst ? undefined : AFTER_DIGEST,
            },
          ],
          missing_sections: [],
          truncated: false,
        });
      },
    },
  });
}

describe("Rapports projetés par le daemon", () => {
  it("affiche les mesures d’un rapport scellé qui ne contient aucune ligne de verdict", async () => {
    render(<ReportsSpace transport={transport(false)} />);
    const reader = await screen.findByTestId("markdown-ast-report");
    expect(within(reader).getByRole("heading", { name: "Rapport du projet Atlas" })).toBeVisible();
    const outcome = await screen.findByRole("region", { name: "Résultat" });
    expect(within(outcome).getByText("Exécutions actives").parentElement).toHaveTextContent("1");
    expect(within(outcome).getByText("Exécutions annulées").parentElement).toHaveTextContent("0");
    expect(screen.getByText(PROJECT)).not.toBeVisible();
  });

  it("montre le verdict du daemon et les mesures avant et après, avec les empreintes repliées", async () => {
    const user = userEvent.setup();
    const fixture = transport(true);
    render(<ReportsSpace transport={fixture} />);
    await user.click(
      await screen.findByText("Comparer avec un autre rapport", { selector: "summary" }),
    );
    await user.click(screen.getByRole("combobox", { name: "Rapport de comparaison" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: /Rapport du projet Atlas/ }));
    const comparison = await screen.findByRole("region", { name: "Résultats de la comparaison" });
    expect(within(comparison).getByText("Modifiée")).toBeVisible();
    expect(within(comparison).getByText("Exécutions actives").parentElement).toHaveTextContent(
      "1 → 0",
    );
    expect(within(comparison).getByText("Exécutions annulées").parentElement).toHaveTextContent(
      "0 → 1",
    );
    expect(within(comparison).getByText(BEFORE_DIGEST)).not.toBeVisible();
    expect(within(comparison).getByText(AFTER_DIGEST)).not.toBeVisible();
    expect(
      fixture.queries("GetReportSnapshot").map((query) => query.request.payload.report_id),
    ).toEqual(expect.arrayContaining([LEFT, RIGHT]));
  });

  it("distingue la présence d’une section JSON d’un changement entre rapports au format Markdown", async () => {
    const user = userEvent.setup();
    render(<ReportsSpace transport={transport(true, true)} />);
    expect(await screen.findByText(/Sections indisponibles dans cette projection/)).toBeVisible();
    expect(screen.queryByRole("region", { name: "requested" })).not.toBeInTheDocument();

    async function compare() {
      await user.click(screen.getByText("Comparer avec un autre rapport", { selector: "summary" }));
      await user.click(screen.getByRole("combobox", { name: "Rapport de comparaison" }));
      await user.keyboard("{ArrowDown}");
      await user.click(await screen.findByRole("option", { name: /Rapport du projet Atlas/ }));
    }

    await compare();
    expect(await screen.findByText("Présente dans le second rapport")).toBeVisible();
    const reports = screen.getByRole("region", { name: "Rapports disponibles" });
    const second = within(reports).getAllByRole("button", { name: /Rapport du projet Atlas/ })[1];
    if (!second) throw new Error("Second rapport indisponible dans la fixture.");
    await user.click(second);
    await compare();
    expect(await screen.findByText("Présente dans le premier rapport")).toBeVisible();
  });
});

// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { GuiQueryInput, QueryResponse } from "../ipc/types";
import { ReportsSpace } from "../spaces/ReportsSpace";
import { reportChoiceLabel } from "../spaces/reportPresentation";
import { NavigationTargetContext } from "../ipc/navigationTarget";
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

function snapshot({ payload }: GuiQueryInput, missing: string[] = []) {
  const second = payload.report_id === RIGHT;
  return reply({
    ...summary(second ? RIGHT : LEFT, second ? 1796423813437 : 1796423798535),
    status: missing.length ? "partial" : "complete",
    subject_kind: "project",
    subject_id: PROJECT,
    project_id: PROJECT,
    as_of_sequence: second ? 23 : 21,
    sections: {
      outcome: {
        status: "complete",
        runs: {
          total: 1,
          active: second ? 0 : 1,
          cancelled: second ? 1 : 0,
          ...(second ? { succeeded: 1 } : {}),
        },
      },
      evidence: { status: "complete", observations_count: 0 },
    },
    rows: [{ key: "000001d1-01ff-4a6b-8000-000000000022", verdict: "observed_success" }],
    missing_sources: missing,
    content_hash: second ? AFTER_DIGEST : BEFORE_DIGEST,
  });
}

function transport(withComparison: boolean, leftIsMarkdown = false, missing: string[] = []) {
  return new FixtureTransport({
    commands: {
      ExportReport: ({ command_id, aggregate_id }) => ({
        receipt_id: STREAM,
        command_id,
        aggregate_id,
        state: "completed",
        new_revision: 1,
        result_ref: null,
        operation_id: null,
        accepted_at: "2026-12-04T20:00:00Z",
        event_cursor: { stream_id: STREAM, sequence: 24 },
      }),
    },
    queries: {
      ListProjects: reply([{ project_id: PROJECT, name: "Atlas" }]),
      ListReports: reply({
        items: [
          {
            ...summary(LEFT, 1796423798535),
            status: missing.length ? "partial" : "complete",
            format: leftIsMarkdown ? "markdown" : "json",
          },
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
          : snapshot(request, request.payload.report_id === LEFT ? missing : []),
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
  it("distingue deux instantanés au même titre et à la même seconde dans le champ sélectionné", () => {
    const shared = {
      title: "Rapport",
      scope: "project",
      status: "complete",
      format: "json",
      revision: 1,
      capturedAt: 1796423798535,
    };
    const first = reportChoiceLabel({ ...shared, reportId: LEFT }, "Atlas");
    const second = reportChoiceLabel({ ...shared, reportId: RIGHT }, "Atlas");
    expect(first).not.toBe(second);
    expect(first).toMatch(/^#000000000004 · Rapport · /);
    expect(second).toMatch(/^#00000000000d · Rapport · /);
    const date = new Date(shared.capturedAt).toLocaleString("fr-FR", {
      dateStyle: "medium",
      timeStyle: "medium",
    });
    expect(first, "FIAB-1552 (T9-19): instant du rapport dans la sélection").toContain(date);
    expect(second).toContain(date);
  });
  it("ouvre le rapport ciblé par une activité puis conserve le choix manuel", async () => {
    const user = userEvent.setup();
    const fixture = transport(true);
    render(
      <NavigationTargetContext.Provider
        value={{ kind: "report", id: RIGHT, projectId: PROJECT, nonce: 1 }}
      >
        <ReportsSpace transport={fixture} />
      </NavigationTargetContext.Provider>,
    );
    await screen.findByRole("region", { name: "Résultat" });
    expect(fixture.queries("GetReportSnapshot").at(-1)?.request.payload.report_id).toBe(RIGHT);
    const reports = screen.getByRole("region", { name: "Rapports disponibles" });
    const selected = () =>
      within(reports)
        .getAllByRole("button", { name: /Rapport du projet Atlas/ })
        .map((row) => row.getAttribute("aria-pressed"));
    expect(selected(), "FIAB-1550 (T9-17): rapport ciblé depuis l’activité").toEqual([
      "false",
      "true",
    ]);
    const first = within(reports).getAllByRole("button", { name: /Rapport du projet Atlas/ })[0];
    if (!first) throw new Error("Rapport absent");
    await user.click(first);
    expect(fixture.queries("GetReportSnapshot").at(-1)?.request.payload.report_id).toBe(LEFT);
    expect(selected(), "FIAB-1550 (T9-17): rapport sélectionné manuellement").toEqual([
      "true",
      "false",
    ]);
    const actions = screen.getByRole("region", { name: "Actions pour le rapport sélectionné" });
    await user.selectOptions(within(actions).getByLabelText("Format d’export"), "json");
    await user.click(within(actions).getByRole("button", { name: "Exporter" }));
    const sent = fixture.commands("ExportReport");
    expect(sent).toHaveLength(1);
    expect(sent[0]?.request, "FIAB-1549 (T9-16): format choisi et rapport courant").toMatchObject({
      aggregate_id: LEFT,
      payload: { format: "json" },
    });
  });
  it("décrit les deux sources manquantes du rapport partiel (FIAB-1551)", async () => {
    render(<ReportsSpace transport={transport(false, false, ["observations", "livrables"])} />);
    await screen.findByTestId("markdown-ast-report");
    expect(
      screen.queryByText(/sources? indisponibles? pour ce rapport/i)?.textContent,
      "FIAB-1551 (T9-18): nombre de sources absentes du relevé",
    ).toBe("2 sources indisponibles pour ce rapport.");
  });
  it("affiche les mesures d’un rapport scellé et traduit ses verdicts", async () => {
    render(<ReportsSpace transport={transport(false)} />);
    const reader = await screen.findByTestId("markdown-ast-report");
    expect(within(reader).getByRole("heading", { name: "Rapport du projet Atlas" })).toBeVisible();
    expect(within(reader).getByText(/Succès observé/)).toBeVisible();
    expect(within(reader).queryByText(/observed_success/)).not.toBeInTheDocument();
    const outcome = await screen.findByRole("region", { name: "Résultat" });
    expect(
      within(outcome).getByText("Exécutions actives").nextElementSibling?.textContent,
      "R3-13: exact count of active runs",
    ).toBe("1");
    expect(within(outcome).getByText("Exécutions annulées").nextElementSibling?.textContent).toBe(
      "0",
    );
    expect(screen.getByText(PROJECT)).not.toBeVisible();
  });

  it("V2-41 ouvre le formulaire depuis son libellé complet sans demander de réparation", async () => {
    const user = userEvent.setup();
    const fixture = transport(false);
    render(<ReportsSpace transport={fixture} />);

    await screen.findByTestId("markdown-ast-report");
    const actions = screen.getByRole("region", { name: "Actions pour le rapport sélectionné" });
    const summary = within(actions).getByText("Réparation d’automatisation", {
      selector: "summary",
    });
    expect(summary).toHaveAccessibleName("Réparation d’automatisation");
    const request = within(actions).getByText("Demander une réparation");
    expect(request).not.toBeVisible();

    await user.click(summary);
    expect(request).toBeVisible();
    expect(summary).toHaveFocus();

    await user.click(summary);
    expect(request).not.toBeVisible();
    expect(summary).toHaveFocus();
    expect(fixture.commands("RepairAutomation")).toHaveLength(0);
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
    expect(screen.getByRole("combobox", { name: "Rapport de comparaison" })).toHaveAttribute(
      "value",
      expect.stringContaining("#00000000000d"),
    );
    expect(within(comparison).getByLabelText("Instantanés comparés")).toHaveTextContent(
      "#000000000004",
    );
    expect(within(comparison).getByLabelText("Instantanés comparés")).toHaveTextContent(
      "#00000000000d",
    );
    expect(within(comparison).getByText("Exécutions actives").parentElement).toHaveTextContent(
      "1 → 0",
    );
    expect(within(comparison).getByText("Exécutions annulées").parentElement).toHaveTextContent(
      "0 → 1",
    );
    expect(
      within(comparison).getByLabelText("Bilan de cette page de comparaison"),
    ).toHaveTextContent("1 section modifiée");
    expect(within(comparison).getByLabelText("Évolution de Exécutions actives")).toHaveTextContent(
      "−1",
    );
    expect(within(comparison).getByLabelText("Évolution de Exécutions annulées")).toHaveTextContent(
      "+1",
    );
    expect(within(comparison).getByText("Exécutions réussies").parentElement).toHaveTextContent(
      "Non renseigné → 1",
    );
    expect(
      within(comparison).queryByLabelText("Évolution de Exécutions réussies"),
    ).not.toBeInTheDocument();
    expect(within(comparison).getByText(BEFORE_DIGEST)).not.toBeVisible();
    expect(within(comparison).getByText(AFTER_DIGEST)).not.toBeVisible();
    expect(
      fixture.queries("GetReportSnapshot").map((query) => query.request.payload.report_id),
    ).toEqual(expect.arrayContaining([LEFT, RIGHT]));
    expect(
      within(comparison).getByText(
        "Évolution du rapport ouvert vers le rapport de comparaison, même si ce dernier est plus ancien.",
      ),
    ).toBeVisible();
    const reports = screen.getByRole("region", { name: "Rapports disponibles" });
    const newer = within(reports).getAllByRole("button", { name: /Rapport du projet Atlas/ })[1];
    if (!newer) throw new Error("Rapport récent indisponible");
    await user.click(newer);
    await user.click(screen.getByText("Comparer avec un autre rapport", { selector: "summary" }));
    await user.click(screen.getByRole("combobox", { name: "Rapport de comparaison" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: /Rapport du projet Atlas/ }));
    const reverse = await screen.findByRole("region", { name: "Résultats de la comparaison" });
    expect(within(reverse).getByText("Exécutions actives").parentElement).toHaveTextContent(
      "0 → 1",
    );
    expect(within(reverse).getByLabelText("Évolution de Exécutions actives")).toHaveTextContent(
      "+1",
    );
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

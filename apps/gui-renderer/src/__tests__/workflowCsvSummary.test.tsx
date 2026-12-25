// SPDX-License-Identifier: Apache-2.0
import { act, render, screen, within } from "@testing-library/react";
import { expect, it } from "vitest";
import { WorkflowRunViewer } from "../components/WorkflowRunPanel";
import { FixtureTransport } from "../test/fixtureTransport";

const project = "00000000-0000-4000-8000-000000000101";
const run = "00000000-0000-4000-8000-000000000102";
const digest = "sha256:" + "a".repeat(64);

async function show(replayActions: unknown[]) {
  const transport = new FixtureTransport({
    queries: {
      GetRun: {
        request_id: run,
        watermark: null,
        result: {
          project_id: project,
          run_id: run,
          mission_id: "00000000-0000-4000-8000-000000000103",
          workflow_version_id: "wf.factures@1",
          purpose: "operational",
          state: "succeeded",
          revision: 2,
          definition_hash: digest,
          effective_bundle_hash: digest,
          replay_actions: replayActions,
        },
      },
    },
  });
  await act(async () => {
    render(<WorkflowRunViewer transport={transport} projectId={project} runId={run} />);
    await Promise.resolve();
  });
  expect(screen.getByTestId("workflow-run-progress-bar")).toHaveAttribute("aria-valuenow", "100");
}

function labels(group: HTMLElement) {
  return Array.from(group.querySelectorAll("dt")).map((term) => [
    term.textContent,
    term.nextElementSibling?.textContent,
  ]);
}

it("restitue les unités mineures de deux colonnes en respectant les chaînes décimales du producteur", async () => {
  const summary = {
    amount_totals: [
      {
        column: "net",
        delta_minor: "-7",
        left_total_minor: "9007199254740993",
        right_total_minor: "9007199254741000",
      },
      {
        column: "taxe",
        delta_minor: "0",
        left_total_minor: "-22",
        right_total_minor: "-22",
      },
    ],
    duplicate_count: 0,
    left_row_count: 4,
    matched_count: 2,
    mismatch_count: 1,
    missing_left_count: 0,
    missing_right_count: 1,
    right_row_count: 3,
  };
  await show([
    {
      action_id: "compare",
      state: "observed_success",
      outputs: {
        report_complete: true,
        all_matched: false,
        mutation_count: 0,
        summary,
      },
    },
  ]);
  const section = screen.getByRole("region", { name: "Résultat du rapprochement CSV" });
  expect(within(section).getByText("Rapport complet")).toBeVisible();
  expect(within(section).getByText("Écarts détectés")).toBeVisible();
  expect(
    within(section)
      .getAllByRole("heading", { level: 5 })
      .map((h) => h.textContent),
  ).toEqual(["Totaux · net", "Totaux · taxe"]);
  expect(labels(section)).toEqual([
    ["Lignes à gauche", "4"],
    ["Lignes à droite", "3"],
    ["Lignes concordantes", "2"],
    ["Absentes à gauche", "0"],
    ["Absentes à droite", "1"],
    ["Écarts de colonnes ou de montants", "1"],
    ["Groupes de clés en doublon", "0"],
    ["Mutations appliquées", "0"],
    ["Total à gauche", "9007199254740993"],
    ["Total à droite", "9007199254741000"],
    ["Écart observé", "-7"],
    ["Total à gauche", "-22"],
    ["Total à droite", "-22"],
    ["Écart observé", "0"],
  ]);
});

it("sépare la fin du calcul de la concordance et garde les mesures absentes distinctes de zéro", async () => {
  await show([
    {
      outputs: {
        report_complete: false,
        all_matched: false,
        summary: { amount_totals: [null, { left_total_minor: "0", right_total_minor: "n/a" }] },
      },
    },
    {
      action_id: "terminé",
      outputs: {
        report_complete: true,
        all_matched: true,
        summary: { matched_count: 7 },
        report_digest: digest,
      },
    },
  ]);
  const sections = screen.getAllByTestId("csv-run-report");
  expect(sections).toHaveLength(2);
  const [partial, complete] = sections;
  if (!partial || !complete) throw new Error("Deux rapports attendus");
  expect(partial).toHaveTextContent("Rapport incomplet");
  expect(partial).toHaveTextContent("Écarts détectés");
  expect(within(partial).getByRole("heading", { level: 5 })).toHaveTextContent(
    "Colonne non observée",
  );
  expect(labels(partial).slice(-3)).toEqual([
    ["Total à gauche", "0"],
    ["Total à droite", "Non observé"],
    ["Écart observé", "Non observé"],
  ]);
  expect(complete).toHaveTextContent("Toutes les lignes concordent");
  expect(complete).toHaveTextContent("Rapport complet");
  expect(within(complete).queryByRole("heading", { level: 5 })).toBeNull();
  expect(within(complete).getByText("Lignes concordantes").nextElementSibling).toHaveTextContent(
    "7",
  );
  expect(within(complete).getByText(digest)).toBeInTheDocument();
});

it("ne présente pas les actions sans bilan exploitable comme des rapports complets", async () => {
  await show([
    {},
    { outputs: {} },
    { outputs: { summary: {}, all_matched: true } },
    { outputs: { summary: {}, report_complete: true } },
    { outputs: { report_complete: true, all_matched: true, summary: null } },
  ]);
  expect(screen.queryByTestId("csv-run-report")).toBeNull();
});

// SPDX-License-Identifier: Apache-2.0
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { WorkflowRunPanel } from "../components/WorkflowRunPanel";
import { ProjectContext } from "../ipc/projectContext";
import { FixtureTransport } from "../test/fixtureTransport";
import type { QueryResponse } from "../ipc/types";

const projectId = "00000000-0000-4000-8000-000000000001";
const ids = [
  "00000000-0000-4000-8000-000000000002",
  "00000000-0000-4000-8000-000000000003",
] as const;
const version = "workflow.long.distinctive.reference.with.identifiers.and.names@1";
const response = (result: unknown): QueryResponse => ({
  request_id: projectId,
  watermark: { stream_id: projectId, sequence: 1 },
  result,
});

function setup({
  empty = false,
  name,
  refusedRun = false,
}: { empty?: boolean; name?: string; refusedRun?: boolean } = {}) {
  const transport = new FixtureTransport({
    queries: {
      ListRuns: response({
        project_id: projectId,
        items: empty
          ? []
          : ids.map((run_id, i) => ({
              run_id,
              workflow_version_id: version,
              state: i ? "succeeded" : "prepared",
            })),
        next_cursor: null,
        coverage: { status: "complete" },
      }),
      ListWorkflows: response({
        items: name ? [{ workflow_version_id: version, workflow_id: name, version: 1 }] : [],
      }),
      ListMissions: response({ items: [] }),
      GetRun: ({ payload }) => {
        if (refusedRun) {
          throw Object.assign(new Error("Run inaccessible"), { code: "NotFoundOrHidden" });
        }
        return response({
          project_id: projectId,
          run_id: payload.run_id,
          workflow_version_id: version,
          mission_id: ids[0],
          state: "prepared",
          revision: 1,
          purpose: "operational",
          definition_hash: "sha256:" + "ab".repeat(32),
          effective_bundle_hash: "sha256:" + "cd".repeat(32),
          plan: null,
        });
      },
      GetWorkflowVersion: response({}),
    },
  });
  render(
    <ProjectContext.Provider value={{ projectId, setProjectId: () => undefined, workspace: null }}>
      <WorkflowRunPanel transport={transport} />
    </ProjectContext.Provider>,
  );
  return transport;
}

it("V2-40 place préparation et consultation avant les titres longs et le détail avant l’historique", async () => {
  const transport = setup();
  const user = userEvent.setup();
  const history = await screen.findByRole("region", { name: "Runs du projet" });
  await within(history).findByRole("button", { name: `Ouvrir le run ${ids[0]}` });
  for (const title of ["Préparer une exécution", "Ouvrir par identifiant"]) {
    const summary = screen.getByText(title, { exact: true });
    expect(
      summary.compareDocumentPosition(history) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(summary.closest("details")).not.toHaveAttribute("open");
  }
  await user.click(screen.getByText("Ouvrir par identifiant", { exact: true }));
  const input = screen.getByRole("textbox", { name: "Identifiant du run" });
  await user.click(input);
  await user.type(input, ids[1]);
  expect(input).toHaveFocus();
  await user.keyboard("{Enter}");
  const detail = await screen.findByTestId("workflow-run-state");
  expect(detail.compareDocumentPosition(history) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(transport.queries("GetRun")[0]?.request.payload).toEqual({ run_id: ids[1] });
  expect(transport.commands("CreateRun")).toHaveLength(0);
  expect(within(history).getAllByRole("button", { name: /^Ouvrir le run / })).toHaveLength(2);
  await user.click(within(history).getByRole("checkbox", { name: "Exécutions non terminées" }));
  expect(
    within(history).queryByRole("button", { name: `Ouvrir le run ${ids[1]}` }),
  ).not.toBeInTheDocument();
  expect(within(history).getByRole("button", { name: `Ouvrir le run ${ids[0]}` })).toBeVisible();
});

it("V2-40 garde les actions repliables disponibles dans un projet sans run", async () => {
  const transport = setup({ empty: true });
  const user = userEvent.setup();
  await screen.findByText("Aucune exécution sur cette page.");
  const summary = screen.getByText("Préparer une exécution", { exact: true });
  await user.click(summary);
  expect(summary.closest("details")).toHaveAttribute("open");
  expect(transport.commands("CreateRun")).toHaveLength(0);
  expect(screen.getByText("Ouvrir par identifiant", { exact: true })).toBeVisible();
});

it("V2-40 expose les noms longs homonymes et les références intégrales par dépliage", async () => {
  setup();
  const user = userEvent.setup();
  const history = await screen.findByRole("region", { name: "Runs du projet" });
  await within(history).findByRole("button", { name: `Ouvrir le run ${ids[0]}` });
  const identities = history.querySelectorAll(".workflow-run-identity");
  expect(identities).toHaveLength(2);
  const first = identities[0];
  const second = identities[1];
  if (!(first instanceof HTMLElement) || !(second instanceof HTMLElement))
    throw new Error("Deux identités attendues");
  const summary = first.querySelector("summary");
  const secondSummary = second.querySelector("summary");
  if (!summary || !secondSummary) throw new Error("Résumés attendus");
  summary.focus();
  expect(summary).toHaveFocus();
  await user.click(summary);
  expect(identities[0]).toHaveAttribute("open");
  expect(within(first).getByText(version, { exact: true })).toBeVisible();
  expect(within(first).getByText(ids[0], { exact: true })).toBeVisible();
  await user.click(secondSummary);
  expect(within(second).getByText(ids[1], { exact: true })).toBeVisible();
  expect(within(history).getByText(/Exécution 1 ·/)).toBeVisible();
  expect(within(history).getByText(/Exécution 2 ·/)).toBeVisible();
});

it("V2-40 conserve un nom court publié sans le remplacer par sa référence", async () => {
  setup({ name: "factures" });
  const history = await screen.findByRole("region", { name: "Runs du projet" });
  const labels = await within(history).findAllByText("Factures · v1");
  expect(labels).toHaveLength(2);
  expect(labels[0]).toBeVisible();
});

it("V2-44 garde une liste accessible et un repère décoratif pour le dépliage des identités", async () => {
  const user = userEvent.setup();
  setup({ name: "factures" });
  const history = await screen.findByRole("region", { name: "Runs du projet" });
  const list = await within(history).findByRole("list");
  expect(list).toHaveAttribute("role", "list");
  const rows = within(list).getAllByRole("listitem");
  expect(rows).toHaveLength(2);
  const first = rows[0];
  if (!first) throw new Error("Première exécution attendue");
  const title = await within(first).findByText("Factures · v1");
  const summary = title.closest("summary");
  if (!summary) throw new Error("Dépliage d’identité attendu");
  expect(summary).toHaveAccessibleName("Factures · v1");
  expect(summary.querySelector(".workflow-run-identity-marker")).toHaveAttribute(
    "aria-hidden",
    "true",
  );
  await user.click(summary);
  expect(summary).toHaveFocus();
  expect(within(first).getByText(ids[0], { exact: true })).toBeVisible();
});

it("V2-40 amène le focus au détail demandé depuis une ligne de l’historique", async () => {
  const transport = setup();
  transport.hold("GetRun");
  const user = userEvent.setup();
  const history = await screen.findByRole("region", { name: "Runs du projet" });
  await user.click(await within(history).findByRole("button", { name: `Ouvrir le run ${ids[1]}` }));
  const selection = screen.getByRole("group", { name: "Exécution sélectionnée" });
  expect(selection).toHaveFocus();
  await act(() => transport.release("GetRun"));
  expect(within(selection).getByRole("region", { name: "Détail du run" })).toBeVisible();
  expect(selection).toHaveFocus();
});

it.each([
  { outcome: "réponse", refusedRun: false },
  { outcome: "refus", refusedRun: true },
])(
  "V2-40 préserve le focus déplacé après avoir demandé une lecture ($outcome)",
  async ({ refusedRun }) => {
    const transport = setup({ refusedRun });
    transport.hold("GetRun");
    const user = userEvent.setup();
    const history = await screen.findByRole("region", { name: "Runs du projet" });
    await user.click(
      await within(history).findByRole("button", { name: `Ouvrir le run ${ids[0]}` }),
    );
    expect(screen.getByText("Lecture du run…", { exact: true })).toBeVisible();
    const filter = within(history).getByRole("checkbox", { name: "Exécutions non terminées" });
    await user.click(filter);
    expect(filter).toHaveFocus();
    await act(() => transport.release("GetRun"));
    if (refusedRun) {
      expect(await screen.findByRole("alert")).toHaveTextContent(
        "Run introuvable ou inaccessible dans ce projet.",
      );
    } else {
      expect(await screen.findByTestId("workflow-run-state")).toBeVisible();
    }
    expect(filter).toHaveFocus();
  },
);

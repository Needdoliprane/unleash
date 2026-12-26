// SPDX-License-Identifier: Apache-2.0
// T-F006-008 / REQ-UI-007. Aucun lancement, le transport livre seulement des projections de simulation.
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";
import { FixtureTransport } from "../test/fixtureTransport";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import type { CommandReceipt, QueryResponse } from "../ipc/types";

const project = "00000000-0000-4000-8000-000000000101";
const draft = "00000000-0000-4000-8000-000000000102";
const report = "00000000-0000-4000-8000-000000000103";
const digest = "sha256:" + "a".repeat(64);
const query = (result: unknown): QueryResponse => ({
  request_id: project,
  result,
  watermark: null,
});
function receipt(commandId: string, id: string, result: string): CommandReceipt {
  return {
    command_id: commandId,
    receipt_id: "00000000-0000-4000-8000-000000000104",
    accepted_at: "2026-12-01T10:00:00Z",
    aggregate_id: id,
    new_revision: 1,
    operation_id: null,
    state: "completed",
    event_cursor: { stream_id: project, sequence: 1 },
    result_ref: result,
  };
}
async function review(
  read: (id: string) => QueryResponse | Promise<QueryResponse>,
  status = "completed",
) {
  const empty = query({ items: [] });
  let ordinal = 0;
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: empty,
      ListRuns: empty,
      SearchRoles: empty,
      GetWorkflowValidation: query({
        validation_report_id: report,
        project_id: project,
        draft_id: draft,
        draft_revision: 1,
        status: "valid",
        normalized_digest: digest,
        diagnostics: [],
      }),
      GetWorkflowSimulation: ({ payload }) => read(String(payload.simulation_id)),
    },
    commands: {
      ValidateWorkflowDraft: (req) =>
        receipt(req.command_id, report, "workflow-validation:" + report),
      SimulateWorkflow: (req) => {
        const id = "sim-" + String(++ordinal);
        return receipt(req.command_id, id, "workflow-simulation:" + id);
      },
    },
  });
  const action = (id: string) => ({
    id,
    kind: "action",
    operation: { id: "demo.data.observe", version: 1 },
    contract_profile: { id: "demo.contract.v1", version: 1 },
    scope_key: "book",
    inputs: {},
    timeout_seconds: 30,
    max_attempts: 1,
    retry_policy: "never",
  });
  const source = JSON.stringify({
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf.catalog",
    version: 1,
    name: "Lire un recueil",
    description: "Lecture par section",
    model_policy: "forbidden",
    bindings: {},
    budget: {
      max_duration_seconds: 300,
      max_step_activations: 100,
      max_llm_calls: 0,
      max_output_tokens: 0,
      max_cost_microusd: 0,
      max_agent_executions: 0,
      max_concurrent_action_executions: 2,
    },
    body: {
      kind: "sequence",
      id: "book",
      steps: [
        action("introduction"),
        {
          id: "chapters",
          kind: "parallel",
          join: "all",
          branches: [
            ...(status === "bounded_partial"
              ? ["a", "b", "c", "d", "e", "f", "g"].map(action)
              : []),
            status === "failed"
              ? { kind: "fail", id: "north", code: "BAD_ROW", message: "Ligne absente" }
              : action("north"),
            action("south"),
          ],
        },
      ],
    },
    completion: { success_when: { op: "exists", path: "/results/book/status" } },
  });
  render(
    <WorkflowDraftsSection
      transport={transport}
      projectId={project}
      onNavigateRuns={() => {}}
      createdDraft={{ id: draft, source, nonce: 1 }}
    />,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Continuer vers la vérification" }));
  fireEvent.click(await screen.findByRole("button", { name: "Valider brouillon" }));
  const simulate = screen.getByRole("button", { name: "Simuler (fixtures)" });
  await waitFor(() => {
    expect(simulate).toBeEnabled();
  });
  return {
    transport,
    async simulate(which: number) {
      fireEvent.click(simulate);
      await waitFor(() => {
        expect(transport.queries("GetWorkflowSimulation")).toHaveLength(which);
      });
      expect(transport.queries("GetWorkflowSimulation")[which - 1]?.request.payload).toEqual({
        simulation_id: "sim-" + String(which),
      });
    },
  };
}
import { act } from "@testing-library/react";
function deferred() {
  let resolve!: (q: QueryResponse) => void;
  let reject!: (e: Error) => void;
  const promise = new Promise<QueryResponse>((ok, no) => {
    resolve = ok;
    reject = no;
  });
  return { promise, resolve, reject };
}
const response = (n: number) =>
  query({
    simulation_id: "sim-" + String(n),
    explored_paths_count: n,
    result_status: "completed",
    limitations: ["Compte rendu " + String(n)],
  });
it.each([false, true])(
  "le résultat de la seconde simulation résiste au retour tardif de la première, erreur %s",
  async (error) => {
    const first = deferred();
    const page = await review((id) => (id === "sim-1" ? first.promise : response(2)));
    await page.simulate(1);
    await page.simulate(2);
    expect(await screen.findByTestId("workflow-simulation-summary")).toHaveTextContent(
      "Compte rendu 2",
    );
    await act(async () => {
      if (error) first.reject(new Error("Ancienne lecture"));
      else first.resolve(response(1));
      await first.promise.catch(() => undefined);
    });
    expect(screen.queryByText(/Ancienne lecture/)).toBeNull();
    expect(
      screen.getByTestId("workflow-simulation-summary"),
      "résultat de la deuxième simulation",
    ).toHaveTextContent("Compte rendu 2");
  },
);
it("un rejet récent ne récupère pas un succès de l’ancienne lecture", async () => {
  const first = deferred();
  const page = await review((id) =>
    id === "sim-1" ? first.promise : Promise.reject(new Error("Lecture indisponible")),
  );
  await page.simulate(1);
  await page.simulate(2);
  expect(
    await screen.findByText(/Lecture simulation impossible.*Lecture indisponible/),
  ).toBeVisible();
  await act(async () => {
    first.resolve(response(1));
    await first.promise;
  });
  expect(screen.queryByTestId("workflow-simulation-summary")).toBeNull();
  expect(screen.getByText(/Lecture simulation impossible.*Lecture indisponible/)).toBeVisible();
});
it("ne présente pas le succès précédent pendant la lecture du nouveau résultat", async () => {
  const second = deferred();
  const page = await review((id) => (id === "sim-2" ? second.promise : response(1)));
  await page.simulate(1);
  expect(await screen.findByTestId("workflow-simulation-summary")).toHaveTextContent(
    "Compte rendu 1",
  );
  await page.simulate(2);
  expect(screen.queryByTestId("workflow-simulation-summary")).toBeNull();
  await act(async () => {
    second.resolve(response(2));
    await second.promise;
  });
  expect(screen.getByTestId("workflow-simulation-summary")).toHaveTextContent("Compte rendu 2");
});
it("une modification du texte invalide encore une réponse en attente", async () => {
  const slow = deferred();
  const page = await review(() => slow.promise);
  await page.simulate(1);
  fireEvent.change(screen.getByLabelText(/^Définition du workflow/), { target: { value: "{}" } });
  await act(async () => {
    slow.resolve(response(1));
    await slow.promise;
  });
  expect(screen.queryByTestId("workflow-simulation-summary")).toBeNull();
  expect(page.transport.commands("SimulateWorkflow")).toHaveLength(1);
});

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
const cases = [
  {
    result_status: "bounded_partial",
    unexplored_branches: ["north", "south"],
    visited: ["introduction", "a", "b", "c", "d", "e", "f", "g"],
    explored_paths_count: 1,
    max_paths: 8,
    label: "Partielle",
  },
  {
    result_status: "completed",
    unexplored_branches: [],
    visited: ["introduction", "north", "south"],
    explored_paths_count: 1,
    max_paths: 8,
    label: "Terminée",
  },
  {
    result_status: "failed",
    unexplored_branches: [],
    visited: ["introduction", "north"],
    explored_paths_count: 1,
    max_paths: 8,
    label: "Échouée",
  },
];
function projection(item: (typeof cases)[number]) {
  return {
    simulation_id: "sim-1",
    project_id: project,
    draft_id: draft,
    validation_report_id: report,
    source_digest: digest,
    scenario_name: "default",
    fixture_seed: 42,
    max_paths: item.max_paths,
    explored_paths_count: item.explored_paths_count,
    unexplored_branches: item.unexplored_branches,
    assumptions: { fixture_keys: ["results"] },
    trace: {
      steps: item.visited.map((node_id) =>
        node_id === "north" && item.result_status === "failed"
          ? { node_id, kind: "fail", code: "BAD_ROW" }
          : { node_id, kind: "action", simulated: true },
      ),
    },
    limitations: ["Aucun outil exécuté."],
    result_status: item.result_status,
    command_receipt_id: "00000000-0000-4000-8000-000000000104",
    created_by_actor: "fixture",
    created_at_ms: 1796119200000,
  };
}
it.each(cases)(
  "$result_status restitue les éléments couverts et les branches omises",
  async (item) => {
    const value = projection(item);
    const page = await review(() => query(value), item.result_status);
    await page.simulate(1);
    const result = await screen.findByTestId("workflow-simulation-summary");
    expect(result).toHaveTextContent("Aucun outil exécuté.");
    if (item.unexplored_branches.length) {
      expect(result, "liste des branches non explorées").toHaveTextContent(
        "Branches non explorées · " + item.unexplored_branches.join(" · "),
      );
    } else {
      expect(result).not.toHaveTextContent("Branches non explorées");
    }
    expect(result, "étapes réellement parcourues").toHaveTextContent(
      "Étapes simulées · " + item.visited.join(" · "),
    );
    expect(result).toHaveTextContent("Simulation déterministe : " + item.label);
    expect(result).toHaveTextContent(
      "Chemins explorés · " + String(item.explored_paths_count) + " sur " + String(item.max_paths),
    );
    expect(result).toHaveTextContent("Données de test · results");
    expect(page.transport.commands("SimulateWorkflow")).toHaveLength(1);
  },
);
it("une ancienne projection sans trace ne crée pas une liste ou un plafond fictif", async () => {
  const page = await review(() =>
    query({
      simulation_id: "sim-1",
      explored_paths_count: 3,
      result_status: "completed",
      limitations: ["Trace absente"],
    }),
  );
  await page.simulate(1);
  const result = await screen.findByTestId("workflow-simulation-summary");
  expect(result).toHaveTextContent("Trace absente");
  expect(result).not.toHaveTextContent(
    /Étapes simulées|Branches non explorées|Données de test|sur 0/,
  );
  expect(result).toHaveTextContent("Chemins explorés · 3");
});

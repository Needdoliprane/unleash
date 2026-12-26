// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / T-F006-002. Le nom de copie et l’identifiant restent lisibles par F006.
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";
import { FixtureTransport } from "../test/fixtureTransport";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
const project = "00000000-0000-4000-8000-000000000101";
const draft = "00000000-0000-4000-8000-000000000102";
const examples = [
  ["Livre de pêche", "livre.de.peche"],
  ["a".repeat(47), "a".repeat(47)],
  ["b".repeat(48), "b".repeat(48)],
  ["c".repeat(47) + " recueil", "c".repeat(47)],
  ["d".repeat(248), "d".repeat(48)],
  ["e".repeat(249), "e".repeat(48)],
  ["f".repeat(256), "f".repeat(48)],
  ["Recueil " + "📚".repeat(248), "recueil"],
] as const;
async function duplicate(name: string, stem: string) {
  const empty = { request_id: project, watermark: null, result: { items: [] } };
  const transport = new FixtureTransport({
    queries: { ListWorkflows: empty, ListRuns: empty, SearchRoles: empty },
    commands: {
      CreateWorkflowDraft: (q) => ({
        command_id: q.command_id,
        receipt_id: "00000000-0000-4000-8000-000000000104",
        accepted_at: "2026-12-01T10:00:00Z",
        aggregate_id: q.aggregate_id,
        new_revision: 1,
        operation_id: null,
        state: "completed",
        event_cursor: { stream_id: project, sequence: 1 },
      }),
    },
  });
  const before = {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf." + stem,
    version: 4,
    name,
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
    body: { kind: "fail", id: "book", code: "STOP", message: "Fin" },
    completion: { success_when: { op: "exists", path: "/results/book/status" } },
  };
  render(
    <WorkflowDraftsSection
      transport={transport}
      projectId={project}
      onNavigateRuns={() => {}}
      createdDraft={{ id: draft, source: JSON.stringify(before), nonce: 1 }}
    />,
  );
  expect(await screen.findByLabelText("Titre du workflow")).toHaveValue(name);
  fireEvent.click(screen.getByTestId("workflow-draft-duplicate-" + draft));
  await waitFor(() => {
    expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);
  });
  const command = transport.commands("CreateWorkflowDraft")[0]?.request;
  expect(command?.aggregate_id).not.toBe(draft);
  const copied = command?.payload.source as { text: string };
  return { before, after: JSON.parse(copied.text) as typeof before };
}
it.each(examples)("conserve le suffixe et le nom admissible de la copie %#", async (name, stem) => {
  const { before, after } = await duplicate(name, stem);
  expect(after.workflow_id, "identifiant de copie entier").toBe("wf." + stem + ".copie");
  expect(after.name, "nom accepté par le lecteur").toBe(
    Array.from(name).slice(0, 248).join("") + " (copie)",
  );
  expect(Array.from(after.name).length).toBeLessThanOrEqual(256);
  expect(after).toEqual({
    ...before,
    workflow_id: "wf." + stem + ".copie",
    version: 1,
    name: after.name,
  });
  expect(screen.getByLabelText("Titre du workflow")).toHaveValue(after.name);
});

// SPDX-License-Identifier: Apache-2.0
// T-F006-009 / T-F014-007. Intentions de commande consignées exclusivement en mémoire.
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";
import { FixtureTransport } from "../test/fixtureTransport";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import type { CommandReceipt, GuiCommandInput } from "../ipc/types";
const project = "00000000-0000-4000-8000-000000000101";
const draft = "00000000-0000-4000-8000-000000000102";
const report = "00000000-0000-4000-8000-000000000103";
const digest = "sha256:" + "a".repeat(64);
const reply = (result: unknown) => ({ request_id: project, result, watermark: null });
function receipt(req: GuiCommandInput): CommandReceipt {
  return {
    command_id: req.command_id,
    receipt_id: "00000000-0000-4000-8000-000000000104",
    accepted_at: "2026-12-01T10:00:00Z",
    aggregate_id: req.aggregate_id,
    new_revision: 2,
    operation_id: null,
    state: "completed",
    event_cursor: { stream_id: project, sequence: 1 },
    result_ref: "workflow-validation:" + report,
  };
}
async function mount() {
  const empty = reply({ items: [] });
  const bus = new FixtureTransport({
    queries: {
      ListWorkflows: empty,
      ListRuns: empty,
      SearchRoles: empty,
      GetWorkflowValidation: reply({
        validation_report_id: report,
        project_id: project,
        draft_id: draft,
        draft_revision: 2,
        status: "valid",
        normalized_digest: digest,
        diagnostics: [],
      }),
    },
    commands: {
      SaveWorkflowDraft: receipt,
      ValidateWorkflowDraft: receipt,
      PublishWorkflowVersion: receipt,
    },
  });
  const initial = {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf.catalog",
    version: 4,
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
    body: { kind: "fail", id: "book", code: "STOP", message: "Fin" },
    completion: { success_when: { op: "exists", path: "/results/book/status" } },
  };
  render(
    <WorkflowDraftsSection
      transport={bus}
      projectId={project}
      onNavigateRuns={() => {}}
      createdDraft={{ id: draft, source: JSON.stringify(initial), nonce: 1 }}
    />,
  );
  await screen.findByLabelText("Titre du workflow");
  fireEvent.click(screen.getByText("Édition avancée et contrôle des exécutions"));
  const previous = screen.getByLabelText("Version précédente attendue");
  expect(previous).toHaveValue(3);
  return {
    bus,
    initial,
    previous,
    edit: (document: typeof initial) => {
      fireEvent.change(screen.getByLabelText(/^Définition du workflow/), {
        target: { value: JSON.stringify(document) },
      });
    },
  };
}
it.each([1, 3, 7])(
  "le seul changement de numéro vers %i garde l’intention cohérente avec la source enregistrée",
  async (version) => {
    const { bus, initial, edit } = await mount();
    edit({ ...initial, version });
    fireEvent.click(screen.getByRole("button", { name: "Continuer vers la vérification" }));
    fireEvent.click(await screen.findByRole("button", { name: "Valider brouillon" }));
    const submit = screen.getByRole("button", { name: "Publier version" });
    await waitFor(() => {
      expect(submit).toBeEnabled();
    });
    fireEvent.click(submit);
    await waitFor(() => {
      expect(bus.commands("PublishWorkflowVersion")).toHaveLength(1);
    });
    const saved = bus.commands("SaveWorkflowDraft")[0]?.request.payload.text;
    expect(typeof saved).toBe("string");
    expect(JSON.parse(String(saved)) as unknown).toEqual({ ...initial, version });
    const prepared = bus.commands("PublishWorkflowVersion")[0]?.request;
    expect(prepared?.payload, "version du JSON relue pour la commande").toMatchObject({
      workflow_id: initial.workflow_id,
      draft_id: draft,
      draft_revision: 2,
      expected_previous_version: version - 1,
    });
  },
);
it("une édition de titre conserve le numéro avancé saisi manuellement", async () => {
  const { initial, previous, edit } = await mount();
  fireEvent.change(previous, { target: { value: "11" } });
  edit({ ...initial, name: "Lecture en trois langues" });
  expect(previous).toHaveValue(11);
});
it("un vrai changement d’identifiant réinitialise encore la référence", async () => {
  const { initial, previous, edit } = await mount();
  fireEvent.change(previous, { target: { value: "11" } });
  edit({ ...initial, workflow_id: "wf.table" });
  expect(previous).toHaveValue(3);
});

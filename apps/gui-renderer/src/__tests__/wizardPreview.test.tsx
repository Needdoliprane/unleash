// SPDX-License-Identifier: Apache-2.0
// T-F014-007. Source de brouillon et retour visuel, sans service ni exécution.
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { FixtureTransport } from "../test/fixtureTransport";
import { WorkflowCreationWizard } from "../components/wizards/WorkflowCreationWizard";
import type { CommandReceipt, GuiCommandInput } from "../ipc/types";
const project = "00000000-0000-4000-8000-000000000101";
function receipt(
  req: GuiCommandInput,
  state: CommandReceipt["state"] = "completed",
): CommandReceipt {
  return {
    command_id: req.command_id,
    receipt_id: "00000000-0000-4000-8000-000000000104",
    accepted_at: "2026-12-01T10:00:00Z",
    aggregate_id: req.aggregate_id,
    new_revision: 1,
    operation_id: null,
    state,
    event_cursor: { stream_id: project, sequence: 1 },
    result_ref: null,
  };
}
function openWizard(
  model: string,
  verify: (r: GuiCommandInput) => CommandReceipt | Promise<CommandReceipt> = (r) => receipt(r),
  create: (r: GuiCommandInput) => CommandReceipt = (r) => receipt(r),
) {
  const transport = new FixtureTransport({
    queries: {
      ListProjects: {
        request_id: project,
        result: { items: [{ project_id: project, name: "Bibliothèque", revision: 1 }] },
        watermark: null,
      },
    },
    commands: { CreateWorkflowDraft: create, ValidateWorkflowDraft: verify },
  });
  const onClose = vi.fn<() => void>();
  const onCreated = vi.fn<(id: string, source: string, projectId: string) => void>();
  const props = { transport, initialProjectId: project, onClose, onCreated };
  const page = render(<WorkflowCreationWizard {...props} isOpen />);
  fireEvent.click(screen.getByTestId("workflow-template-" + model));
  fireEvent.click(screen.getByTestId("workflow-wizard-next"));
  return {
    transport,
    onCreated,
    onClose,
    submit: () => {
      fireEvent.click(screen.getByTestId("workflow-wizard-save"));
    },
    reopen: () => {
      page.rerender(<WorkflowCreationWizard {...props} isOpen={false} />);
      page.rerender(<WorkflowCreationWizard {...props} isOpen />);
      fireEvent.click(screen.getByTestId("workflow-template-" + model));
      fireEvent.click(screen.getByTestId("workflow-wizard-next"));
    },
  };
}
const examples = [
  ["tier-1-debutant", 2, "Collecte FinOps / dépôt"],
  ["tier-2-pro", 4, "Contrôle outillé + revue"],
  ["tier-3-avance", 7, "2 branches parallèles simultanées"],
  ["tier-4-enfer-26", 26, "Boucle for_each lots + choice + checkpoint humain"],
  ["report-synthesis", 0, "Structurer le rapport"],
] as const;
it.each(examples)(
  "%s décrit les %i actions et tâches du brouillon, séparément des objectifs",
  async (name, expected, hint) => {
    const { transport, onCreated, submit } = openWizard(name);
    const preview = screen.getByTestId("workflow-wizard-modal");
    expect(preview).toHaveTextContent(hint);
    const summary = preview.textContent;
    expect(transport.commands("CreateWorkflowDraft")).toHaveLength(0);
    submit();
    await waitFor(() => {
      expect(onCreated).toHaveBeenCalledOnce();
    });
    const command = transport.commands("CreateWorkflowDraft")[0]?.request;
    const payload = command?.payload.source as { text: string };
    expect(onCreated).toHaveBeenCalledWith(command?.aggregate_id, payload.text, project);
    const doc = JSON.parse(payload.text) as { body: { kind: string; code?: string } };
    if (expected === 0) expect(doc.body).toMatchObject({ kind: "fail", code: "REVIEW_REQUIRED" });
    else expect(doc.body.kind).toBe("sequence");
    expect(payload.text.match(/"kind"\s*:\s*"(?:action|task)"/gu) ?? []).toHaveLength(expected);
    expect(summary, "nombre d’actions du brouillon").toContain(
      "Actions et tâches définies · " + String(expected),
    );
    expect(summary).not.toContain("Aperçu des étapes (");
    expect(summary).toContain(expected === 0 ? "Brouillon à compléter" : "Tous chemins confondus");
  },
);
it("actualise le décompte en changeant de modèle sans créer d’objet", async () => {
  const { transport } = openWizard("tier-2-pro");
  fireEvent.click(screen.getByRole("button", { name: "Retour" }));
  fireEvent.click(screen.getByTestId("workflow-template-tier-3-avance"));
  fireEvent.click(screen.getByTestId("workflow-wizard-next"));
  await waitFor(() => {
    expect(screen.getByTestId("workflow-wizard-modal")).toHaveTextContent(
      "Actions et tâches définies · 7",
    );
  });
  expect(transport.commands("CreateWorkflowDraft")).toHaveLength(0);
});

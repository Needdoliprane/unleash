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
import { act } from "@testing-library/react";
it.each(["error", "rejected", "blocked"] as const)(
  "une vérification %s garde le brouillon créé et interdit une seconde création involontaire",
  async (state) => {
    const page = openWizard("report-synthesis", (r) =>
      state === "error" ? Promise.reject(new Error("Relecture indisponible")) : receipt(r, state),
    );
    page.submit();
    await waitFor(() => {
      expect(page.onCreated).toHaveBeenCalledOnce();
    });
    const first = page.transport.commands("CreateWorkflowDraft")[0]?.request;
    const value = first?.payload.source as { text: string };
    expect(page.onCreated).toHaveBeenCalledWith(first?.aggregate_id, value.text, project);
    expect(page.transport.commands("ValidateWorkflowDraft")[0]?.request.payload).toMatchObject({
      draft_id: first?.aggregate_id,
      draft_revision: 1,
    });
    expect(page.onClose).not.toHaveBeenCalled();
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("Brouillon enregistré");
    if (state === "error") expect(alert).toHaveTextContent("Relecture indisponible");
    fireEvent.click(
      screen.getByRole("button", {
        name: /^Enregistrer et ouvrir$|^Ouvrir le brouillon enregistré$/,
      }),
    );
    expect(
      page.transport.commands("CreateWorkflowDraft"),
      "une seule création confirmée",
    ).toHaveLength(1);
    expect(page.transport.commands("ValidateWorkflowDraft")).toHaveLength(1);
    expect(page.onCreated).toHaveBeenCalledOnce();
    expect(page.onClose).toHaveBeenCalledOnce();
    page.reopen();
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("button", { name: "Enregistrer et ouvrir" })).toBeEnabled();
  },
);
it("une création rejetée reste réessayable et ne déclenche pas la vérification", async () => {
  const page = openWizard(
    "report-synthesis",
    (r) => receipt(r),
    (r) => receipt(r, "rejected"),
  );
  page.submit();
  expect(await screen.findByRole("alert")).toHaveTextContent(/refusé ce brouillon/);
  expect(page.onCreated).not.toHaveBeenCalled();
  expect(page.transport.commands("ValidateWorkflowDraft")).toHaveLength(0);
  expect(screen.getByRole("button", { name: "Enregistrer et ouvrir" })).toBeEnabled();
});
it.each(["accepted", "completed"] as const)(
  "une vérification %s passe au brouillon sans avertissement",
  async (state) => {
    const page = openWizard("report-synthesis", (r) => receipt(r, state));
    page.submit();
    await waitFor(() => {
      expect(page.onClose).toHaveBeenCalledOnce();
    });
    expect(page.onCreated).toHaveBeenCalledOnce();
    expect(page.transport.commands("CreateWorkflowDraft")).toHaveLength(1);
    expect(screen.queryByRole("alert")).toBeNull();
  },
);

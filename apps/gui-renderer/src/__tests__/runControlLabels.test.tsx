// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { WorkflowRunViewer } from "../components/WorkflowRunPanel";
import type { CommandReceipt, GuiCommandInput, QueryResponse } from "../ipc/types";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { FixtureTransport } from "../test/fixtureTransport";

const projectId = "00000000-0000-4000-8000-000000000101";
const otherRunId = "00000000-0000-4000-8000-000000000102";
const targetRunId = "00000000-0000-4000-8000-000000000103";
const controls = [
  {
    operation: "PauseRun",
    label: "Mettre en pause",
    from: "running",
    to: "paused",
    stateLabel: "En pause",
    receiptLabel: "Demande de pause traitée.",
  },
  {
    operation: "ResumeRun",
    label: "Reprendre l’exécution",
    from: "paused",
    to: "running",
    stateLabel: "En cours",
    receiptLabel: "Demande de reprise traitée.",
  },
  {
    operation: "CancelRun",
    label: "Annuler l’exécution",
    from: "running",
    to: "cancelled",
    stateLabel: "Annulé",
    receiptLabel: "Demande d’annulation traitée.",
  },
] as const;

function response(result: unknown): QueryResponse {
  return { request_id: otherRunId, watermark: null, result };
}

function runTransport(control: (typeof controls)[number]) {
  let state: string = control.from;
  let revision = 3;
  const selectedRun = () => ({
    project_id: projectId,
    run_id: targetRunId,
    mission_id: "00000000-0000-4000-8000-000000000104",
    workflow_version_id: "wf.selected@1",
    definition_hash: `sha256:${"a".repeat(64)}`,
    effective_bundle_hash: `sha256:${"b".repeat(64)}`,
    state,
    revision,
    purpose: "operational",
    plan: null,
  });
  return new FixtureTransport({
    queries: {
      GetRun: () => response(selectedRun()),
      GetWorkflowVersion: response({}),
      ListWorkflows: response([]),
      ListRuns: () =>
        response({
          project_id: projectId,
          items: [
            { ...selectedRun(), run_id: otherRunId, workflow_version_id: "wf.other@1" },
            selectedRun(),
          ],
        }),
    },
    commands: {
      [control.operation]: (request: GuiCommandInput) => {
        state = control.to;
        revision += 1;
        return {
          receipt_id: otherRunId,
          command_id: request.command_id,
          aggregate_id: targetRunId,
          accepted_at: "2026-12-05T00:00:00Z",
          new_revision: revision,
          operation_id: null,
          state: "completed",
          event_cursor: { stream_id: projectId, sequence: revision },
          result_ref: null,
        } satisfies CommandReceipt;
      },
    },
  });
}

it.each(controls)("utilise « $label » sur l’exécution affichée", async (control) => {
  const user = userEvent.setup();
  const transport = runTransport(control);
  render(<WorkflowRunViewer transport={transport} projectId={projectId} runId={targetRunId} />);

  const detail = within(await screen.findByRole("region", { name: "Détail du run" }));
  const command = await detail.findByRole("button", { name: control.label });
  act(() => {
    command.focus();
  });
  await user.keyboard("{Enter}");

  expect(transport.commands(control.operation)).toHaveLength(1);
  expect(transport.commands(control.operation)[0]?.request).toMatchObject({
    project_id: projectId,
    aggregate_id: targetRunId,
    expected_revision: 3,
  });
  expect(await detail.findByText(control.receiptLabel, { exact: false })).toBeVisible();
  await waitFor(() => {
    expect(detail.getByTestId("workflow-run-state")).toHaveTextContent(control.stateLabel);
  });
});

it.each(controls)(
  "utilise « $label » sur l’exécution choisie dans le brouillon",
  async (control) => {
    const user = userEvent.setup();
    const transport = runTransport(control);
    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={projectId}
        onNavigateRuns={() => undefined}
      />,
    );
    await user.click(screen.getByText("Édition JSON avancée et contrôle des exécutions"));
    const picker = await screen.findByRole("combobox", { name: "Exécution à contrôler" });
    await user.clear(picker);
    await user.type(picker, "Exécution 2");
    await user.click(await screen.findByRole("option", { name: /^Exécution 2 ·/u }));
    await user.click(screen.getByRole("button", { name: control.label }));

    expect(transport.commands(control.operation)).toHaveLength(1);
    expect(transport.commands(control.operation)[0]?.request).toMatchObject({
      project_id: projectId,
      aggregate_id: targetRunId,
      expected_revision: 3,
    });
    expect(await screen.findByText(control.receiptLabel, { exact: false })).toBeVisible();
    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: "Exécution à contrôler" })).toHaveValue(
        `Exécution 2 · ${control.stateLabel}`,
      );
    });
  },
);

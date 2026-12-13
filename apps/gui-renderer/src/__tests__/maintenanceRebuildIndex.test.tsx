// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { CommandReceipt, QueryResponse } from "../ipc/types";
import { MaintenanceSettings } from "../spaces/settings/MaintenanceSettings";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "11111111-1111-4111-8111-111111111111";
const STREAM_ID = "22222222-2222-4222-8222-222222222222";

const daemonStatusResponse = (): QueryResponse => ({
  request_id: STREAM_ID,
  watermark: { stream_id: STREAM_ID, sequence: 1 },
  result: {
    authority_generation: STREAM_ID,
    revision: 3,
    mode: "normal",
  },
});

const completedReceipt = (commandId: string, aggregateId: string): CommandReceipt => ({
  receipt_id: STREAM_ID,
  command_id: commandId,
  aggregate_id: aggregateId,
  new_revision: 1,
  state: "completed",
  result_ref: "index-gen-1",
  event_cursor: { stream_id: STREAM_ID, sequence: 2 },
  accepted_at: "2026-12-13T21:00:00Z",
  operation_id: null,
});

describe("MaintenanceSettings — RebuildIndex contract", () => {
  it("disables RebuildIndex when no active project is selected", () => {
    const transport = new FixtureTransport({
      queries: { GetDaemonStatus: daemonStatusResponse },
    });

    render(<MaintenanceSettings transport={transport} projectId={null} />);

    expect(screen.getByRole("button", { name: "Reconstruire l’index" })).toBeDisabled();
    expect(
      screen.getByText(/Sélectionnez un projet actif dans la barre supérieure/i),
    ).toBeInTheDocument();
  });

  it("submits RebuildIndex with active projectId and project scope", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: { GetDaemonStatus: daemonStatusResponse },
      commands: {
        RebuildIndex: ({ command_id, aggregate_id }) => completedReceipt(command_id, aggregate_id),
      },
    });

    render(<MaintenanceSettings transport={transport} projectId={PROJECT_ID} />);

    const rebuildBtn = screen.getByRole("button", { name: "Reconstruire l’index" });
    expect(rebuildBtn).toBeEnabled();
    await user.click(rebuildBtn);

    await waitFor(() => {
      expect(transport.commands("RebuildIndex")).toHaveLength(1);
    });
    expect(transport.commands("RebuildIndex")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      payload: {
        scope: "project",
        reason: "Reconstruction demandée depuis Maintenance",
      },
    });
  });
});

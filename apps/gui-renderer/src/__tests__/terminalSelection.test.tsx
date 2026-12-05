// SPDX-License-Identifier: Apache-2.0
import { render, screen, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";
import { TerminalsSpace } from "../spaces/TerminalsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

it("ouvre le terminal demandé par l’inspecteur et réapplique une nouvelle requête exacte", async () => {
  const project = "00000000-0000-4000-8000-000000000221";
  const first = "00000000-0000-4000-8000-000000000230";
  const second = "00000000-0000-4000-8000-000000000231";
  const response = (result: unknown) => ({ result, request_id: project, watermark: null });
  const transport = new FixtureTransport({
    queries: {
      ListProjects: response([{ project_id: project, name: "Atlas" }]),
      ListProcesses: response({
        items: [first, second].map((id, index) => ({
          terminal_id: id,
          process_run_uuid: id,
          cwd_canonical: `/projets/session-${String(index)}`,
          state: "live",
          lease_id: project,
          revision: 1,
          control_revision: 0,
        })),
      }),
      InspectRecovery: response({ items: [] }),
      ReadTerminalLog: response({ text: "sortie" }),
    },
  });
  const { rerender } = render(
    <TerminalsSpace transport={transport} selectedTerminalId={second} selectionRequest={1} />,
  );
  await waitFor(() => {
    expect(screen.getByRole("combobox", { name: "Session" })).toHaveValue("session-1");
  });
  rerender(
    <TerminalsSpace transport={transport} selectedTerminalId={first} selectionRequest={2} />,
  );
  await waitFor(() => {
    expect(screen.getByRole("combobox", { name: "Session" })).toHaveValue("session-0");
  });
  rerender(
    <TerminalsSpace transport={transport} selectedTerminalId={project} selectionRequest={3} />,
  );
  await waitFor(() => {
    expect(screen.getByRole("combobox", { name: "Session" })).toHaveValue("");
  });
});

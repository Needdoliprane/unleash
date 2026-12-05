// SPDX-License-Identifier: Apache-2.0
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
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

it("distingue les sessions homonymes, même lorsque leurs identifiants courts se recouvrent", async () => {
  const project = "00000000-0000-4000-8000-000000000221";
  const terminals = [
    "0c037c8f-4934-42cf-b8b8-341574795558",
    "0c037c8f-5934-42cf-b8b8-341574795559",
    "589e5dc5-8194-493b-8bc5-8b299a1eb5dd",
  ];
  const processes = terminals.map((id, index) => ({
    terminal_id: id,
    process_run_uuid: `00000111-691b-4558-8000-00000000039${String(index)}`,
    cwd_canonical: index === 2 ? "/projets/bravo" : "/projets/alpha",
    state: "live",
  }));
  const response = (result: unknown) => ({ result, request_id: project, watermark: null });
  let reversed = false;
  const transport = new FixtureTransport({
    queries: {
      ListProjects: response([{ project_id: project, name: "Atlas" }]),
      ListProcesses: () => response({ items: reversed ? processes.slice().reverse() : processes }),
      InspectRecovery: response({ items: [] }),
      ReadTerminalLog: response({ text: "sortie" }),
    },
  });
  const user = userEvent.setup();
  render(<TerminalsSpace transport={transport} />);
  const picker = await screen.findByRole("combobox", { name: "Session" });
  await user.click(screen.getByRole("button", { name: "Afficher les choix Session" }));
  expect(await screen.findByRole("option", { name: "alpha · 0c037c8f4" })).toBeVisible();
  expect(screen.getByRole("option", { name: "bravo" })).toBeVisible();
  await user.click(screen.getByRole("option", { name: "alpha · 0c037c8f5" }));
  expect(picker).toHaveValue("alpha · 0c037c8f5");
  await waitFor(() => {
    expect(transport.queries("ReadTerminalLog").at(-1)?.request.payload).toMatchObject({
      terminal_id: terminals[1],
    });
  });

  reversed = true;
  await user.click(screen.getByRole("button", { name: "Actualiser les sessions" }));
  await user.click(await screen.findByRole("button", { name: "Afficher les choix Session" }));
  expect(await screen.findByRole("option", { name: "alpha · 0c037c8f5" })).toBeVisible();
  await user.click(screen.getByRole("option", { name: "alpha · 0c037c8f4" }));
  await waitFor(() => {
    expect(transport.queries("ReadTerminalLog").at(-1)?.request.payload).toMatchObject({
      terminal_id: terminals[0],
    });
  });
});

// SPDX-License-Identifier: Apache-2.0
import { render, screen, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";
import { decodeTerminalLog } from "../spaces/terminals/terminalReads";
import { TerminalsSpace } from "../spaces/TerminalsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

it("actualise une sortie spontanée et cesse toute lecture après la fermeture", async () => {
  const id = "00000000-0000-4000-8000-000000000221";
  let state = "live";
  let text = "première sortie";
  const response = (result: unknown) => ({ result, request_id: id, watermark: null });
  const transport = new FixtureTransport({
    queries: {
      ListProjects: response([{ project_id: id, name: "Atlas" }]),
      ListProcesses: () =>
        response({
          items: [{ terminal_id: id, process_run_uuid: id, state, lease_id: id, revision: 1 }],
        }),
      InspectRecovery: response({ items: [] }),
      ReadTerminalLog: () =>
        response({ text, log: { volatile_head_offset: 70000, segments: [{ end_offset: 70000 }] } }),
    },
  });
  const { unmount } = render(<TerminalsSpace transport={transport} />);
  await waitFor(() => {
    expect(screen.getAllByText(/première sortie/).length).toBeGreaterThan(0);
  });
  await waitFor(() => {
    expect(transport.queries("ReadTerminalLog").at(-1)?.request.payload).toMatchObject({
      after_offset: 65904,
      max_bytes: 4096,
    });
  });
  expect(screen.getByRole("button", { name: "Arrêter le processus" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "Libérer le contrôle" })).toBeEnabled();
  text = "sortie spontanée";
  await waitFor(
    () => {
      expect(screen.getAllByText(/sortie spontanée/).length).toBeGreaterThan(0);
    },
    {
      timeout: 2500,
    },
  );
  state = "exited";
  await new Promise((resolve) => setTimeout(resolve, 1300));
  expect(screen.getByRole("button", { name: "Arrêter le processus" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Libérer le contrôle" })).toBeDisabled();
  expect(screen.getByTestId("terminals-pty-input")).toBeDisabled();
  expect(screen.getByRole("status", { name: "État de la session" })).toHaveTextContent("Terminé");
  const count = transport.queries("ReadTerminalLog").length;
  await new Promise((resolve) => setTimeout(resolve, 2200));
  expect(transport.queries("ReadTerminalLog")).toHaveLength(count);
  unmount();
});

it("utilise les octets retournés comme curseur, jamais la séquence de segment", () => {
  expect(
    decodeTerminalLog({
      text: "fin",
      durable_log_seq: 2,
      log: {
        volatile_head_offset: 70000,
        segments: [{ end_offset: 65536 }],
      },
    }),
  ).toMatchObject({ nextOffset: 65536, headOffset: 70000 });
});

it("désactive la page suivante lorsque le dernier octet disponible a été lu", () => {
  expect(
    decodeTerminalLog({
      text: "fin",
      log: { volatile_head_offset: 30, segments: [{ end_offset: 30 }] },
    }).nextOffset,
  ).toBeNull();
});

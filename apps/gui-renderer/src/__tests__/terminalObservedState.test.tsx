// SPDX-License-Identifier: Apache-2.0
import { render, screen, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";
import { TerminalsSpace } from "../spaces/TerminalsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const project = "00000000-0000-4000-8000-000000000221";
const first = "0c037c8f-4934-42cf-b8b8-341574795558";
const second = "589e5dc5-8194-493b-8bc5-8b299a1eb5dd";

function transportWithProcesses(items: unknown[]) {
  const response = (result: unknown) => ({ result, request_id: project, watermark: null });
  return new FixtureTransport({
    queries: {
      ListProjects: response([{ project_id: project, name: "Atlas" }]),
      ListProcesses: response({ items }),
      InspectRecovery: response({ items: [] }),
      ReadTerminalLog: response({ text: "journal conservé" }),
    },
  });
}

// REQ-TERM-010: present the retained observation without inferring a native exit or changing control.
it("présente l’état et l’heure exacte observés du processus sélectionné, distincts du contrôle", async () => {
  const transport = transportWithProcesses([
    {
      terminal_id: first,
      process_run_uuid: first,
      state: "live",
      lease_id: project,
      revision: 1,
      last_observed_at_ms: 1796473092889,
    },
    {
      terminal_id: second,
      process_run_uuid: second,
      state: "exited",
      last_observed_at_ms: 1796473093071,
    },
  ]);
  const { rerender } = render(
    <TerminalsSpace transport={transport} selectedTerminalId={first} selectionRequest={1} />,
  );
  await waitFor(() => {
    const status = screen.getByRole("status", { name: "État de la session" });
    expect(status).toHaveTextContent("Dernier état observé : En cours");
    expect(status).toHaveTextContent("Contrôle terminal : bail référencé");
    expect(status.querySelector("time")).toHaveAttribute("datetime", "2026-12-05T12:18:12.889Z");
    expect(status.querySelector("time")).toHaveTextContent("2026-12-05 12:18:12.889 UTC");
  });
  expect(screen.getByRole("button", { name: "Arrêter le processus" })).toBeEnabled();
  expect(transport.calls.filter((call) => call.method === "submitCommand")).toHaveLength(0);

  rerender(
    <TerminalsSpace transport={transport} selectedTerminalId={second} selectionRequest={2} />,
  );
  await waitFor(() => {
    const status = screen.getByRole("status", { name: "État de la session" });
    expect(status).toHaveTextContent("Dernier état observé : Terminé");
    expect(status.querySelector("time")).toHaveAttribute("datetime", "2026-12-05T12:18:13.071Z");
    expect(status).not.toHaveTextContent("Contrôle terminal : bail référencé");
  });
  expect(screen.getByRole("button", { name: "Arrêter le processus" })).toBeDisabled();
  expect(transport.calls.filter((call) => call.method === "submitCommand")).toHaveLength(0);
});

it.each([undefined, null, 9e99])(
  "signale une heure d’observation inconnue (%s) sans inventer de date",
  async (timestamp) => {
    const transport = transportWithProcesses([
      {
        terminal_id: first,
        process_run_uuid: first,
        state: "live",
        last_observed_at_ms: timestamp,
      },
    ]);
    render(<TerminalsSpace transport={transport} selectedTerminalId={first} />);
    await waitFor(() => {
      const status = screen.getByRole("status", { name: "État de la session" });
      expect(status).toHaveTextContent("Dernier état observé : En cours");
      expect(status).toHaveTextContent("Heure d’observation inconnue");
      expect(status.querySelector("time")).toBeNull();
      expect(status).toHaveTextContent("Contrôle terminal : requis");
    });
    expect(transport.calls.filter((call) => call.method === "submitCommand")).toHaveLength(0);
  },
);

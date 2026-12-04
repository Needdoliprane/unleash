// SPDX-License-Identifier: Apache-2.0
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import type { QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const alpha = "00000000-0000-4000-8000-000000000001";
const beta = "00000000-0000-4000-8000-000000000002";
const ok = (result: unknown): QueryResponse => ({
  request_id: alpha,
  watermark: { stream_id: beta, sequence: 0 },
  result,
});

describe("REQ-UI-001 — contexte partagé entre destinations", () => {
  it("propage le projet du bandeau à la vue courante et à la suivante sans mutation", async () => {
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: ok({ mode: "ready" }),
        ListProjects: ok([
          { project_id: alpha, name: "Alpha" },
          { project_id: beta, name: "Bêta" },
        ]),
        ListWorkspaces: ok({ items: [] }),
        ListMissions: ok([]),
        ListAgents: ok([]),
        ListReports: ok([]),
        GetOverview: ok({}),
      },
    });
    const user = userEvent.setup();
    render(<App transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Missions & Échanges" }));
    const context = within(screen.getByRole("banner")).getByRole("combobox", {
      name: "Projet ou espace de travail",
    });
    await waitFor(() => {
      expect(context).toHaveValue("Alpha");
    });
    await user.clear(context);
    await user.type(context, "Bêta");
    await user.click(await screen.findByRole("option", { name: /Bêta/ }));
    await waitFor(() => {
      expect(transport.queries("ListMissions").at(-1)?.request.project_id).toBe(beta);
    });
    await user.click(screen.getByRole("tab", { name: "Rapports" }));
    await waitFor(() => {
      expect(transport.queries("ListReports").at(-1)?.request.project_id).toBe(beta);
    });
    expect(transport.calls.filter((call) => call.method === "submitCommand")).toHaveLength(0);
  });
});

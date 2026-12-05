// SPDX-License-Identifier: Apache-2.0
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { FixtureTransport } from "../test/fixtureTransport";

type ChatBridgeProps = {
  onOpenJourney?: (
    destination: "workflows" | "conversations",
    source?: { intent: string; sourceMessageId: string },
  ) => void;
};
vi.mock("../spaces/ChatSpace", () => ({
  ChatSpace: ({ onOpenJourney }: ChatBridgeProps) => (
    <button
      type="button"
      onClick={() => {
        onOpenJourney?.("workflows", {
          intent: "Réconcilier deux fichiers CSV et exporter les écarts",
          sourceMessageId: "assistant-message-source",
        });
      }}
    >
      Transformer la réponse en workflow
    </button>
  ),
}));

describe("REQ-UI-002 — passage d’une réponse à un brouillon explicite", () => {
  it("transmet intention et référence source au brouillon sans lancer de création automatique", async () => {
    const user = userEvent.setup();
    const response = (result: unknown) => ({ request_id: "r", result });
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: response({ mode: "ready" }),
        ListProjects: response([
          { project_id: "00000000-0000-4000-8000-000000000001", name: "Alpha" },
        ]),
        ListWorkspaces: response({ items: [] }),
        ListAgents: response({ items: [] }),
        GetOverview: response({}),
        ListWorkflows: response({ items: [] }),
        ListGoals: response([]),
        ListMissions: response([]),
        ListRuns: response({ items: [] }),
        ListAlerts: response([]),
        InspectRecovery: response({ items: [] }),
        GetActivitySnapshot: response({ recent_events: [] }),
      },
    });
    render(<App transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Poser une question" }));
    await user.click(screen.getByRole("button", { name: "Transformer la réponse en workflow" }));
    const intention = await screen.findByRole("textbox", { name: "Que voulez-vous automatiser ?" });
    await waitFor(() => {
      expect(intention).toHaveValue("Réconcilier deux fichiers CSV et exporter les écarts");
    });
    await user.click(screen.getByText("Intention issue d’une réponse assistant"));
    expect(screen.getByText("message:assistant-message-source")).toBeVisible();
    expect(transport.calls.filter((call) => call.method === "submitCommand")).toHaveLength(0);
  });
});

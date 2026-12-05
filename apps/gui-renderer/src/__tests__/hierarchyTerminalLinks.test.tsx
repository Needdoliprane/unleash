// SPDX-License-Identifier: Apache-2.0
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { HierarchyPanel } from "../components/HierarchyPanel";
import type { QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000101";
const FIRST = "00000000-0000-4000-8000-000000000102";
const SECOND = "00000000-0000-4000-8000-000000000103";
const AGENT = "00000000-0000-4000-8000-000000000201";
const OTHER_AGENT = "00000000-0000-4000-8000-000000000202";
const TERMINAL_A = "00000000-0000-4000-8000-000000000301";
const TERMINAL_B = "00000000-0000-4000-8000-000000000302";
const OWNED = "00000000-0000-4000-8000-000000000303";
const RUN = "00000000-0000-4000-8000-000000000401";

function reply(result: unknown): QueryResponse {
  return { request_id: PROJECT, watermark: null, result };
}

describe("Liens de l’inspecteur Agents", () => {
  it("ouvre les terminaux de la mission attestée et répercute la réaffectation sans doublon", async () => {
    const user = userEvent.setup();
    const openTerminal = vi.fn();
    const openRun = vi.fn();
    let missionId = FIRST;
    const terminalA = {
      terminal_id: TERMINAL_A,
      mission_id: FIRST,
      owner_agent_id: null,
      purpose_key: "Terminal Alpha",
      state: "ready",
    };
    const terminalB = {
      ...terminalA,
      terminal_id: TERMINAL_B,
      mission_id: SECOND,
      purpose_key: "Terminal Beta",
    };
    const directlyOwned = {
      ...terminalA,
      terminal_id: OWNED,
      owner_agent_id: AGENT,
      purpose_key: "Terminal de travail",
    };
    const transport = new FixtureTransport({
      queries: {
        ListAgents: reply({
          items: [
            { agent_id: AGENT, project_id: PROJECT, level: "N", state: "active", revision: 1 },
            {
              agent_id: OTHER_AGENT,
              project_id: PROJECT,
              level: "N",
              state: "active",
              revision: 1,
            },
          ],
        }),
        GetAgent: ({ payload }) =>
          reply({ agent_id: payload.agent_id, project_id: PROJECT, revision: 1 }),
        GetActivitySnapshot: reply({ sequence: 2, recent_events: [] }),
        ListInvocations: ({ payload }) =>
          reply({
            items:
              payload.agent_id === AGENT
                ? [{ invocation_id: RUN, run_id: RUN, agent_id: AGENT, state: "completed" }]
                : [],
          }),
        DiscoverTerminals: ({ project_id, payload }) => {
          expect(project_id).toBe(PROJECT);
          const items = [terminalA, terminalB, directlyOwned].filter(
            (terminal) =>
              !payload.agent_id ||
              (payload.agent_id === AGENT &&
                (terminal.owner_agent_id === AGENT || terminal.mission_id === missionId)),
          );
          return reply({ items });
        },
      },
    });
    const panel = (attempt: number) => (
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={attempt}
        mission={{
          id: FIRST,
          projectId: PROJECT,
          title: "Livraison Alpha",
          revision: 1,
          leaderAgentId: null,
          ownerAgentId: null,
        }}
        onOpenRun={openRun}
        onOpenTerminal={openTerminal}
        onRefresh={() => {}}
      />
    );
    const view = render(panel(0));
    const nodes = await screen.findAllByRole("button", { name: /Inspecter Exécutant/ });
    const selected = nodes.find((node) => node.dataset.agentId === AGENT);
    const unrelated = nodes.find((node) => node.dataset.agentId === OTHER_AGENT);
    if (!selected || !unrelated) throw new Error("Les deux agents attendus doivent être visibles.");
    await user.click(selected);

    const terminals = within(await screen.findByRole("region", { name: "Terminaux liés" }));
    const rows = terminals.getAllByRole("listitem");
    expect(rows).toHaveLength(2);
    const [missionTerminal, ownedTerminal] = rows;
    if (!missionTerminal || !ownedTerminal) throw new Error("Les deux terminaux sont attendus.");
    expect(missionTerminal).toHaveTextContent("Terminal de la mission Livraison Alpha");
    expect(missionTerminal).toHaveTextContent("Terminal Alpha");
    expect(ownedTerminal).toHaveTextContent("Terminal de travail");
    expect(ownedTerminal).not.toHaveTextContent("Terminal de la mission");
    expect(terminals.queryByText("Terminal Beta")).not.toBeInTheDocument();
    await user.click(within(missionTerminal).getByRole("button", { name: "Ouvrir ce terminal" }));
    expect(openTerminal).toHaveBeenCalledExactlyOnceWith(TERMINAL_A);
    await user.click(screen.getByRole("button", { name: "Ouvrir le run lié" }));
    expect(openRun).toHaveBeenCalledExactlyOnceWith(RUN);

    missionId = SECOND;
    view.rerender(panel(1));
    expect(await screen.findByText("Terminal Beta")).toBeVisible();
    const refreshed = within(screen.getByRole("region", { name: "Terminaux liés" }));
    expect(refreshed.queryByText("Terminal Alpha")).not.toBeInTheDocument();
    expect(refreshed.getAllByRole("listitem")).toHaveLength(2);

    await user.click(unrelated);
    expect(await screen.findByText("Aucune exécution enregistrée pour cet agent.")).toBeVisible();
    expect(screen.queryByRole("region", { name: "Terminaux liés" })).not.toBeInTheDocument();
  });
});

// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { AgentGovernanceActions } from "../components/AgentGovernanceActions";
import { decodeAgentGovernance, decodeHierarchyAgentPage } from "../components/hierarchyData";
import { useSpaceCommand } from "../spaces/shared";
import { FixtureTransport } from "../test/fixtureTransport";
import type { GuiCommandInput } from "../ipc/types";

const AGENT = "00000000-0000-4000-8000-000000000221";
const PROJECT = "00000000-0000-4000-8000-000000000222";
const STREAM = "00000000-0000-4000-8000-000000000223";
function Form({
  transport,
  state = "active",
  fresh = true,
}: {
  transport: FixtureTransport;
  state?: string;
  fresh?: boolean;
}) {
  const command = useSpaceCommand(transport);
  return (
    <AgentGovernanceActions
      agentId={AGENT}
      governance={decodeAgentGovernance({
        status: state,
        scope_kind: "project",
        scope_id: PROJECT,
        revision: 12,
        reason: null,
        guard_propagation_state: null,
      })}
      globalGovernance={null}
      command={command}
      fresh={fresh}
    />
  );
}

describe("T-F014 V2 — gouvernance des agents avec révision du sujet", () => {
  it.each([
    ["active", "Suspendre cet agent", "SuspendSubject"],
    ["suspended", "Reprendre cet agent", "ResumeSubject"],
  ] as const)(
    "transmet %s sans substituer la révision logique de l’agent",
    async (state, button, operation) => {
      const transport = new FixtureTransport({
        commands: {
          [operation]: ({ command_id, aggregate_id }: GuiCommandInput) => ({
            receipt_id: STREAM,
            command_id,
            aggregate_id,
            state: "accepted",
            new_revision: 13,
            accepted_at: "2026-12-05T05:00:00Z",
            operation_id: null,
            event_cursor: { stream_id: STREAM, sequence: 3 },
          }),
        },
      });
      const user = userEvent.setup();
      render(<Form transport={transport} state={state} />);
      const action = screen.getByRole("button", { name: button });
      expect(action).toBeDisabled();
      await user.type(
        screen.getByRole("textbox", { name: "Motif de la modification d’accès" }),
        "Contrôle du parcours",
      );
      await user.click(action);
      await waitFor(() => {
        expect(transport.commands(operation)).toHaveLength(1);
      });
      expect(transport.commands(operation)[0]?.request).toMatchObject({
        project_id: PROJECT,
        aggregate_id: AGENT,
        expected_revision: 12,
        payload: {
          subject_kind: "agent",
          subject_id: AGENT,
          scope_kind: "project",
          scope_id: PROJECT,
          reason: "Contrôle du parcours",
        },
      });
    },
  );
  it("n’offre aucune reprise après révocation et garde un état illisible inconnu", () => {
    render(<Form transport={new FixtureTransport()} state="revoked" />);
    expect(screen.getByText("Révoqué · Ce projet")).toBeVisible();
    expect(screen.queryByRole("button")).toBeNull();
    expect(decodeAgentGovernance({ status: "active", revision: 4 })).toBeNull();
    const [agent] = decodeHierarchyAgentPage({
      items: [
        {
          agent_id: AGENT,
          level: "n",
          state: "dormant",
          project_id: PROJECT,
          revision: 5,
          governance: {
            status: "suspended",
            scope_kind: "project",
            scope_id: PROJECT,
            revision: 12,
          },
        },
      ],
    }).items;
    expect(agent?.revision).toBe(5);
    expect(agent?.governance?.revision).toBe(12);
    expect(agent?.governance?.status).toBe("suspended");
  });
  it("garde les mutations désactivées pendant une relecture", async () => {
    const user = userEvent.setup();
    render(<Form transport={new FixtureTransport()} fresh={false} />);
    await user.type(
      screen.getByRole("textbox", { name: "Motif de la modification d’accès" }),
      "Contrôle",
    );
    expect(screen.getByRole("button", { name: "Suspendre cet agent" })).toBeDisabled();
  });
});

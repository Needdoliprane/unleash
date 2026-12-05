// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { HierarchyPanel } from "../components/HierarchyPanel";
import { eventRelatesToAgent } from "../components/hierarchyData";
import type { EventEnvelope, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000101";
const STREAM = "00000000-0000-4000-8000-000000000102";

function agent(index: number, level: "n_plus2" | "n_plus1", parent?: number) {
  const identity = (value: number) => "00000000-0000-4000-8000-00000000020" + String(value);
  return {
    agent_id: identity(index),
    name: "Agent " + String(index),
    level,
    project_id: PROJECT,
    revision: 1,
    state: "active",
    organization_parent_id: parent === undefined ? null : identity(parent),
  };
}

function ok(result: unknown): QueryResponse {
  return { request_id: STREAM, watermark: { stream_id: STREAM, sequence: 12 }, result };
}

function show(transport: FixtureTransport) {
  return (
    <HierarchyPanel
      transport={transport}
      projectId={PROJECT}
      enabled
      attempt={0}
      onRefresh={() => {}}
    />
  );
}

const STRATEGIST = agent(1, "n_plus2");
const OUTSIDE_PARENT = agent(4, "n_plus2");
const OUTSIDE_CHILD = agent(8, "n_plus1", 4);
const agents = [
  STRATEGIST,
  agent(2, "n_plus2"),
  agent(3, "n_plus2"),
  OUTSIDE_PARENT,
  agent(5, "n_plus1", 1),
  agent(6, "n_plus1", 1),
  agent(7, "n_plus1", 1),
  OUTSIDE_CHILD,
];

const EVENT: EventEnvelope = {
  event_id: "00000000-0000-4000-8000-000000000103",
  stream_id: STREAM,
  sequence: 12,
  event_type: "AgentCreated",
  schema_version: 1,
  occurred_at: "2026-12-05T12:00:00Z",
  recorded_at: "2026-12-05T12:00:00Z",
  project_id: PROJECT,
  aggregate_id: OUTSIDE_CHILD.agent_id,
  aggregate_revision: 1,
  actor_ref: "user:local",
  correlation_id: PROJECT,
  causation: { kind: "command", id: PROJECT },
  command_id: PROJECT,
  payload_hash: "sha256:0000000000000000000000000000000000000000000000000000000000000000",
  payload: {
    agent_id: OUTSIDE_CHILD.agent_id,
    organization_parent_id: OUTSIDE_PARENT.agent_id,
    owner_agent_id: STRATEGIST.agent_id,
  },
  sensitivity: "project",
};

describe("T-F014 — identité du sujet d’un événement de gouvernance", () => {
  const subjectEvent = (eventType: string, payload: EventEnvelope["payload"]) => ({
    envelope: { ...EVENT, event_type: eventType, aggregate_id: STREAM, payload },
    severity: "info" as const,
    summary: "Accès de l’agent",
  });

  it.each(["SubjectSuspended", "SubjectResumed", "SubjectRevoked"])(
    "rattache %s à son agent malgré un agrégat distinct",
    (eventType) => {
      const row = subjectEvent(eventType, {
        subject_kind: "agent",
        subject_id: OUTSIDE_PARENT.agent_id,
      });
      expect(eventRelatesToAgent(row, OUTSIDE_PARENT.agent_id)).toBe(true);
      expect(eventRelatesToAgent(row, OUTSIDE_CHILD.agent_id)).toBe(false);
    },
  );

  it.each([
    { subject_kind: "actor", subject_id: OUTSIDE_PARENT.agent_id },
    { subject_id: OUTSIDE_PARENT.agent_id },
    { subject_kind: "agent" },
    { subject_kind: "agent", subject_id: [OUTSIDE_PARENT.agent_id] },
  ])("exige un sujet de type agent et un identifiant exact (%j)", (payload) => {
    const row = subjectEvent("SubjectResumed", payload);
    expect(eventRelatesToAgent(row, OUTSIDE_PARENT.agent_id)).toBe(false);
  });
});

describe("T-F014 — agents hors coupe et frise du même projet", () => {
  it("révèle et surligne les trois agents attestés puis restitue le focus et la coupe", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListAgents: ok({ items: agents }),
        ListInvocations: ok({ items: [] }),
        GetActivitySnapshot: ok({ sequence: 12, recent_events: [EVENT] }),
        GetAgent: ({ payload }) => ok(agents.find((row) => row.agent_id === payload.agent_id)),
        DiscoverTerminals: ok({ items: [] }),
      },
    });
    render(show(transport));
    const eventButton = await screen.findByRole("button", { name: /Agent créé/ });
    expect(screen.queryByRole("button", { name: /Inspecter Agent [48]/ })).toBeNull();
    await user.click(eventButton);
    for (const index of [1, 4, 8]) {
      expect(
        screen.getByRole("button", { name: new RegExp("Inspecter Agent " + String(index)) }),
      ).toHaveAttribute("aria-pressed", "true");
    }
    const link = screen.getByRole("button", { name: "Lien de Agent 4 à Agent 8 · 1 événement" });
    expect(link).toBeVisible();
    expect(screen.getByRole("button", { name: /Inspecter Agent 7/ })).toHaveAttribute(
      "aria-pressed",
      "false",
    );
    await user.click(screen.getByRole("button", { name: "Fermer le détail" }));
    expect(eventButton).toHaveFocus();
    expect(screen.queryByRole("button", { name: /Inspecter Agent [48]/ })).toBeNull();
  });

  it.each([false, true])(
    "masque les quantités d’activité sans lecture, refus=%s",
    async (refused) => {
      const transport = new FixtureTransport({
        queries: {
          ListAgents: ok({ items: [STRATEGIST] }),
          ListInvocations: ok({ items: [] }),
          GetActivitySnapshot: () => {
            if (refused) throw new Error("Activité indisponible");
            return ok({ sequence: 12, recent_events: [] });
          },
        },
      });
      if (!refused) transport.hold("GetActivitySnapshot");
      render(show(transport));
      const card = await screen.findByRole("button", { name: "Inspecter Agent 1 — N+2" });
      expect(
        await screen.findByText(refused ? "Activité indisponible." : /Chargement de l’activité/),
      ).toBeVisible();
      expect(within(card).queryByText(/événement récent|événements récents/)).toBeNull();
    },
  );
});

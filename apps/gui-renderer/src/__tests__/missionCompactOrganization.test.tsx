// SPDX-License-Identifier: Apache-2.0
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { EventEnvelope, QueryResponse } from "../ipc/types";
import { MissionsSpace } from "../spaces/MissionsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000221";
const MISSION = "00000000-0000-4000-8000-000000000222";
const AGENT = "00000000-0000-4000-8000-000000000223";
const EVENT: EventEnvelope = {
  event_id: "00000000-0000-4000-8000-000000000224",
  stream_id: PROJECT,
  sequence: 1,
  event_type: "TaskAssigned",
  schema_version: 1,
  occurred_at: "2026-12-05T10:00:00Z",
  recorded_at: "2026-12-05T10:00:00Z",
  project_id: PROJECT,
  aggregate_id: MISSION,
  aggregate_revision: 1,
  actor_ref: "user:local",
  correlation_id: MISSION,
  causation: { kind: "command", id: MISSION },
  command_id: MISSION,
  payload_hash: `sha256:${"0".repeat(64)}`,
  payload: { agent_id: AGENT, mission_id: MISSION },
  sensitivity: "project",
};
function reply(result: unknown): QueryResponse {
  return { request_id: PROJECT, result, watermark: null };
}
function fixture(populated = true) {
  return new FixtureTransport({
    queries: {
      ListProjects: reply([{ project_id: PROJECT, name: "Atlas" }]),
      ListMissions: reply({
        items: [
          {
            mission_id: MISSION,
            title: "Livrer Atlas",
            state: "active",
            project_id: PROJECT,
            revision: 1,
          },
        ],
      }),
      ListAgents: reply({
        items: populated
          ? [
              {
                agent_id: AGENT,
                level: "n_plus2",
                project_id: PROJECT,
                revision: 1,
                state: "active",
              },
            ]
          : [],
      }),
      GetAgent: reply({ agent_id: AGENT, project_id: PROJECT, revision: 1 }),
      ListInvocations: reply({ items: [] }),
      DiscoverTerminals: reply({ items: [] }),
      ListAlerts: reply({
        items: [{ alert_id: PROJECT, message: "Alerte à examiner", severity: "attention" }],
      }),
      ListDecisions: reply({ items: [] }),
      ListDependencies: reply({ items: [] }),
      GetActivitySnapshot: reply({ recent_events: populated ? [EVENT] : [] }),
    },
  });
}

describe("V2-39 — organisation secondaire de Missions & Échanges", () => {
  it("replie les agents sans masquer le contexte mission, les actions ni les dépendances et alertes", async () => {
    const user = userEvent.setup();
    const transport = fixture();
    render(<MissionsSpace transport={transport} />);
    expect(await screen.findByRole("heading", { name: "Livrer Atlas" })).toBeVisible();
    const summary = await screen.findByText("1 agent chargé · N+2 : 1 · N+1 : 0 · N : 0");
    expect(summary).toHaveAccessibleName("1 agent chargé · N+2 : 1 · N+1 : 0 · N : 0");
    expect(summary.closest("details")).not.toHaveAttribute("open");
    expect(screen.getByRole("button", { name: "Inspecter Stratège 1 — N+2" })).not.toBeVisible();
    expect(screen.getByRole("region", { name: "Activité récente" })).toBeVisible();
    expect(screen.getByText("Dépendances de la mission")).toBeVisible();
    expect(screen.getByText("Alerte à examiner")).toBeVisible();
    expect(screen.getByRole("button", { name: "Voir les échanges" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Examiner une décision" }));
    expect(await screen.findByRole("region", { name: "Décisions et approbations" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Confirmer décision mission" })).toBeDisabled();
    await user.click(summary);
    expect(screen.getByRole("button", { name: "Inspecter Stratège 1 — N+2" })).toBeVisible();
    await user.click(summary);
    await user.click(
      within(screen.getByRole("region", { name: "Activité récente" })).getByRole("button", {
        name: /Tâche affectée/,
      }),
    );
    expect(summary.closest("details")).toHaveAttribute("open");
    expect(screen.getByRole("button", { name: "Inspecter Stratège 1 — N+2" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Fermer le détail" }));
    expect(
      within(screen.getByRole("region", { name: "Activité récente" })).getByRole("button", {
        name: /Tâche affectée/,
      }),
    ).toHaveFocus();
    expect(screen.getByRole("heading", { name: "Livrer Atlas" })).toBeVisible();
    expect(transport.calls.filter((call) => call.method === "submitCommand")).toHaveLength(0);
  });
  it("conserve les trois niveaux vides directement visibles et le contexte mission", async () => {
    const transport = fixture(false);
    render(<MissionsSpace transport={transport} />);
    expect(await screen.findByText("Aucun agent enregistré dans ce projet.")).toBeVisible();
    expect(screen.queryByTestId("overview-organization")).toBeNull();
    expect(screen.getByText("Définir l’objectif et l’organisation.")).toBeVisible();
    expect(screen.getByText("Coordonner la mission et ses ressources.")).toBeVisible();
    expect(screen.getByText("Réaliser une tâche bornée.")).toBeVisible();
    expect(screen.getByRole("heading", { name: "Livrer Atlas" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Voir les échanges" })).toBeVisible();
    expect(screen.getByRole("region", { name: "Activité récente" })).toBeVisible();
    expect(screen.getByText("Dépendances de la mission")).toBeVisible();
    expect(transport.calls.filter((call) => call.method === "submitCommand")).toHaveLength(0);
  });
});

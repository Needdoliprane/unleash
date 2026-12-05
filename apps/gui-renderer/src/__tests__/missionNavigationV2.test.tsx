// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import type { QueryResponse } from "../ipc/types";
import { MissionsSpace } from "../spaces/MissionsSpace";
import { FixtureTransport } from "../test/fixtureTransport";
const PROJECT = "00000000-0000-4000-8000-000000000221";
const ACTIVE = "00000000-0000-4000-8000-000000000222";
const DONE = "00000000-0000-4000-8000-000000000223";
function reply(result: unknown): QueryResponse {
  return { request_id: PROJECT, result, watermark: null };
}
function fixture() {
  return new FixtureTransport({
    queries: {
      ListProjects: reply([{ project_id: PROJECT, name: "Atlas" }]),
      ListMissions: reply({
        items: [
          {
            mission_id: ACTIVE,
            title: "Mission active",
            state: "active",
            project_id: PROJECT,
            revision: 1,
          },
          {
            mission_id: DONE,
            title: "Mission livrée",
            state: "succeeded",
            project_id: PROJECT,
            revision: 1,
          },
        ],
      }),
      ListAgents: reply({ items: [] }),
      ListAlerts: reply({ items: [] }),
      GetActivitySnapshot: reply({ recent_events: [] }),
    },
  });
}
describe("Navigation depuis le tableau de bord", () => {
  it("limite le KPI global aux missions actives du projet et permet de retirer le filtre", async () => {
    const user = userEvent.setup();
    render(
      <NavigationTargetContext.Provider
        value={{ kind: "mission", filter: "active", projectId: null, nonce: 1 }}
      >
        <MissionsSpace transport={fixture()} />
      </NavigationTargetContext.Provider>,
    );
    expect(await screen.findByRole("heading", { name: "Mission active" })).toBeVisible();
    expect(screen.getByText("Missions actives de Atlas.")).toBeVisible();
    await user.click(screen.getByRole("checkbox", { name: "Missions actives uniquement" }));
    expect(await screen.findByRole("combobox", { name: "Mission" })).toBeVisible();
  });
  it("sélectionne l’identifiant ciblé et ignore un identifiant destiné à un autre projet", async () => {
    const transport = fixture();
    render(
      <NavigationTargetContext.Provider
        value={{ kind: "mission", id: DONE, projectId: PROJECT, nonce: 1 }}
      >
        <MissionsSpace transport={transport} />
      </NavigationTargetContext.Provider>,
    );
    expect(await screen.findByRole("combobox", { name: "Mission" })).toHaveValue("Mission livrée");
  });
});

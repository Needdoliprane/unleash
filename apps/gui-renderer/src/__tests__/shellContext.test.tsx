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

  it("conserve la portée des modèles quand Paramètres sélectionne un autre projet dans le bandeau", async () => {
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: ok({ mode: "ready" }),
        ListProjects: ok([
          { project_id: alpha, name: "Alpha" },
          { project_id: beta, name: "Bêta" },
        ]),
        ListProviderProfiles: ok({ profiles: [], next_after_profile_id: null }),
      },
    });
    const user = userEvent.setup();
    render(<App transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Paramètres" }));
    const scope = screen.getByRole("combobox", { name: "Portée" });
    await user.click(scope);
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Bêta" }));
    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: "Projet ou espace de travail" })).toHaveValue(
        "Bêta",
      );
      expect(screen.getByRole("combobox", { name: "Portée" })).toHaveValue("Bêta");
      expect(transport.queries("ListProviderProfiles").at(-1)?.request.project_id).toBe(beta);
    });
  });

  it("place la saisie dans la question dès le clic depuis l’accueil", async () => {
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: ok({ mode: "ready" }),
        ListProjects: ok([{ project_id: alpha, name: "Alpha" }]),
      },
    });
    const user = userEvent.setup();
    render(<App transport={transport} />);
    await user.click(await screen.findByRole("button", { name: "Poser une question" }));
    const question = await screen.findByRole("textbox", { name: "Votre question" });
    await waitFor(() => {
      expect(question).toHaveFocus();
    });
    await user.keyboard("Comment va mon projet ?");
    expect(question).toHaveValue("Comment va mon projet ?");
  });

  it("affiche le projet de la démonstration autonome dans le sélecteur commun", async () => {
    render(<App demoMode agentCount={3} eventTotalCount={10} />);
    const context = screen.getByRole("combobox", { name: "Projet ou espace de travail" });
    await waitFor(() => {
      expect(context).toHaveValue("Qualification M0");
    });
  });
});

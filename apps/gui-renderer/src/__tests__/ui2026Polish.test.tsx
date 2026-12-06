// SPDX-License-Identifier: Apache-2.0

import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, isTransportDisconnectError } from "../App";
import { HomeConnectionNotice } from "../components/HomeConnectionNotice";
import { InspectorPanel } from "../components/InspectorPanel";
import { Skeleton } from "../components/Skeleton";
import { SpaceErrorBoundary } from "../components/SpaceErrorBoundary";
import { THEME_PREFERENCE_KEY, writeThemePreference } from "../ipc/uiPreferences";
import { OverviewSpace } from "../spaces/OverviewSpace";
import { DisplaySettings } from "../spaces/settings/DisplaySettings";
import { FixtureTransport } from "../test/fixtureTransport";
import appCssRaw from "virtual:app-css";
import tokensCssRaw from "virtual:tokens-css";

const PROJECT_ID = "00000000-0000-4000-8000-000000000a01";
const PROFILE_ID = "00000000-0000-4000-8000-000000000b01";

function okQuery(result: unknown) {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    result,
  };
}

describe("Lot 3 — Correctifs architecture & modernisation UI 2026", () => {
  afterEach(() => {
    try {
      window.localStorage.removeItem(THEME_PREFERENCE_KEY);
    } catch {
      // ignore
    }
    document.documentElement.removeAttribute("data-theme");
    vi.restoreAllMocks();
  });

  it("SpaceErrorBoundary capture une erreur de rendu, permet Réessayer et Retour à l’Accueil", async () => {
    const user = userEvent.setup();
    const onReturnHome = vi.fn();
    let shouldThrow = true;

    function UnstableChild() {
      if (shouldThrow) {
        throw new Error("Rendu interrompu pour test");
      }
      return <p>Contenu rétabli</p>;
    }

    render(
      <SpaceErrorBoundary spaceLabel="l’espace cible" onReturnHome={onReturnHome}>
        <UnstableChild />
      </SpaceErrorBoundary>,
    );

    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent(/Impossible d’afficher l’espace cible/i);
    expect(alert).toHaveTextContent(/Rendu interrompu pour test/);

    shouldThrow = false;
    await user.click(within(alert).getByRole("button", { name: "Réessayer" }));
    expect(screen.getByText("Contenu rétabli")).toBeVisible();

    shouldThrow = true;
    // Remonter avec un nouveau crash pour vérifier Retour à l'Accueil
    const { container } = render(
      <SpaceErrorBoundary spaceLabel="l’espace cible" onReturnHome={onReturnHome}>
        <UnstableChild />
      </SpaceErrorBoundary>,
    );
    const secondAlert = within(container).getByRole("alert");
    await user.click(within(secondAlert).getByRole("button", { name: "Retour à l’Accueil" }));
    expect(onReturnHome).toHaveBeenCalledOnce();
  });

  it("persiste le thème dans localStorage et suit prefers-color-scheme en mode system", async () => {
    const user = userEvent.setup();
    writeThemePreference("dark");

    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready" }),
        ListProjects: okQuery([]),
      },
    });
    const first = render(<App transport={transport} />);
    expect(document.documentElement).toHaveAttribute("data-theme", "dark");

    await user.click(screen.getByTestId("theme-toggle"));
    expect(document.documentElement).toHaveAttribute("data-theme", "light");
    expect(window.localStorage.getItem(THEME_PREFERENCE_KEY)).toBe("light");
    first.unmount();

    // Suivi du thème système sombre quand la préférence est "system"
    writeThemePreference("system");
    const origMatchMedia = window.matchMedia.bind(window);
    vi.spyOn(window, "matchMedia").mockImplementation((query: string) => {
      const list = origMatchMedia(query);
      Object.defineProperty(list, "matches", {
        configurable: true,
        value: query === "(prefers-color-scheme: dark)",
      });
      return list;
    });

    render(<App transport={transport} />);
    expect(document.documentElement).toHaveAttribute("data-theme", "dark");
  });

  it("DisplaySettings expose le sélecteur de thème clair / sombre / système", async () => {
    const user = userEvent.setup();
    render(<DisplaySettings />);
    const select = screen.getByRole("combobox", { name: "Thème de l'interface" });
    await user.selectOptions(select, "dark");
    expect(window.localStorage.getItem(THEME_PREFERENCE_KEY)).toBe("dark");
  });

  it("TopBar ferme le popover de connexion sur clic extérieur et affiche ⌘K sur macOS", async () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
    );
    const user = userEvent.setup();
    render(<App demoMode agentCount={2} eventTotalCount={4} diffLineCount={4} />);

    expect(screen.getByRole("button", { name: "Palette de commandes (⌘K)" })).toBeInTheDocument();

    const badgeSummary = screen.getByText(/Connexion locale/i).closest("summary");
    expect(badgeSummary).not.toBeNull();
    const details = badgeSummary?.closest("details") ?? null;
    expect(details).not.toBeNull();
    if (!badgeSummary || !details) return;

    await user.click(badgeSummary);
    expect(details.open).toBe(true);

    // unleash.ipc.v2 est replié dans Protocole, hors vue principale ouverte
    const protocolDetails = within(details).getByText("Protocole").closest("details");
    expect(protocolDetails?.open).toBe(false);

    fireEvent(document, new Event("pointerdown", { bubbles: true }));
    expect(details.open).toBe(false);
  });

  it("détecte les erreurs socket plateforme et guide vers unleashd quand déconnecté", () => {
    expect(
      isTransportDisconnectError(
        Object.assign(new Error("No such file or directory"), { code: "InternalFailure" }),
      ),
    ).toBe(true);
    expect(isTransportDisconnectError(new Error("Connection refused"))).toBe(true);
    expect(isTransportDisconnectError(new Error("daemon non démarré"))).toBe(true);
    expect(
      isTransportDisconnectError(
        Object.assign(new Error("Accès refusé"), { code: "CapabilityDenied" }),
      ),
    ).toBe(false);

    const transport = new FixtureTransport({});
    render(
      <HomeConnectionNotice
        status="disconnected"
        mode={null}
        disconnectReason="No such file or directory (os error 2)"
        transport={transport}
        refreshSignal={0}
        onRefresh={vi.fn()}
        onOpenActivity={vi.fn()}
      />,
    );

    const summary = screen.getByTestId("connected-home-summary");
    expect(summary).toHaveTextContent(/socket local du daemon est absent/i);
    expect(summary).toHaveTextContent(/unleashd/);
    expect(summary).toHaveTextContent(/No such file or directory/);
  });

  it("OverviewSpace affiche Démarrer en 3 étapes puis se compacte lorsque projet et modèle sont prêts", async () => {
    const onConfigureModel = vi.fn();
    const onNavigateSpace = vi.fn();

    const unconfigured = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready" }),
        ListProjects: okQuery([]),
        GetOverview: okQuery({
          projects_count: 0,
          active_goals_count: 0,
          active_missions_count: 0,
          active_runs_count: 0,
        }),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ListAlerts: okQuery([]),
        InspectRecovery: okQuery({}),
      },
    });

    const user = userEvent.setup();
    const first = render(
      <OverviewSpace
        transport={unconfigured}
        onNavigateSpace={onNavigateSpace}
        onConfigureModel={onConfigureModel}
      />,
    );

    const onboarding = await screen.findByRole("region", { name: "Démarrer en 3 étapes" });
    expect(onboarding).toBeVisible();
    await user.click(within(onboarding).getByRole("button", { name: "Configurer un modèle IA" }));
    expect(onConfigureModel).toHaveBeenCalledOnce();
    first.unmount();

    const configured = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready" }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]),
        GetOverview: okQuery({
          projects_count: 1,
          active_goals_count: 0,
          active_missions_count: 0,
          active_runs_count: 0,
        }),
        ListProviderProfiles: okQuery({
          profiles: [
            {
              profile_id: PROFILE_ID,
              profile_version: 1,
              profile_version_ref: `provider-profile:${PROFILE_ID}:1`,
              provider_kind: "ollama",
              model: "qwen2.5:7b",
              data_locality: "local_only",
              qualification: "qualified",
            },
          ],
          next_after_profile_id: null,
        }),
        ListAlerts: okQuery([]),
        InspectRecovery: okQuery({}),
        ListAgents: okQuery({ items: [] }),
        ListGoals: okQuery([]),
        ListMissions: okQuery({ items: [] }),
        ListRuns: okQuery({ items: [] }),
        GetActivitySnapshot: okQuery({ recent_events: [] }),
      },
    });

    render(
      <OverviewSpace
        transport={configured}
        onNavigateSpace={onNavigateSpace}
        onConfigureModel={onConfigureModel}
      />,
    );

    await waitFor(() => {
      expect(
        screen.queryByRole("region", { name: "Démarrer en 3 étapes" }),
      ).not.toBeInTheDocument();
    });
    expect(screen.getByRole("button", { name: "Poser une question" })).toBeVisible();
  });

  it("Skeleton expose role=status accessible et InspectorPanel utilise une liste HTML valide", () => {
    render(<Skeleton variant="space" label="Chargement de test…" />);
    const status = screen.getByRole("status");
    expect(status).toHaveAttribute("aria-busy", "true");
    expect(status).toHaveTextContent("Chargement de test…");

    const { container } = render(
      <InspectorPanel
        selectedAgent={{
          id: "ag-1",
          parentId: null,
          name: "Agent N+2",
          level: "N+2",
          role: "Leader",
          model: "local",
          logicalState: "active",
          invocationState: "idle",
          blockedReason: null,
          depth: 0,
          hasChildren: false,
        }}
        selectedEvent={null}
      />,
    );
    expect(container.querySelector("dl > div")).toBeNull();
    expect(container.querySelectorAll("ul.inspector-list > li").length).toBeGreaterThanOrEqual(7);
  });

  it("supprime Arial et Courier New des feuilles tokens.css et app.css", () => {
    expect(tokensCssRaw).not.toMatch(/Arial|Courier New/i);
    expect(appCssRaw).not.toMatch(/Arial|Courier New/i);
  });
});

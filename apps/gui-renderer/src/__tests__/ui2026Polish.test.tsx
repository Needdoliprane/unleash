// SPDX-License-Identifier: Apache-2.0

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, isTransportDisconnectError } from "../App";
import { HomeConnectionNotice } from "../components/HomeConnectionNotice";
import { InspectorPanel } from "../components/InspectorPanel";
import { Skeleton } from "../components/Skeleton";
import { SpaceErrorBoundary } from "../components/SpaceErrorBoundary";
import { WorkflowGraph } from "../components/workflows/WorkflowGraph";
import {
  THEME_PREFERENCE_KEY,
  writeShortcutModePreference,
  writeThemePreference,
  writeUiScalePreference,
} from "../ipc/uiPreferences";
import { MissionsSpace } from "../spaces/MissionsSpace";
import { OverviewSpace } from "../spaces/OverviewSpace";
import { DisplaySettings } from "../spaces/settings/DisplaySettings";
import { formatApprovalReason, formatEnumLabel } from "../spaces/shared";
import { TerminalsSpace } from "../spaces/TerminalsSpace";
import { FixtureTransport } from "../test/fixtureTransport";
import appCssRaw from "virtual:app-css";
import hierarchyPanelCssRaw from "virtual:hierarchy-panel-css";
import tokensCssRaw from "virtual:tokens-css";
import workflowGraphCssRaw from "virtual:workflow-graph-css";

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

  it("DisplaySettings expose le sélecteur de thème clair / sombre / système et se synchronise sur changement externe", async () => {
    const user = userEvent.setup();
    render(<DisplaySettings />);
    const select = screen.getByRole("combobox", { name: "Thème de l'interface" });
    await user.selectOptions(select, "dark");
    expect(window.localStorage.getItem(THEME_PREFERENCE_KEY)).toBe("dark");
    expect(select).toHaveValue("dark");

    act(() => {
      writeThemePreference("light");
      writeUiScalePreference(125);
      writeShortcutModePreference("alt_modifier");
    });

    expect(select).toHaveValue("light");
    expect(screen.getByRole("combobox", { name: "Taille du texte de l'interface" })).toHaveValue(
      "125",
    );
    expect(screen.getByRole("combobox", { name: "Raccourcis clavier des espaces" })).toHaveValue(
      "alt_modifier",
    );
  });

  it("SpaceErrorBoundary se réinitialise automatiquement lorsque resetKey change", () => {
    let shouldThrow = true;
    function ConditionalCrash() {
      if (shouldThrow) throw new Error("Crash transitoire");
      return <p>Vue rétablie via resetKey</p>;
    }

    const { rerender } = render(
      <SpaceErrorBoundary spaceLabel="le diagnostic" resetKey="proj-a">
        <ConditionalCrash />
      </SpaceErrorBoundary>,
    );
    expect(screen.getByRole("alert")).toHaveTextContent(/Crash transitoire/);

    shouldThrow = false;
    rerender(
      <SpaceErrorBoundary spaceLabel="le diagnostic" resetKey="proj-b">
        <ConditionalCrash />
      </SpaceErrorBoundary>,
    );
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByText("Vue rétablie via resetKey")).toBeVisible();
  });

  it("WorkflowGraph place la barre de zoom flottante dans .workflow-graph-stage et utilise les vrais WorkflowNodeKind en CSS", () => {
    const { container } = render(
      <WorkflowGraph
        title="Graphe de test"
        graph={{
          nodes: [
            { id: "n1", label: "Entrée", kind: "input", column: 0, row: 0 },
            { id: "n2", label: "Condition", kind: "choice", column: 1, row: 0 },
            { id: "n3", label: "Sortie", kind: "output", column: 2, row: 0 },
          ],
          edges: [
            { from: "n1", to: "n2", label: "Début" },
            { from: "n2", to: "n3", label: "Fin" },
          ],
        }}
      />,
    );
    const stage = container.querySelector(".workflow-graph-stage");
    expect(stage).not.toBeNull();
    expect(stage?.querySelector(".workflow-graph-toolbar")).not.toBeNull();
    expect(workflowGraphCssRaw).not.toContain('[data-kind="trigger"]');
    expect(workflowGraphCssRaw).not.toContain('[data-kind="condition"]');
    expect(workflowGraphCssRaw).not.toContain('[data-kind="for_each"]');
    expect(workflowGraphCssRaw).toContain('[data-kind="input"]');
    expect(workflowGraphCssRaw).toContain('[data-kind="choice"]');
    expect(workflowGraphCssRaw).toContain('[data-kind="decision"]');
    expect(workflowGraphCssRaw).toContain('[data-kind="loop"]');
    expect(workflowGraphCssRaw).toContain('[data-kind="output"]');
    expect(workflowGraphCssRaw).toContain('[data-kind="fail"]');
    expect(workflowGraphCssRaw).toContain("@media (max-width: 480px)");
    expect(workflowGraphCssRaw).not.toMatch(/\.workflow-graph-node:hover\s*\{[^}]*\bborder-color:/);
    expect(workflowGraphCssRaw).not.toMatch(
      /\.workflow-graph-node\[aria-pressed="true"\]\s*\{[^}]*\bborder-color:/,
    );
    expect(hierarchyPanelCssRaw).toContain('[data-agent-level="N+2"]');
    expect(hierarchyPanelCssRaw).toContain('[data-agent-level="N+1"]');
    expect(hierarchyPanelCssRaw).toContain('[data-agent-level="N"]');
    expect(hierarchyPanelCssRaw).not.toMatch(
      /\.hierarchy-node\[aria-pressed="true"\]\s*\{[^}]*\bborder-color:/,
    );
  });

  it("WorkflowGraph Ajuster à la vue déduit la marge réservée à la barre flottante", async () => {
    const user = userEvent.setup();
    render(
      <WorkflowGraph
        title="Graphe ajusté"
        graph={{
          nodes: [
            { id: "n1", label: "Haut", kind: "input", column: 0, row: 0 },
            { id: "n2", label: "Milieu", kind: "choice", column: 0, row: 1 },
            { id: "n3", label: "Bas", kind: "output", column: 0, row: 2 },
          ],
          edges: [
            { from: "n1", to: "n2", label: "Début" },
            { from: "n2", to: "n3", label: "Fin" },
          ],
        }}
      />,
    );
    const canvas = screen.getByRole("group", {
      name: "Surface du graphe, défilement horizontal et vertical",
    });
    Object.defineProperty(canvas, "clientWidth", { value: 1200, configurable: true });
    Object.defineProperty(canvas, "clientHeight", { value: 360, configurable: true });
    canvas.style.paddingBottom = "68px";
    await user.click(screen.getByRole("button", { name: "Ajuster à la vue" }));
    const reset = screen.getByRole("button", { name: "Réinitialiser la vue du graphe" });
    const pctMatch = /(\d+(?:,\d+)?)\s*%/.exec(reset.textContent);
    expect(pctMatch).not.toBeNull();
    const pct = Number((pctMatch?.[1] ?? "100").replace(",", "."));
    // Without subtracting 68px padding, (360-8)/364 = 96.7%; with 68px subtracted, (292-8)/364 = 78.0%.
    expect(pct).toBeLessThan(85);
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
    // BUG-M58-06 : un OutcomeUnknown métier (reason_code non nul, ex. GIT_OUTCOME_UNKNOWN)
    // provient d'un daemon vivant et ne doit jamais déclencher flagTransportDrop().
    expect(
      isTransportDisconnectError(
        Object.assign(new Error("Issue du CAS Git à réconcilier"), {
          code: "OutcomeUnknown",
          reason_code: "GIT_OUTCOME_UNKNOWN",
          retry_class: "after_reconciliation",
        }),
      ),
    ).toBe(false);
    // Un OutcomeUnknown de transport sans reason_code reste classé comme rupture transport.
    expect(
      isTransportDisconnectError(
        Object.assign(new Error("Connexion IPC interrompue"), {
          code: "OutcomeUnknown",
          reason_code: null,
          retry_class: "after_reconciliation",
        }),
      ),
    ).toBe(true);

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
    expect(summary).toHaveTextContent(/canal local du service est absent/i);
    expect(summary).toHaveTextContent(/Démarrez le service local Unleash/i);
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

  it("UX-M58-10 & UX-M58-11 : traduit les états de dépendance (pending/satisfied) et motifs bruts (outcome_unknown) en français", () => {
    expect(formatEnumLabel("pending")).toBe("En attente");
    expect(formatEnumLabel("satisfied")).toBe("Satisfaite");
    expect(formatEnumLabel("unsatisfied")).toBe("Non satisfaite");
    expect(formatEnumLabel("current")).toBe("Courante");
    expect(formatEnumLabel("stale")).toBe("Obsolète");
    expect(formatEnumLabel("diverged")).toBe("Divergente");
    expect(formatEnumLabel("restored")).toBe("Restaurée");
    expect(formatApprovalReason("outcome_unknown")).toBe("Issue inconnue");
    expect(formatApprovalReason("state:outcome_unknown")).toBe("Issue inconnue");
    expect(formatApprovalReason("Effet incertain abandonné après audit")).toBe(
      "Effet incertain abandonné après audit",
    );
  });

  it("UX-M58-12 : nettoie les séquences ANSI CSI/OSC dans Historique du terminal (TerminalsSpace)", async () => {
    const user = userEvent.setup();
    const TERMINAL_ID = "00000000-0000-4000-8000-000000000t01".replace("t", "1");
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Astérive", revision: 1 }]),
        ListProcesses: okQuery([
          {
            terminal_id: TERMINAL_ID,
            process_run_uuid: "proc-ansi-1",
            cwd_canonical: "/tmp/asterive",
            state: "live",
            fence: 1,
            control_revision: 1,
          },
        ]),
        InspectRecovery: okQuery([]),
        ReadTerminalLog: okQuery({
          offset: 0,
          next_offset: null,
          lines: [
            "\u001b[?1034hsh-3.2$ \u001b[Kecho ASTERIVE-OK\r",
            "\u001b]0;xterm-title\u0007\u001b[32mASTERIVE-OK\u001b[0m",
          ],
        }),
      },
    });
    const { container } = render(<TerminalsSpace transport={transport} />);
    const historySummary = await screen.findByText("Historique du terminal", {
      selector: "summary",
    });
    await user.click(historySummary);
    await waitFor(() => {
      const pres = container.querySelectorAll("pre.space-code-preview");
      expect(pres.length).toBeGreaterThanOrEqual(2);
      for (const pre of pres) {
        expect(pre.textContent).toContain("ASTERIVE-OK");
        expect(pre.textContent).not.toContain("[?1034h");
        expect(pre.textContent).not.toContain("[K");
        expect(pre.textContent).not.toContain("[32m");
        expect(pre.textContent).not.toContain("xterm-title");
      }
    });
  });

  it("UX-M58-13 : humanise les décisions de mission (pas de token brut mission_decision (mission)) et affiche le motif", async () => {
    const user = userEvent.setup();
    const MISSION_ID = "00000000-0000-4000-8000-000000000e01";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Astérive", revision: 1 }]),
        ListMissions: okQuery([
          {
            mission_id: MISSION_ID,
            goal_id: "00000000-0000-4000-8000-000000000e02",
            title: "Mission Conformité",
            state: "active",
            revision: 2,
          },
        ]),
        ListAgents: okQuery([]),
        ListDependencies: okQuery([]),
        ListAlerts: okQuery([]),
        ListDecisions: okQuery([
          {
            decision_id: "00000000-0000-4000-8000-000000000e03",
            decision_kind: "mission_decision",
            subject_kind: "mission",
            title: "mission_decision (mission)",
            verdict: "accept",
            status: "succeeded",
            reason: "Revue de conformité validée après déclassification DPO",
          },
        ]),
      },
    });
    render(<MissionsSpace transport={transport} />);
    const openDecisions = await screen.findByRole("button", { name: "Examiner une décision" });
    await user.click(openDecisions);
    const panel = await screen.findByRole("region", { name: "Décisions et approbations" });
    expect(
      await within(panel).findByText(/Décision de mission · Accepter la clôture/i),
    ).toBeVisible();
    expect(
      within(panel).getByText("Revue de conformité validée après déclassification DPO"),
    ).toBeVisible();
    expect(within(panel).queryByText(/mission_decision/i)).not.toBeInTheDocument();
  });
});

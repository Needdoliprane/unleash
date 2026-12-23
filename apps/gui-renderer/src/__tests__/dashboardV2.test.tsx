// SPDX-License-Identifier: Apache-2.0
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { TopBar } from "../components/TopBar";
import { ShellNavigation, destinations } from "../components/ShellNavigation";
import { OverviewSpace } from "../spaces/OverviewSpace";
import { OverviewResume } from "../spaces/OverviewResume";
import { NavigationTargetContext, navigationTargetFromEvent } from "../ipc/navigationTarget";
import { ProjectContext } from "../ipc/projectContext";
import type { TimelineEventItem } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const alpha = "00000000-0000-4000-8000-000000000001";
const workspace = {
  id: "ws",
  projectId: alpha,
  repoId: "repo",
  worktreeId: "tree",
  rootPath: "/work/source",
  status: "active",
};
const props = {
  projects: [
    {
      id: alpha,
      name: "Alpha",
      description: "",
      revision: 1,
      weight: 1,
      primaryRootPath: null,
      sources: [],
      repositories: [],
    },
  ],
  workspaces: [workspace],
  projectId: alpha,
  workspace: null,
  onSelect: vi.fn(),
  onCreate: vi.fn(),
  onCreateWorkspace: vi.fn(),
  onMenu: vi.fn(),
  navExpanded: true,
  onPalette: vi.fn(),
  theme: "light" as const,
  onTheme: vi.fn(),
  status: "connecté",
  statusClass: "badge",
  diagnostics: null,
  projectsError: false,
  workspacesError: false,
  liveStatus: "",
};

describe("REQ-UI-001 — contexte explicite et navigation V2", () => {
  it("offre des sélecteurs distincts pour le projet et son espace sans changer la destination", async () => {
    const onSelect = vi.fn();
    const user = userEvent.setup();
    // FIAB-1619: deux espaces homonymes doivent transmettre chacun son objet complet.
    const other = { ...workspace, id: "ws-2", worktreeId: "tree-2", rootPath: "/archive/source" };
    render(<TopBar {...props} workspaces={[workspace, other]} onSelect={onSelect} />);
    expect(screen.getByRole("combobox", { name: "Projet actif" })).toHaveValue("Alpha");
    const spaces = screen.getByRole("combobox", { name: "Espace de travail" });
    await user.click(spaces);
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByText("/work/source"));
    expect(onSelect).toHaveBeenLastCalledWith(alpha, workspace);
    await user.click(spaces);
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByText("/archive/source"));
    expect(
      onSelect.mock.calls.at(-1),
      "FIAB-1619 / T10-09: passage au second dossier homonyme",
    ).toEqual([alpha, other]);
    expect(props.onCreate).not.toHaveBeenCalled();
  });

  it("propose l’ajout d’espace depuis le bandeau même lorsque le catalogue est vide", async () => {
    const user = userEvent.setup();
    const onCreateWorkspace = vi.fn();
    render(<TopBar {...props} workspaces={[]} onCreateWorkspace={onCreateWorkspace} />);
    await user.click(screen.getByRole("button", { name: "Ajouter un espace de travail" }));
    expect(onCreateWorkspace).toHaveBeenCalledOnce();
  });

  it("V2-42 expose les noms du contexte compact et garde les actions accessibles au clavier", async () => {
    const user = userEvent.setup();
    const onCreateWorkspace = vi.fn();
    const longWorkspace = { ...workspace, rootPath: "/fixture/workspace-documents" };
    render(
      <div className="app-shell" data-compact-nav="true">
        <TopBar
          {...props}
          projects={props.projects.map((project) => ({ ...project, name: "devseed-alpha" }))}
          workspaces={[longWorkspace]}
          workspace={longWorkspace}
          onCreateWorkspace={onCreateWorkspace}
        />
      </div>,
    );
    const project = screen.getByRole("combobox", { name: "Projet actif" });
    const spaces = screen.getByRole("combobox", { name: "Espace de travail" });
    expect(project).toHaveValue("devseed-alpha");
    expect(spaces).toHaveValue("workspace-documents");

    await user.tab();
    expect(screen.getByRole("button", { name: "Menu de navigation" })).toHaveFocus();
    await user.tab();
    expect(project).toHaveFocus();
    await user.tab();
    expect(screen.getByRole("button", { name: "Nouveau projet" })).toHaveFocus();
    await user.tab();
    expect(spaces).toHaveFocus();

    await user.keyboard("{ArrowDown}");
    expect(await screen.findByRole("option", { name: /workspace-documents/ })).toBeVisible();
    await user.keyboard("{Escape}");
    expect(spaces).toHaveFocus();
    await user.tab();
    expect(screen.getByRole("button", { name: "Ajouter un espace de travail" })).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(onCreateWorkspace).toHaveBeenCalledOnce();
  });

  it("masque la puce Git inconnue dans le bandeau tout en gardant l’état accessible dans les détails techniques", async () => {
    const user = userEvent.setup();
    const { rerender } = render(<TopBar {...props} workspace={workspace} />);
    expect(document.querySelector(".shell-git-status")).not.toBeInTheDocument();
    expect(screen.queryByText("Git propre")).not.toBeInTheDocument();

    await user.click(screen.getByTestId("connection-status-badge"));
    await user.click(screen.getByText("Détails techniques"));
    expect(screen.getByText("État Git inconnu")).toBeVisible();

    rerender(<TopBar {...props} workspace={workspace} gitState="clean" gitBranch="dev" />);
    const cleanPill = screen.getByText("Git propre", { selector: ".shell-git-status" });
    expect(cleanPill).toBeVisible();
    expect(cleanPill).toHaveAttribute("title", "dev");

    rerender(<TopBar {...props} workspace={workspace} gitState="dirty" gitBranch="dev" />);
    expect(screen.getByText("Git modifié", { selector: ".shell-git-status" })).toBeVisible();
  });

  it("garde Automatisations accessible par palette et conserve un seul accès latéral Workflows", () => {
    render(
      <ShellNavigation
        active="automations"
        narrow={false}
        expanded
        onSelect={vi.fn()}
        onClose={vi.fn()}
      />,
    );
    const nav = screen.getByRole("navigation");
    expect(within(nav).queryByRole("tab", { name: "Automatisations" })).not.toBeInTheDocument();
    expect(within(nav).getByRole("tab", { name: "Workflows" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    expect(destinations).toContain("automations");
    expect(
      within(nav)
        .getAllByRole("tab")
        .filter((tab) => tab.tabIndex === 0),
    ).toHaveLength(1);
  });

  it("ouvre les listes correspondantes depuis les quatre indicateurs avec un seul contrôle d’actualisation", async () => {
    const user = userEvent.setup();
    const open = vi.fn();
    const response = (result: unknown) => ({ request_id: alpha, result });
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: response({ mode: "ready" }),
        ListProjects: response([{ project_id: alpha, name: "Alpha" }]),
        GetOverview: response({
          projects_count: 2,
          active_goals_count: 3,
          active_missions_count: 4,
          active_runs_count: 5,
        }),
        ListAgents: response({ items: [] }),
        ListAlerts: response([]),
        InspectRecovery: response({ items: [] }),
        ListGoals: response([]),
        GetActivitySnapshot: response({ recent_events: [] }),
      },
    });
    render(
      <ProjectContext.Provider value={{ projectId: alpha, setProjectId: vi.fn(), workspace: null }}>
        <OverviewSpace transport={transport} onNavigateSpace={vi.fn()} onOpenTarget={open} />
      </ProjectContext.Provider>,
    );
    const cards = await screen.findByTestId("overview-daemon-counters");
    // FIAB-1620: le graphique d'activité doit afficher la somme (14) et non le nombre de catégories (4).
    const activity = screen.getByTestId("overview-activity-chart");
    const total = activity.querySelector(".ui-chart-metric-value");
    expect(total?.textContent, "FIAB-1620 / T10-10: somme des quatre compteurs d’activité").toBe(
      "14",
    );
    expect(within(activity).getByText("éléments suivis")).toBeVisible();
    const cases = [
      ["Voir projets · 2", "project"],
      ["Voir objectifs actifs · 3", "goal"],
      ["Voir missions actives · 4", "mission"],
      ["Voir exécutions non terminées · 5", "run"],
    ] as const;
    for (const [label, kind] of cases) {
      await user.click(within(cards).getByRole("button", { name: label }));
      expect(open).toHaveBeenLastCalledWith(
        expect.objectContaining({
          kind,
          projectId: null,
          ...(kind !== "project" ? { filter: "active" } : {}),
        }),
      );
    }
    expect(screen.getAllByRole("button", { name: /^Actualiser/ })).toHaveLength(1);
    await screen.findByText("Aucun agent enregistré dans ce projet.");
  });

  it("ouvre un événement par sa référence typée et garde les événements inconnus dans le journal", () => {
    const item = (eventType: string, payload: Record<string, unknown>): TimelineEventItem => ({
      summary: "Un titre contenant Mission et Run sans valeur de routage",
      severity: "info",
      envelope: {
        event_type: eventType,
        payload,
        event_id: "event",
        aggregate_id: "aggregate",
        project_id: alpha,
        stream_id: "stream",
        sequence: 1,
        schema_version: 1,
        occurred_at: "",
        recorded_at: "",
        aggregate_revision: 1,
        actor_ref: "daemon",
        correlation_id: alpha,
        causation: { kind: "command", id: alpha },
        command_id: alpha,
        payload_hash: "sha256",
        sensitivity: "project",
      },
    });
    expect(navigationTargetFromEvent(item("RunCreated", { run_id: "run-real" }), 1)).toEqual({
      kind: "run",
      id: "run-real",
      projectId: alpha,
      nonce: 1,
    });
    expect(navigationTargetFromEvent(item("ProviderProfileValidated", {}), 2)).toEqual({
      kind: "model",
      id: "aggregate",
      projectId: alpha,
      nonce: 2,
    });
    expect(navigationTargetFromEvent(item("CustomNotification", {}), 3)).toEqual({
      kind: "event",
      id: "event",
      projectId: alpha,
      nonce: 3,
    });
  });

  it("propose de reprendre la mission et le run réels avec leurs identifiants exacts", async () => {
    const user = userEvent.setup();
    const open = vi.fn();
    const transport = new FixtureTransport({
      queries: {
        ListMissions: {
          request_id: alpha,
          result: {
            items: [
              {
                mission_id: "mission-real",
                project_id: alpha,
                state: "active",
                revision: 3,
                title: "Réconcilier les données",
              },
            ],
          },
        },
        ListRuns: {
          request_id: alpha,
          result: {
            items: [
              { run_id: "finished-run", state: "succeeded" },
              { run_id: "run-real", state: "paused" },
            ],
          },
        },
      },
    });
    render(
      <OverviewResume
        transport={transport}
        projectId={alpha}
        projectName="Alpha"
        enabled
        attempt={0}
        onOpenTarget={open}
      />,
    );
    await user.click(await screen.findByRole("button", { name: /Exécution du workflow/ }));
    expect(open).toHaveBeenLastCalledWith(
      expect.objectContaining({ kind: "run", id: "run-real", projectId: alpha }),
    );
    await user.click(screen.getByRole("button", { name: /Réconcilier les données/ }));
    expect(open).toHaveBeenLastCalledWith(
      expect.objectContaining({ kind: "mission", id: "mission-real", projectId: alpha }),
    );
    expect(transport.queries("ListMissions")[0]?.request.payload).toEqual({
      state: "active",
      page_size: 5,
    });
    expect(screen.queryByText("finished-run")).not.toBeInTheDocument();
  });

  it("ouvre les objectifs du projet avec le filtre actif demandé et permet de consulter les clôturés", async () => {
    const user = userEvent.setup();
    const response = (result: unknown) => ({ request_id: alpha, result });
    const transport = new FixtureTransport({
      queries: {
        ListProjects: response([{ project_id: alpha, name: "Alpha" }]),
        GetDaemonStatus: response({ mode: "ready" }),
        GetOverview: response({}),
        ListAgents: response({ items: [] }),
        ListAlerts: response([]),
        InspectRecovery: response({ items: [] }),
        GetActivitySnapshot: response({ recent_events: [] }),
        ListGoals: response({
          items: [
            {
              goal_id: "active-goal",
              project_id: alpha,
              title: "Objectif à poursuivre",
              state: "active",
            },
            {
              goal_id: "closed-goal",
              project_id: alpha,
              title: "Objectif terminé",
              state: "completed",
            },
          ],
        }),
      },
    });
    render(
      <ProjectContext.Provider value={{ projectId: alpha, setProjectId: vi.fn(), workspace: null }}>
        <NavigationTargetContext.Provider
          value={{ kind: "goal", filter: "active", projectId: null, nonce: 1 }}
        >
          <OverviewSpace transport={transport} onNavigateSpace={vi.fn()} />
        </NavigationTargetContext.Provider>
      </ProjectContext.Provider>,
    );
    const catalog = screen.getByRole("region", { name: "Objectifs du projet" });
    expect(
      await within(catalog).findByRole("button", { name: /Objectif à poursuivre/ }),
    ).toBeVisible();
    expect(
      within(catalog).queryByRole("button", { name: /Objectif terminé/ }),
    ).not.toBeInTheDocument();
    const activeOnly = within(catalog).getByRole("checkbox", {
      name: "Objectifs actifs uniquement",
    });
    expect(activeOnly).toBeChecked();
    await user.click(activeOnly);
    expect(within(catalog).getByRole("button", { name: /Objectif terminé/ })).toBeVisible();
  });
});

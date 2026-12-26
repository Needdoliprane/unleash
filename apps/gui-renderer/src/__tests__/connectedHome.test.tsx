// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { App } from "../App";
import type { EventCursor, EventEnvelope, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "00000000-0000-4000-8000-000000000010";
const STREAM_ID = "00000000-0000-4000-8000-000000000020";
const WATERMARK_ZERO: EventCursor = { stream_id: STREAM_ID, sequence: 0 };

function okQuery(result: unknown, sequence = 0): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    watermark: { stream_id: STREAM_ID, sequence },
    result,
  };
}

function makeEnvelope(sequence: number, eventType: string, detail: string): EventEnvelope {
  return {
    event_id: `00000000-0000-4000-8000-${String(sequence).padStart(12, "0")}`,
    stream_id: STREAM_ID,
    sequence,
    event_type: eventType,
    schema_version: 1,
    occurred_at: "2026-12-01T12:00:00Z",
    recorded_at: "2026-12-01T12:00:00Z",
    project_id: PROJECT_ID,
    aggregate_id: PROJECT_ID,
    aggregate_revision: 1,
    actor_ref: "daemon",
    correlation_id: "00000000-0000-4000-8000-000000000099",
    causation: { kind: "command", id: "00000000-0000-4000-8000-000000000098" },
    command_id: "00000000-0000-4000-8000-000000000098",
    payload_hash: `sha256:${String(sequence).padStart(64, "0")}`,
    payload: { detail },
    sensitivity: "project",
  };
}

afterEach(() => {
  window.history.replaceState({}, "", "/");
});

async function openHomeDiagnostics() {
  const user = userEvent.setup();
  await user.click(screen.getByRole("tab", { name: "Vue d'ensemble" }));
  const trigger = screen.getByText("État du système et activité détaillée");
  expect(trigger.closest("details")).not.toHaveAttribute("open");
  await user.click(trigger);
}

describe("FUN-003 — Accueil et Timeline alimentés par le daemon réel (m0Fixtures isolé en mode démo)", () => {
  it("affiche 0 agents, 0 événements, coût/diff absents et aucune fixture M0 sur un daemon connecté vide", async () => {
    const emptyTransport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          authority_generation: "00000000-0000-4000-8000-000000000aaa",
        }),
        GetOverview: okQuery({
          mode: "ready",
          effective_isolation_mode: "strict",
          projects_count: 0,
          active_goals_count: 0,
          active_missions_count: 0,
          active_runs_count: 0,
          active_slots: 0,
          configured_limit: 5,
          hard_max_limit: 50,
          tasks: [],
          alerts: [],
          guided_setup_drafts: [],
        }),
        ListProjects: okQuery([]),
        ListAlerts: okQuery([]),
        ListMissions: okQuery({ items: [], next_cursor: null }),
        ListAgents: okQuery({ items: [], next_cursor: null }),
        GetActivitySnapshot: okQuery({
          stream_id: STREAM_ID,
          sequence: 0,
          active_runs: 0,
          active_terminals: 0,
          unknown_outcome_actions: 0,
          recent_events: [],
        }),
        SearchEvents: okQuery({ items: [], next_cursor: null }),
        ListReports: okQuery({ items: [], next_cursor: null }),
        ListProcesses: okQuery({ items: [], next_cursor: null }),
      },
      stream: { cursor: WATERMARK_ZERO },
    });

    const { container } = render(<App transport={emptyTransport} />);

    await within(screen.getByRole("banner")).findByText("Connexion locale · connecté");
    expect(emptyTransport.queries("ListProcesses")).toHaveLength(0);
    await openHomeDiagnostics();
    expect(await screen.findByText(/Aucun projet ni mission active/i)).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByTestId("connected-home-summary")).toHaveTextContent(
        /Pool global : 0\/5 \(max 50\)/i,
      );
    });

    expect(screen.queryByTestId("demo-mode-banner")).not.toBeInTheDocument();
    expect(screen.getByText(/Arbre hiérarchique des agents \(0 logiques\)/)).toBeInTheDocument();
    expect(screen.getByTestId("agents-empty-state")).toHaveTextContent(
      /Aucun agent logique enregistré pour le moment/i,
    );
    expect(screen.getByText(/Timeline des événements \(0\)/)).toBeInTheDocument();
    expect(screen.getByTestId("timeline-empty")).toHaveTextContent(
      /Aucun événement enregistré pour le moment/i,
    );
    expect(screen.getByTestId("connected-home-summary")).toHaveTextContent(/Coût inconnu/i);
    expect(screen.getByTestId("diff-empty-state")).toBeInTheDocument();
    expect(screen.getByTestId("report-empty-state")).toBeInTheDocument();
    expect(screen.getByTestId("terminal-empty-state")).toBeInTheDocument();

    // Zéro fuite de fixtures M0
    const bodyText = container.textContent;
    expect(bodyText).not.toContain("Qualification M0");
    expect(bodyText).not.toContain("0.61");
    expect(bodyText).not.toContain("1.40");
    expect(bodyText).not.toContain("Leader-01");
    expect(bodyText).not.toContain("IntegrationBlocked");
    expect(bodyText).not.toMatch(/1[\s\u202f]?000 logiques/);
    expect(bodyText).not.toMatch(/100[\s\u202f]?000 total/);
    expect(bodyText).not.toMatch(/10[\s\u202f]?000 lignes/);
  });

  it("rend les projections exactes du daemon (3 événements, agents, coût, diff) et bascule honnêtement sur déconnexion", async () => {
    const events = [
      makeEnvelope(11, "MissionCreated", "Mission Atlas initialisée"),
      makeEnvelope(12, "AgentCreated", "Agent orchestrateur créé"),
      makeEnvelope(13, "WorkspaceDiffObserved", "Modifications sur src/lib.rs"),
    ];

    const populatedTransport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery(
          { mode: "ready", authority_generation: "00000000-0000-4000-8000-000000000bbb" },
          13,
        ),
        GetOverview: okQuery(
          {
            mode: "ready",
            effective_isolation_mode: "strict",
            projects_count: 1,
            active_goals_count: 1,
            active_missions_count: 1,
            active_runs_count: 1,
            active_slots: 2,
            configured_limit: 5,
            hard_max_limit: 50,
            tasks: [{ task_id: "task-real-1", title: "Vérifier contrat IPC", state: "running" }],
            alerts: [],
            guided_setup_drafts: [],
            cost: {
              estimated_usd: "2.35",
              committed_usd: "1.10",
              confirmed_usd: "0.95",
              has_unknown_usage: false,
            },
          },
          13,
        ),
        ListProjects: okQuery(
          [
            {
              project_id: PROJECT_ID,
              name: "Atlas",
              revision: 3,
              repositories: [{ repo_id: "repo-atlas" }],
            },
          ],
          13,
        ),
        ListAlerts: okQuery([], 13),
        ListMissions: okQuery(
          {
            items: [
              {
                mission_id: "00000000-0000-4000-8000-000000000501",
                project_id: PROJECT_ID,
                title: "Mission Atlas Réelle",
                owner_kind: "human",
                owner_ref: "louis",
                completion_policy: "human",
                state: "active",
                revision: 2,
              },
            ],
            next_cursor: null,
          },
          13,
        ),
        ListAgents: okQuery(
          {
            items: [
              {
                agent_id: "agent-lead",
                level: "n_plus2",
                organization_parent_id: null,
                project_id: PROJECT_ID,
                state: "active",
                revision: 1,
              },
              {
                agent_id: "agent-manager",
                level: "n_plus1",
                organization_parent_id: "agent-lead",
                project_id: PROJECT_ID,
                state: "eligible",
                revision: 1,
              },
              {
                agent_id: "agent-worker",
                level: "n",
                organization_parent_id: "agent-manager",
                project_id: PROJECT_ID,
                state: "dormant",
                revision: 1,
              },
            ],
            next_cursor: null,
          },
          13,
        ),
        GetActivitySnapshot: okQuery(
          {
            stream_id: STREAM_ID,
            sequence: 13,
            active_runs: 1,
            active_terminals: 1,
            unknown_outcome_actions: 0,
            recent_events: events,
          },
          13,
        ),
        SearchEvents: okQuery({ items: events, next_cursor: null }, 13),
        GetWorkspaceDiff: okQuery(
          {
            base_ref: "HEAD~1",
            target_ref: "HEAD",
            entries: [
              {
                path: "src/lib.rs",
                change_kind: "modified",
                hunks: ["-old_line();", "+new_line();", " unchanged();"],
              },
            ],
            lines: ["-old_line();", "+new_line();", " unchanged();"],
            truncated: false,
          },
          13,
        ),
        ListReports: okQuery(
          {
            items: [
              {
                report_id: "rep-atlas-1",
                title: "Rapport Vérification Atlas",
                scope: "project",
                status: "complete",
                format: "markdown",
                revision: 1,
              },
            ],
            next_cursor: null,
          },
          13,
        ),
        GetReportSnapshot: okQuery(
          {
            report_id: "rep-atlas-1",
            scope: "project",
            title: "Rapport Vérification Atlas",
            status: "complete",
            rows: [{ key: "unit_tests", verdict: "ObservedSuccess", evidence_ref: "EV-99" }],
            missing_sources: [],
          },
          13,
        ),
        ListProcesses: okQuery(
          {
            items: [
              {
                terminal_id: "00000000-0000-4000-8000-000000000601",
                process_run_uuid: "00000000-0000-4000-8000-000000000602",
                worktree: ".claude/worktrees/atlas",
                lease_id: "lease-atlas-1",
                fence: 3,
                state: "running",
              },
            ],
            next_cursor: null,
          },
          13,
        ),
      },
      stream: { cursor: { stream_id: STREAM_ID, sequence: 13 } },
    });

    const { unmount } = render(<App transport={populatedTransport} />);

    await within(screen.getByRole("banner")).findByText("Connexion locale · connecté");
    await openHomeDiagnostics();
    expect(
      await screen.findByRole("heading", { name: "Mission Atlas Réelle" }),
    ).toBeInTheDocument();
    expect(screen.getByTestId("connected-home-summary")).toHaveTextContent(
      /Coût : est\. 2\.35 \/ eng\. 1\.10 \/ conf\. 0\.95/i,
    );
    expect(screen.getByText(/Arbre hiérarchique des agents \(3 logiques\)/)).toBeInTheDocument();
    expect(
      within(await screen.findByTestId("agent-row-agent-lead")).getByText("N+2"),
    ).toBeInTheDocument();
    expect(
      within(screen.getByTestId("agent-row-agent-manager")).getByText("N+1"),
    ).toBeInTheDocument();
    expect(within(screen.getByTestId("agent-row-agent-worker")).getByText("N")).toBeInTheDocument();

    expect(await screen.findByText(/Timeline des événements \(3\)/)).toBeInTheDocument();
    expect(screen.getByTestId("event-row-11")).toHaveTextContent(/Mission Atlas initialisée/);
    expect(screen.getByTestId("event-row-12")).toHaveTextContent(/Agent orchestrateur créé/);
    expect(screen.getByTestId("event-row-13")).toHaveTextContent(/Modifications sur src\/lib\.rs/);

    expect(await screen.findByText(/src\/lib\.rs \(HEAD~1 → HEAD\)/)).toBeInTheDocument();
    expect(await screen.findByTestId("markdown-ast-report")).toHaveTextContent(
      /Rapport Vérification Atlas/,
    );
    expect(screen.getByTestId("xterm-container")).toBeInTheDocument();

    // Réception live d'un événement #14 puis perte de flux
    act(() => {
      populatedTransport.pushNotification({
        kind: "events",
        events: [makeEnvelope(14, "WorkflowRunCompleted", "Run Atlas terminé")],
        cursor: { stream_id: STREAM_ID, sequence: 14 },
      });
    });
    expect(await screen.findByTestId("event-row-14")).toHaveTextContent(/Run Atlas terminé/);

    act(() => {
      populatedTransport.pushNotification({ kind: "disconnected", reason: "socket_closed" });
    });
    expect(await screen.findByText(/Flux interrompu : socket_closed/i)).toBeInTheDocument();
    unmount();

    // Daemon complètement déconnecté => états honnêtes sans aucune donnée M0
    const brokenTransport = new FixtureTransport({});
    render(<App transport={brokenTransport} />);
    const banner = within(screen.getByRole("banner"));
    expect(await banner.findByText("Connexion locale · déconnecté")).toBeInTheDocument();
    expect(screen.getByTestId("connected-home-summary")).toHaveTextContent(
      /Service Unleash déconnecté/i,
    );
    expect(screen.getByTestId("connected-home-summary")).toBeVisible();
    await openHomeDiagnostics();
    expect(await screen.findByTestId("timeline-disconnected")).toHaveTextContent(
      /Journal indisponible : service local déconnecté/i,
    );
    expect(screen.queryByText(/Qualification M0/)).not.toBeInTheDocument();
  });

  it("présente les événements lisiblement dans Activité et garde leur provenance dans l’inspecteur", async () => {
    const event = makeEnvelope(11, "RunCreated", "Exécution Atlas préparée");
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready" }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas" }]),
        GetActivitySnapshot: okQuery({ recent_events: [event] }, 11),
        SearchEvents: okQuery({ items: [event] }, 11),
        ListProcesses: okQuery({ items: [] }, 11),
        ListAgents: okQuery({ items: [] }, 11),
        InspectRecovery: okQuery({ items: [] }, 11),
      },
      stream: { cursor: { stream_id: STREAM_ID, sequence: 11 } },
    });
    const user = userEvent.setup();
    render(<App transport={transport} />);

    await user.click(screen.getByRole("tab", { name: "Activité et terminaux" }));
    const journal = await screen.findByRole("region", { name: "Journal du projet" });
    const entry = await within(journal).findByRole("button", { name: /Exécution préparée/ });
    expect(entry).not.toHaveTextContent("RunCreated");
    await user.click(entry);
    await user.click(screen.getByText("Inspecter la sélection", { selector: "summary" }));
    expect(await screen.findByText("Type : Exécution préparée")).toBeVisible();
    expect(screen.getByText("Sensibilité : Projet")).toBeVisible();
    expect(screen.getByText("Séquence : 11")).toBeVisible();
  });

  it("lit le diff et les terminaux dans le worktree sélectionné depuis le bandeau", async () => {
    const workspaceId = "00000000-0000-4000-8000-000000000022";
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready" }),
        GetOverview: okQuery({ mode: "ready", projects_count: 1 }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas" }]),
        ListWorkspaces: okQuery({
          items: [
            {
              workspace_id: workspaceId,
              project_id: PROJECT_ID,
              root_path: "/fixture/transit",
              repo_id: "repo-transit",
              worktree_id: "worktree-transit",
            },
          ],
        }),
        ListAgents: okQuery([]),
        ListMissions: okQuery([]),
        ListGoals: okQuery([]),
        ListReports: okQuery([]),
        ListProcesses: okQuery([]),
        GetWorkspaceDiff: okQuery({
          base_ref: "HEAD",
          target_ref: "worktree",
          entries: [],
          lines: [],
        }),
        GetActivitySnapshot: okQuery({ recent_events: [] }),
        SearchEvents: okQuery({ items: [] }),
      },
      stream: { cursor: WATERMARK_ZERO },
    });
    const user = userEvent.setup();
    render(<App transport={transport} />);
    const context = within(screen.getByRole("banner")).getByRole("combobox", {
      name: "Projet actif",
    });
    await waitFor(() => {
      expect(context).toHaveValue("Atlas");
    });
    await openHomeDiagnostics();
    const spaces = within(screen.getByRole("banner")).getByRole("combobox", {
      name: "Espace de travail",
    });
    await user.clear(spaces);
    await user.type(spaces, "transit");
    await user.click(await screen.findByRole("option", { name: /transit/i }));

    await waitFor(() => {
      expect(transport.queries("GetWorkspaceDiff").at(-1)?.request).toEqual({
        project_id: PROJECT_ID,
        payload: { repo_id: "repo-transit", worktree_id: "worktree-transit" },
      });
      expect(transport.queries("ListProcesses").at(-1)?.request).toEqual({
        project_id: PROJECT_ID,
        payload: { worktree_id: "worktree-transit" },
      });
    });
    expect(
      screen.getByText("État du système et activité détaillée").closest("details"),
    ).toHaveAttribute("open");
  });

  it("isole m0Fixtures derrière un mode démo explicite (prop demoMode ou ?demo=1) avec bandeau visible", async () => {
    const { unmount } = render(
      <App demoMode agentCount={12} eventTotalCount={50} diffLineCount={40} />,
    );
    expect(screen.getByTestId("demo-mode-banner")).toHaveTextContent(
      /Mode démo — données synthétiques/i,
    );
    await openHomeDiagnostics();
    expect(await screen.findByText(/Qualification M0/)).toBeVisible();
    expect(screen.getByText(/Arbre hiérarchique des agents \(12 logiques\)/)).toBeInTheDocument();
    unmount();

    window.history.replaceState({}, "", "/?demo=1");
    render(<App agentCount={12} eventTotalCount={50} diffLineCount={40} />);
    expect(screen.getByTestId("demo-mode-banner")).toHaveTextContent(
      /Mode démo — données synthétiques/i,
    );
    await openHomeDiagnostics();
    expect(await screen.findByText(/Qualification M0/)).toBeVisible();
  });
});

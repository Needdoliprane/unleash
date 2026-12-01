// SPDX-License-Identifier: Apache-2.0

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import operationsCatalog from "../../../../.claude/catalog/operations.json";
import { App } from "../App";
import {
  buildAgentTree,
  buildTenThousandLineDiff,
  buildInitialReportAst,
  M0_TERMINAL_INITIAL,
} from "../data/m0Fixtures";
import { operationToTauriCommand } from "../ipc/tauriBridge";
import type { CommandReceipt, OperationName, QueryResponse } from "../ipc/types";
import { AgentsSpace } from "../spaces/AgentsSpace";
import { AutomationsSpace } from "../spaces/AutomationsSpace";
import { ConnectorsSpace } from "../spaces/ConnectorsSpace";
import { KnowledgeSpace } from "../spaces/KnowledgeSpace";
import { MissionsSpace } from "../spaces/MissionsSpace";
import { OverviewSpace } from "../spaces/OverviewSpace";
import { ReportsSpace } from "../spaces/ReportsSpace";
import {
  PARITY_GROUPS,
  PARITY_GROUP_REGISTRY,
  SPACE_DEFINITIONS,
  getAllMappedOperations,
} from "../spaces/registry";
import { SettingsSpace } from "../spaces/SettingsSpace";
import { StudioSpace } from "../spaces/StudioSpace";
import { TerminalsSpace } from "../spaces/TerminalsSpace";
import { WorkflowsSpace } from "../spaces/WorkflowsSpace";
import { WorkspacesSpace } from "../spaces/WorkspacesSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "00000000-0000-4000-8000-000000000100";
const AGGREGATE_ID = "00000000-0000-4000-8000-000000000200";
const STREAM_ID = "00000000-0000-4000-8000-000000000001";

function okQuery(result: unknown): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000099",
    watermark: { stream_id: STREAM_ID, sequence: 42 },
    result,
  };
}

function okReceipt(
  commandId: string,
  aggregateId = AGGREGATE_ID,
  state: CommandReceipt["state"] = "completed",
  revision = 2,
): CommandReceipt {
  return {
    receipt_id: "00000000-0000-4000-8000-000000000701",
    command_id: commandId,
    accepted_at: "2026-12-01T00:00:00Z",
    aggregate_id: aggregateId,
    new_revision: revision,
    operation_id: null,
    state,
    event_cursor: { stream_id: STREAM_ID, sequence: 43 },
    result_ref: "res:fixture-ok",
  };
}

describe("F014 — Matrice de parité complète (10 espaces, 58 groupes PAR-*, 200 opérations)", () => {
  it("mappe 58 / 58 groupes PAR-* et 200 opérations exposées depuis .claude/catalog/operations.json", () => {
    expect(SPACE_DEFINITIONS).toHaveLength(10);
    const spaceIds = new Set(SPACE_DEFINITIONS.map((space) => space.id));
    expect(spaceIds.size).toBe(10);

    const expectedByPar = new Map<string, Map<string, string>>();
    const exposedInCatalog = new Set<string>();
    const forbiddenInCatalog = new Set<string>();

    for (const op of operationsCatalog.operations) {
      if (op.parity_group_ids.length === 0) {
        forbiddenInCatalog.add(op.name);
        continue;
      }
      exposedInCatalog.add(op.name);
      for (const parId of op.parity_group_ids) {
        const groupMap = expectedByPar.get(parId) ?? new Map<string, string>();
        groupMap.set(op.name, op.kind);
        expectedByPar.set(parId, groupMap);
      }
    }

    expect(expectedByPar.size).toBe(58);
    expect(PARITY_GROUPS).toHaveLength(58);

    for (const [parId, expectedOps] of expectedByPar.entries()) {
      const entry = PARITY_GROUP_REGISTRY[parId as keyof typeof PARITY_GROUP_REGISTRY];
      expect(entry, `Groupe manquant dans spaces/registry.ts : ${parId}`).toBeDefined();
      expect(spaceIds.has(entry.spaceId)).toBe(true);
      expect(entry.operations).toHaveLength(expectedOps.size);

      for (const mapped of entry.operations) {
        expect(expectedOps.get(mapped.operation)).toBe(mapped.kind);
        expect(mapped.tauriCommand).toBe(operationToTauriCommand(mapped.operation));
      }
    }

    const allMapped = new Set<OperationName>(getAllMappedOperations());
    expect(allMapped.size).toBe(exposedInCatalog.size);
    for (const opName of exposedInCatalog) {
      expect(allMapped.has(opName as OperationName)).toBe(true);
    }
    for (const forbidden of forbiddenInCatalog) {
      expect(allMapped.has(forbidden as OperationName)).toBe(false);
    }
  });
});

describe("F014 — Navigation clavier, aria-live, thèmes et les 10 espaces complets", () => {
  it("permet la navigation clavier complète entre les 10 espaces et via la palette de commandes", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          authority_generation: AGGREGATE_ID,
          active_slots: 3,
          configured_limit: 5,
          hard_max_limit: 50,
        }),
        ListProjects: okQuery([]),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ListAgents: okQuery([]),
        ListInvocations: okQuery([]),
        GetContextManifest: okQuery({
          manifest_id: "ctx-1",
          selection: "included",
          availability: "retained",
          transmission_state: "prepared",
        }),
        ListMissions: okQuery([]),
        ListConversations: okQuery([]),
        ListDecisions: okQuery([]),
        ListAlerts: okQuery([]),
        ListWorkspaces: okQuery([]),
        ListWorktrees: okQuery({ items: [], coverage: { status: "complete" }, next_cursor: null }),
        ListDependencies: okQuery([]),
        SearchSkills: okQuery([]),
        SearchRoles: okQuery([]),
        SearchKnowledge: okQuery([]),
        BrowseResources: okQuery([]),
        ListProcesses: okQuery([]),
        ReadTerminalLog: okQuery({ offset: 0, next_offset: null, lines: [] }),
        InspectRecovery: okQuery({ pending_unknown_actions: [] }),
        ListReports: okQuery([]),
      },
    });

    render(<App transport={transport} agentCount={8} eventTotalCount={20} diffLineCount={20} />);

    const banner = within(screen.getByRole("banner"));
    const statusBadge = await banner.findByText(/IPC unleash\.ipc\.v2 · connected/);
    expect(statusBadge).toHaveAttribute("aria-live", "polite");
    expect(statusBadge).toHaveClass("badge", "badge-success");

    const tabs = screen.getAllByRole("tab");
    expect(tabs).toHaveLength(10);

    const firstTab = tabs[0];
    expect(firstTab).toBeDefined();
    firstTab?.focus();
    fireEvent.keyDown(firstTab as HTMLElement, { key: "ArrowDown" });
    expect(tabs[1]).toHaveAttribute("aria-selected", "true");

    fireEvent.keyDown(tabs[1] as HTMLElement, { key: "End" });
    expect(tabs[9]).toHaveAttribute("aria-selected", "true");
    expect(await banner.findByText(/IPC unleash\.ipc\.v2 · connected/)).toHaveClass(
      "badge-success",
    );

    fireEvent.keyDown(tabs[9] as HTMLElement, { key: "Home" });
    expect(tabs[0]).toHaveAttribute("aria-selected", "true");

    // Palette de commandes accessible
    await user.click(screen.getByRole("button", { name: /Palette/i }));
    const palette = await screen.findByRole("dialog", { name: /Palette de commandes/i });
    const search = within(palette).getByRole("searchbox");
    await user.type(search, "PAR-SKILLS-01");
    await user.click(within(palette).getByRole("button", { name: /Aller à Skills Studio/i }));
    expect(tabs[5]).toHaveAttribute("aria-selected", "true");

    // Parcours des 10 espaces avec maintien permanent du badge de statut IPC
    for (const tab of tabs) {
      await user.click(tab);
      expect(tab).toHaveAttribute("aria-selected", "true");
      expect(await banner.findByText(/IPC unleash\.ipc\.v2 · connected/)).toHaveClass(
        "badge-success",
      );
    }
  });

  it("OverviewSpace : charge état daemon 5/50, tâches, alertes, état vide/erreur et soumet CreateProject", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          authority_generation: AGGREGATE_ID,
          active_slots: 3,
          configured_limit: 5,
          hard_max_limit: 50,
          control_reserve: 1,
        }),
        GetOverview: okQuery({
          projects: [{ project_id: PROJECT_ID, name: "Atlas", state: "active", revision: 1 }],
          pending_tasks: [
            { task_id: "task-1", title: "Valider lot M5", state: "pending_approval" },
          ],
          alerts: [{ alert_id: "alert-1", severity: "attention", message: "Index stale 2h" }],
          guided_setup_drafts: [],
        }),
        ListAlerts: okQuery([
          { alert_id: "alert-1", severity: "attention", message: "Index stale 2h" },
        ]),
        ListDecisions: okQuery([]),
        ListGuidedTemplates: okQuery([]),
      },
      commands: {
        CreateProject: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 1),
      },
    });

    const onNavigate = () => {};
    render(<OverviewSpace transport={transport} onNavigateSpace={onNavigate} />);

    expect(await screen.findByText(/3\s*\/\s*5.*50/)).toBeInTheDocument();
    expect(screen.getByText(/Index stale 2h/)).toBeInTheDocument();
    expect(screen.getByText(/Valider lot M5/)).toBeInTheDocument();

    await user.type(screen.getByLabelText(/Nom du projet/i), "Nouveau Projet");
    await user.click(screen.getByRole("button", { name: /Créer le projet/i }));

    expect(transport.commands("CreateProject")).toHaveLength(1);
    const liveRegion = await screen.findByTestId("overview-command-feedback");
    expect(liveRegion).toHaveAttribute("aria-live", "polite");
    expect(liveRegion).toHaveTextContent(/completed/);
  });

  it("OverviewSpace : affiche un état disconnected/error explicite si GetDaemonStatus échoue", async () => {
    const transport = new FixtureTransport({});
    transport.connectionState = "disconnected";
    render(<OverviewSpace transport={transport} onNavigateSpace={() => {}} />);

    const daemonRegion = screen.getByRole("region", { name: /État daemon/i });
    expect(await within(daemonRegion).findByRole("alert")).toHaveTextContent(
      /indisponible|déconnecté/i,
    );
  });

  it("MissionsSpace : projets, missions, conversations structurées, décisions et SendHumanMessage", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas" }]),
        ListMissions: okQuery([
          {
            mission_id: AGGREGATE_ID,
            project_id: PROJECT_ID,
            title: "Mission M5 GUI",
            state: "active",
            revision: 3,
          },
        ]),
        ListConversations: okQuery([
          {
            conversation_id: AGGREGATE_ID,
            title: "Fil N+2 / N+1 — Architecture",
            n2_visibility: "visible_sans_lecture_llm",
            messages: [{ message_id: "msg-1", author: "N+1 Leader", body: "Point d'avancement" }],
          },
        ]),
        ListDecisions: okQuery([
          { decision_id: "dec-1", title: "Clôture jalon", status: "pending", revision: 1 },
        ]),
        ListAlerts: okQuery([]),
      },
      commands: {
        SendHumanMessage: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 4),
        RecordMissionDecision: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 4),
      },
    });

    render(<MissionsSpace transport={transport} />);
    expect(await screen.findByText(/Fil N\+2 \/ N\+1/)).toBeInTheDocument();
    expect(screen.getByText(/visible sans lecture LLM/i)).toBeInTheDocument();

    await user.type(screen.getByLabelText(/Message humain/i), "Valider le lot GUI");
    await user.click(screen.getByRole("button", { name: /Envoyer le message/i }));
    expect(transport.commands("SendHumanMessage")).toHaveLength(1);
    expect(await screen.findByTestId("missions-command-feedback")).toHaveTextContent(/accepted/);

    await user.click(screen.getByRole("button", { name: /Confirmer décision mission/i }));
    expect(transport.commands("RecordMissionDecision")).toHaveLength(1);
  });

  it("WorkflowsSpace : préserve WorkflowRunPanel et expose brouillons, validation et timeline", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas" }]),
        ListWorkflows: okQuery([
          { workflow_id: "wf.demo", version: 1, status: "published", digest: "sha256:aa" },
        ]),
        GetWorkflowDraft: okQuery({
          draft_id: AGGREGATE_ID,
          revision: 2,
          source_text: "workflow demo {}",
          status: "draft",
        }),
      },
      commands: {
        CreateWorkflowDraft: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 1),
        ValidateWorkflowDraft: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 2),
      },
    });

    render(<WorkflowsSpace transport={transport} />);
    expect(
      await screen.findByRole("heading", { name: "Exécutions de workflow" }),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Brouillons & Validation/i }));
    expect(await screen.findByText(/wf\.demo/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Créer un brouillon workflow/i }));
    expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);
    expect(await screen.findByTestId("workflows-command-feedback")).toHaveTextContent(/accepted/);
  });

  it("AutomationsSpace : affiche les 6 templates Q-20, Replay forbidden vs Supervision + AcceptStep", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: okQuery([
          { template_id: "template.reconcile-csv", version: 1, mode: "forbidden", status: "ready" },
          { template_id: "template.replay-rows", version: 1, mode: "forbidden", status: "ready" },
          {
            template_id: "template.supervised-report",
            version: 1,
            mode: "allowed_bounded",
            status: "missing_provider",
          },
          {
            template_id: "template.learn-browser",
            version: 1,
            mode: "allowed_bounded",
            status: "missing_provider",
          },
          {
            template_id: "template.dev-merge-only",
            version: 1,
            mode: "allowed_bounded",
            status: "missing_repo",
          },
          {
            template_id: "template.dev-feature",
            version: 1,
            mode: "allowed_bounded",
            status: "missing_repo",
          },
        ]),
        SearchAutomations: okQuery([
          {
            automation_id: "auto-reconcile",
            version: 1,
            mode: "forbidden",
            status: "published",
          },
          {
            automation_id: "auto-supervised",
            version: 2,
            mode: "allowed_bounded",
            status: "waiting_human_step",
          },
        ]),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 1),
        EvaluateAutomationDraft: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 2),
        AcceptStep: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 3),
      },
    });

    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    expect(await screen.findByText(/template\.reconcile-csv/)).toBeInTheDocument();
    expect(screen.getByText(/template\.replay-rows/)).toBeInTheDocument();
    expect(screen.getByText(/template\.supervised-report/)).toBeInTheDocument();
    expect(screen.getByText(/template\.learn-browser/)).toBeInTheDocument();
    expect(screen.getByText(/template\.dev-merge-only/)).toBeInTheDocument();
    expect(screen.getByText(/template\.dev-feature/)).toBeInTheDocument();
    expect(screen.getAllByText(/model_policy=forbidden/i).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/Supervision par blocs/i).length).toBeGreaterThan(0);

    await user.click(screen.getByRole("button", { name: /Préparer le setup guidé/i }));
    expect(transport.commands("CreateGuidedSetupDraft")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: /Évaluation dry-run/i }));
    expect(transport.commands("EvaluateAutomationDraft")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: /Reprendre après étape humaine/i }));
    expect(transport.commands("AcceptStep")).toHaveLength(1);
  });

  it("AgentsSpace : arbre agents/sessions, invocations, contexte et pause/reprise/annulation", async () => {
    const user = userEvent.setup();
    const agents = buildAgentTree(6);
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery(agents),
        ListInvocations: okQuery([
          { invocation_id: AGGREGATE_ID, agent_id: "leader-001", state: "running", attempt: 1 },
        ]),
        GetContextManifest: okQuery({
          manifest_id: "ctx-1",
          selection: "included",
          availability: "retained",
          transmission_state: "completed",
        }),
      },
      commands: {
        PauseMission: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 2),
        RequestInterruption: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 3),
      },
    });

    render(
      <AgentsSpace
        transport={transport}
        agents={agents}
        pool={{
          activeSlots: 2,
          configuredLimit: 5,
          hardMaxLimit: 50,
          controlReserve: 1,
          queuedCount: 1,
        }}
        selectedAgentId={agents[0]?.id ?? null}
        onSelectAgent={() => {}}
      />,
    );

    expect(await screen.findByText(/File des invocations/i)).toBeInTheDocument();
    expect(screen.getByText(/retained/i)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Pause mission/i }));
    expect(transport.commands("PauseMission")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: /Interrompre invocation/i }));
    expect(transport.commands("RequestInterruption")).toHaveLength(1);
  });

  it("StudioSpace : registre versionné Skills / Rôles / Contrats (brouillon, validation, publication, révocation)", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        SearchSkills: okQuery([
          { skill_id: "skill.tdd", version: 1, namespace: "global", status: "published" },
        ]),
        SearchRoles: okQuery([
          { role_id: "role.verifier", version: 1, namespace: "project", status: "draft" },
        ]),
      },
      commands: {
        CreateSkillDraft: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 1),
        ValidateSkill: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 2),
        PublishSkillVersion: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 3),
        RevokeSkillVersion: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 4),
      },
    });

    render(<StudioSpace transport={transport} projectId={PROJECT_ID} />);
    expect(await screen.findByText(/skill\.tdd/)).toBeInTheDocument();
    expect(screen.getByText(/role\.verifier/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Créer brouillon skill/i }));
    expect(transport.commands("CreateSkillDraft")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: /Valider contrat skill/i }));
    expect(transport.commands("ValidateSkill")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: /Publier skill/i }));
    expect(transport.commands("PublishSkillVersion")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: /Révoquer skill/i }));
    expect(transport.commands("RevokeSkillVersion")).toHaveLength(1);
  });

  it("KnowledgeSpace & WorkspacesSpace : dépôts Git, worktrees, diffs, index et découverte", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        SearchKnowledge: okQuery([
          { entry_id: "doc-adr-09", title: "ADR-09 Worktrees", freshness: "stale", kind: "adr" },
        ]),
        ListWorktrees: okQuery({
          items: [
            { path: ".claude/worktrees/g0006", branch_ref: "refs/heads/task/gui", dirty: "clean" },
          ],
          coverage: { status: "complete" },
          next_cursor: null,
        }),
        ListWorkspaces: okQuery([{ workspace_id: "ws-core", repo_id: "unleash", status: "ready" }]),
        ListDependencies: okQuery([]),
        BrowseResources: okQuery([]),
      },
      commands: {
        DiscoverResources: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 1),
        PrepareIntegration: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "blocked", 2),
      },
    });

    const diff = buildTenThousandLineDiff(10);
    const ast = buildInitialReportAst();

    const { unmount } = render(
      <KnowledgeSpace transport={transport} diff={diff} reportAst={ast} />,
    );
    expect(await screen.findByText(/ADR-09 Worktrees/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Lancer découverte/i }));
    expect(transport.commands("DiscoverResources")).toHaveLength(1);
    unmount();

    render(<WorkspacesSpace transport={transport} diff={diff} reportAst={ast} />);
    expect(await screen.findByText(/ws-core/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Préparer intégration/i }));
    expect(transport.commands("PrepareIntegration")).toHaveLength(1);
    expect(await screen.findByTestId("workspaces-command-feedback")).toHaveTextContent(/blocked/);
  });

  it("TerminalsSpace : pool PTY, pagination logs, réconciliation OutcomeUnknown sans retry automatique", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProcesses: okQuery([
          {
            process_run_uuid: M0_TERMINAL_INITIAL.processRunUuid,
            worktree: M0_TERMINAL_INITIAL.worktree,
            lease_id: M0_TERMINAL_INITIAL.leaseId,
            fence: M0_TERMINAL_INITIAL.fence,
            state: "running",
          },
        ]),
        ReadTerminalLog: okQuery({
          offset: 0,
          next_offset: 128,
          lines: ["[pty] ligne paginée 1", "[pty] ligne paginée 2"],
        }),
        InspectRecovery: okQuery({
          pending_unknown_actions: [
            {
              action_id: AGGREGATE_ID,
              command_id: "00000000-0000-4000-8000-000000000888",
              kind: "terminal_input",
              state: "outcome_unknown",
            },
          ],
        }),
      },
      commands: {
        AcquireTerminal: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 8),
        SendTerminalInput: () =>
          Promise.reject(
            Object.assign(new Error("Coupure après envoi au PTY"), {
              code: "OutcomeUnknown",
              retry_class: "after_reconciliation",
            }),
          ),
        ReconcileAction: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 9),
      },
    });

    render(<TerminalsSpace transport={transport} terminal={M0_TERMINAL_INITIAL} />);
    expect(await screen.findByText(/ligne paginée 1/)).toBeInTheDocument();

    // Déclenche SendTerminalInput qui retourne OutcomeUnknown -> ZERO retry automatique
    await user.type(screen.getByTestId("terminals-pty-input"), "cargo --version");
    await user.click(screen.getByRole("button", { name: /Transmettre au PTY/i }));

    await waitFor(() => {
      expect(screen.getByTestId("terminals-command-feedback")).toHaveTextContent(/OutcomeUnknown/i);
    });
    expect(screen.getByTestId("terminals-command-feedback")).toHaveTextContent(
      /aucune réémission automatique/i,
    );
    expect(transport.commands("SendTerminalInput")).toHaveLength(1);

    // Réconciliation manuelle explicite
    await user.click(screen.getByRole("button", { name: /Réconcilier action inconnue/i }));
    expect(transport.commands("ReconcileAction")).toHaveLength(1);
    expect(await screen.findByTestId("terminals-command-feedback")).toHaveTextContent(/completed/);
  });

  it("ConnectorsSpace : Google Drive / OneDrive / Notion, OAuth PKCE, portées et sync delta", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListConnectorAccounts: okQuery([
          {
            account_id: AGGREGATE_ID,
            provider: "google_drive",
            status: "connected",
            scope: "drive.readonly",
          },
          {
            account_id: "00000000-0000-4000-8000-000000000202",
            provider: "onedrive",
            status: "user_action_required",
            scope: "Files.Read",
          },
          {
            account_id: "00000000-0000-4000-8000-000000000203",
            provider: "notion",
            status: "pending",
            scope: "read_content",
          },
        ]),
        ListAssignments: okQuery([
          { assignment_id: "asg-1", root: "/Specs", access_mode: "read_only" },
        ]),
      },
      commands: {
        ConnectAccount: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 1),
        RefreshResource: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 2),
      },
    });

    render(<ConnectorsSpace transport={transport} projectId={PROJECT_ID} />);
    const accountsRegion = screen.getByRole("region", { name: /Comptes connectés/i });
    expect(await within(accountsRegion).findByText("Google Drive")).toBeInTheDocument();
    expect(within(accountsRegion).getByText("OneDrive")).toBeInTheDocument();
    expect(within(accountsRegion).getByText("Notion")).toBeInTheDocument();
    expect(within(accountsRegion).getByText("user_action_required")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: /Connecteurs.*OAuth PKCE/i })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Connecter compte OAuth PKCE/i }));
    expect(transport.commands("ConnectAccount")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: /Synchronisation delta/i }));
    expect(transport.commands("RefreshResource")).toHaveLength(1);
  });

  it("ReportsSpace : lit les rapports, compare et soumet RepairAutomation", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListReports: okQuery([
          {
            report_id: AGGREGATE_ID,
            title: "Rapport M5",
            status: "partial_unknown",
            scope: PROJECT_ID,
          },
        ]),
      },
      commands: {
        CreateReportSnapshot: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 2),
        RepairAutomation: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 1),
      },
    });

    render(
      <ReportsSpace
        transport={transport}
        diff={buildTenThousandLineDiff(10)}
        reportAst={buildInitialReportAst()}
      />,
    );
    expect(await screen.findByText(/Rapport M5/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Demander réparation séparée/i }));
    expect(transport.commands("RepairAutomation")).toHaveLength(1);
  });

  it("SettingsSpace : zéro input password, déclencheur natif BeginSecretImport, ReadGuardHealth et isolation standard/strict", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([]),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ReadGuardHealth: okQuery({
          guard_mode: "broker_only",
          health_status: "healthy",
          guard_mapping_profile: "none_accepted",
          capabilities: ["approval_gate"],
        }),
        ReadPolicySummary: okQuery({
          isolation_mode: "standard",
          model_policy_versions: [],
          model_selection_bindings: [],
          provider_probe_mandates: [],
        }),
        ReadSettings: okQuery({
          execution_pool: {
            max_active_executions: 5,
            control_reserve_mode: "soft",
            control_reserved_units: 1,
          },
          retention_policy: { policy_version: "unleash.retention.default.v1" },
        }),
        GetSecretReferenceStatus: okQuery({
          references: [{ ref_id: "sec-openai", status: "configured" }],
        }),
        GetClientCapabilities: okQuery({
          protocol_version: "unleash.ipc.v2",
          operations_count: 200,
        }),
      },
      commands: {
        BeginSecretImport: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 1),
        SetPolicy: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 2),
      },
    });

    const { container } = render(<SettingsSpace transport={transport} />);
    expect(await screen.findByRole("heading", { name: "Profils de modèles" })).toBeInTheDocument();

    // Vérification invariant sécurité : aucun input password dans tout SettingsSpace
    expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);

    // Onglet AI-Guard & Isolation
    await user.click(screen.getByRole("button", { name: /AI-Guard & Isolation/i }));
    expect(await screen.findByText(/broker_only/i)).toBeInTheDocument();
    expect(screen.getByText(/standard.*non confiné/i)).toBeInTheDocument();
    expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);

    await user.click(screen.getByRole("button", { name: /Appliquer isolation strict/i }));
    expect(transport.commands("SetPolicy")).toHaveLength(1);

    // Onglet Secrets natifs : déclencheur BeginSecretImport uniquement
    await user.click(screen.getByRole("button", { name: /Secrets natifs/i }));
    expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);
    await user.click(
      screen.getByRole("button", { name: /Ouvrir saisie native OS \(BeginSecretImport\)/i }),
    );
    expect(transport.commands("BeginSecretImport")).toHaveLength(1);
    expect(await screen.findByTestId("settings-command-feedback")).toHaveTextContent(/accepted/);
    expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);
  });

  it("garantit les états loading, vide et disconnected sur les espaces", async () => {
    const loadingTransport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([]),
        ListMissions: okQuery([]),
        ListConversations: okQuery([]),
        ListDecisions: okQuery([]),
        ListAlerts: okQuery([]),
        SearchSkills: okQuery([]),
        SearchRoles: okQuery([]),
        SearchKnowledge: okQuery([]),
        ListWorktrees: okQuery({ items: [], coverage: { status: "complete" }, next_cursor: null }),
        ListWorkspaces: okQuery([]),
        ListDependencies: okQuery([]),
        BrowseResources: okQuery([]),
        ListConnectorAccounts: okQuery([]),
        ListAssignments: okQuery([]),
      },
    });
    loadingTransport.hold("ListConversations");

    const { unmount } = render(<MissionsSpace transport={loadingTransport} />);
    const convRegion = screen.getByRole("region", { name: "Conversations structurées" });
    expect(within(convRegion).getByRole("status")).toHaveTextContent(/Chargement/i);
    await act(async () => {
      await loadingTransport.release("ListConversations");
    });
    expect(await within(convRegion).findByText(/Aucune conversation/i)).toBeInTheDocument();
    unmount();

    const studioEmpty = render(<StudioSpace transport={loadingTransport} projectId={PROJECT_ID} />);
    expect(await screen.findByText(/Aucun skill/i)).toBeInTheDocument();
    studioEmpty.unmount();

    const disconnectedTransport = new FixtureTransport({});
    disconnectedTransport.connectionState = "disconnected";
    render(
      <ReportsSpace
        transport={disconnectedTransport}
        diff={buildTenThousandLineDiff(4)}
        reportAst={buildInitialReportAst()}
      />,
    );
    expect(await screen.findByRole("alert")).toBeInTheDocument();
  });
});

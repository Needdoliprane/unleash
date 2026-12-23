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
const TERMINAL_ID = "00000000-0000-4000-8000-000000000301";
const PROCESS_RUN_UUID = "00000000-0000-4000-8000-000000000302";
const LEASE_ID = "00000000-0000-4000-8000-000000000303";
const DISPATCH_ID = "00000000-0000-4000-8000-000000000304";
const ACTION_ID = "00000000-0000-4000-8000-000000000305";
const AUTHORITY_GENERATION = "00000000-0000-4000-8000-000000000900";
const VALIDATION_REPORT_ID = "00000000-0000-4000-8000-000000000401";
const NORMALIZED_DIGEST = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OID_HEX_A = "1111111111111111111111111111111111111111";
const OID_HEX_B = "2222222222222222222222222222222222222222";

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
  resultRef: string | null = "res:fixture-ok",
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
    result_ref: resultRef,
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

describe("F014 — Accessibilité WAI-ARIA, palette modale, aria-live permanent et les 10 espaces complets", () => {
  it("respecte WAI-ARIA Tabs, garde aria-live monté sur les 10 espaces, et piège/restaure le focus dans la palette", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          authority_generation: AUTHORITY_GENERATION,
          active_slots: 3,
          configured_limit: 5,
          hard_max_limit: 50,
          control_reserve: 1,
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
        InspectRecovery: okQuery({ items: [] }),
        ListReports: okQuery([]),
      },
    });

    const { container } = render(
      <App transport={transport} agentCount={8} eventTotalCount={20} diffLineCount={20} />,
    );

    const banner = within(screen.getByRole("banner"));
    const statusBadge = await banner.findByText(/Connexion locale · connecté/);
    expect(statusBadge).toHaveAttribute("aria-live", "polite");
    expect(statusBadge).toHaveClass("badge", "badge-success");

    const tabs = screen.getAllByRole("tab");
    expect(tabs).toHaveLength(12);
    expect(tabs[1]).toHaveAttribute("tabindex", "0");
    expect(tabs[1]).toHaveAttribute("id", "space-tab-overview");
    expect(tabs[1]).toHaveAttribute("aria-controls", "space-panel-overview");
    expect(tabs[2]).toHaveAttribute("tabindex", "-1");

    const panel = screen.getByRole("tabpanel");
    expect(panel).toHaveAttribute("id", "space-panel-overview");
    expect(panel).toHaveAttribute("aria-labelledby", "space-tab-overview");

    const firstTab = tabs[1] as HTMLElement;
    firstTab.focus();
    fireEvent.keyDown(firstTab, { key: "ArrowDown" });
    expect(tabs[2]).toHaveAttribute("aria-selected", "true");
    expect(tabs[2]).toHaveAttribute("tabindex", "0");
    expect(tabs[1]).toHaveAttribute("tabindex", "-1");
    expect(screen.getByRole("tabpanel")).toHaveAttribute("aria-labelledby", "space-tab-workflows");
    await screen.findByRole("button", { name: "Exécutions" });

    // La région aria-live de statut d'espace reste montée même hors Vue d'ensemble
    const liveStatus = screen.getByTestId("app-live-status");
    expect(liveStatus).toHaveAttribute("aria-live", "polite");
    expect(liveStatus).toHaveTextContent(/Espace actif : Workflows/i);

    expect(container.querySelectorAll("section[aria-labelledby]").length).toBeGreaterThanOrEqual(1);

    fireEvent.keyDown(tabs[2] as HTMLElement, { key: "End" });
    expect(tabs[11]).toHaveAttribute("aria-selected", "true");
    expect(screen.getByTestId("app-live-status")).toHaveTextContent(/Espace actif : Paramètres/i);
    await screen.findByRole("tab", { name: "Sécurité & Garde" });

    fireEvent.keyDown(tabs[11] as HTMLElement, { key: "Home" });
    expect(tabs[0]).toHaveAttribute("aria-selected", "true");

    // Palette modale : ouverture depuis le bouton, Escape restaure le focus sur le déclencheur
    const paletteBtn = screen.getByRole("button", { name: /Palette/i });
    paletteBtn.focus();
    await user.click(paletteBtn);
    const palette = await screen.findByRole("dialog", { name: /Palette de commandes/i });
    expect(palette).toBeInTheDocument();
    expect(palette.contains(document.activeElement)).toBe(true);
    expect(screen.queryByRole("tablist")).not.toBeInTheDocument();
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(
        screen.queryByRole("dialog", { name: /Palette de commandes/i }),
      ).not.toBeInTheDocument();
    });
    expect(screen.getByRole("tablist")).toBeInTheDocument();
    expect(document.activeElement).toBe(paletteBtn);

    // Ouverture via raccourci Ctrl+K (insensible à la casse), piège Tab/Shift+Tab et sélection d'espace
    fireEvent.keyDown(window, { key: "K", ctrlKey: true });
    const reopened = await screen.findByRole("dialog", { name: /Palette de commandes/i });
    await user.tab({ shift: true });
    expect(reopened.contains(document.activeElement)).toBe(true);
    await user.tab();
    expect(reopened.contains(document.activeElement)).toBe(true);
    const search = within(reopened).getByRole("searchbox");
    await user.type(search, "PAR-SKILLS-01");
    await user.click(
      within(reopened).getByRole("button", { name: /Aller à Atelier Compétences/i }),
    );
    expect(screen.getByRole("tab", { name: "Atelier Compétences" })).toHaveAttribute(
      "aria-selected",
      "true",
    );

    // Parcours des 10 espaces : zéro div[aria-labelledby] non-tabpanel, aria-live + badge IPC maintenus
    for (const tab of tabs) {
      await user.click(tab);
      expect(tab).toHaveAttribute("aria-selected", "true");
      expect(await banner.findByText(/Connexion locale · connecté/)).toHaveClass("badge-success");
      expect(document.getElementById(tab.getAttribute("aria-controls") ?? "")).toHaveAttribute(
        "role",
        "tabpanel",
      );
    }
  });

  it("OverviewSpace : sépare CreateProject/CreateGoal, ne fabrique pas d'UUID/resync et préserve le brouillon en erreur", async () => {
    const user = userEvent.setup();
    let projectOutcomeFail = true;
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          active_slots: 3,
          configured_limit: 5,
          hard_max_limit: 50,
          control_reserve: 1,
        }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 2 }]),
        GetOverview: okQuery({
          projects: [{ project_id: PROJECT_ID, name: "Atlas", state: "active", revision: 2 }],
          pending_tasks: [
            { task_id: "task-1", title: "Valider lot M5", state: "pending_approval" },
          ],
          alerts: [{ alert_id: "alert-1", severity: "attention", message: "Index stale 2h" }],
          guided_setup_drafts: [],
        }),
        ListAlerts: okQuery([
          { alert_id: "alert-1", severity: "attention", message: "Index stale 2h" },
        ]),
        ListGuidedTemplates: okQuery([]),
        SearchAutomations: okQuery([]),
      },
      commands: {
        CreateProject: ({ command_id, aggregate_id }) => {
          if (projectOutcomeFail) {
            return Promise.reject(
              Object.assign(new Error("Coupure réseau CreateProject"), {
                code: "OutcomeUnknown",
                retry_class: "after_reconciliation",
              }),
            );
          }
          return okReceipt(command_id, aggregate_id, "completed", 1);
        },
        CreateGoal: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 1),
      },
    });

    const { container } = render(
      <OverviewSpace transport={transport} onNavigateSpace={() => {}} />,
    );

    await user.click(await screen.findByText("Détails techniques du service"));
    expect(await screen.findByText(/3\s*\/\s*5.*50/)).toBeVisible();
    // Aucun UUID par défaut ni "synchronized" fabriqué quand le daemon les omet
    expect(screen.getAllByText(/non renseigné/i).length).toBeGreaterThanOrEqual(2);
    expect(screen.queryByText(/synchronized/i)).not.toBeInTheDocument();
    expect(screen.queryByText(AGGREGATE_ID)).not.toBeInTheDocument();

    // Deux <form> distincts pour CreateProject et CreateGoal
    expect(container.querySelectorAll("form")).toHaveLength(2);

    // En cas d'OutcomeUnknown, le nom saisi est préservé !
    const projectInput = screen.getByLabelText(/Nom du projet/i);
    const goalInput = screen.getByLabelText(/Titre de l’objectif/i);
    await user.type(goalInput, "Terminer le rapport");
    expect(goalInput).toHaveValue("Terminer le rapport");
    await user.type(projectInput, "Nouveau Projet");
    await user.click(screen.getByRole("button", { name: /Créer le projet/i }));
    await waitFor(() => {
      expect(screen.getByTestId("overview-command-feedback")).toHaveTextContent(/OutcomeUnknown/i);
    });
    expect(projectInput).toHaveValue("Nouveau Projet");
    expect(
      (goalInput as HTMLInputElement).value,
      "FIAB-1181: le second formulaire reste intact en erreur",
    ).toBe("Terminer le rapport");

    // Après succès confirmé, le champ est réinitialisé et le payload est exact
    projectOutcomeFail = false;
    await user.click(screen.getByRole("button", { name: /Créer le projet/i }));
    await waitFor(() => {
      expect(projectInput).toHaveValue("");
    });
    expect(transport.commands("CreateProject")[1]?.request.payload).toEqual({
      name: "Nouveau Projet",
      weight: 1,
    });

    // Ouverture du démarrage guidé dans Overview : pas de tiroir PAR "workflows" dupliqué
    await user.click(screen.getByRole("button", { name: /Préparer une automatisation/i }));
    expect(screen.getAllByText(/Parité catalogue/i)).toHaveLength(1);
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

  it("MissionsSpace : confirmation humaine décochée par défaut, brouillon préservé et payloads F004 exacts", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 2 }]),
        ListMissions: okQuery([
          {
            mission_id: AGGREGATE_ID,
            project_id: PROJECT_ID,
            title: "Mission M5 GUI",
            state: "active",
            revision: 3,
            owner_ref: "user:louis",
            owner_epoch: 1,
          },
        ]),
        ListConversations: okQuery([
          {
            conversation_id: AGGREGATE_ID,
            mission_id: AGGREGATE_ID,
            title: "Fil N+2 / N+1 — Architecture",
            revision: 3,
          },
        ]),
        GetConversation: okQuery({
          messages: [
            {
              message_id: "msg-1",
              author: "N+1 Leader",
              body: "Point d'avancement",
              visible_to_n2: true,
            },
          ],
        }),
        GetCommandReceipt: ({ payload }) =>
          okQuery({
            lineage_status: "current",
            receipt: okReceipt(String(payload.command_id), AGGREGATE_ID, "accepted", 4),
          }),
        ListDecisions: okQuery([
          { decision_id: "dec-1", title: "Clôture jalon", status: "pending", revision: 1 },
        ]),
        ListAlerts: okQuery([]),
      },
      commands: {
        SendHumanMessage: () =>
          Promise.reject(
            Object.assign(new Error("Coupure message"), {
              code: "OutcomeUnknown",
              retry_class: "after_reconciliation",
            }),
          ),
        RecordMissionDecision: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 4),
      },
    });

    render(<MissionsSpace transport={transport} />);
    await user.click(screen.getByRole("button", { name: "Voir les échanges" }));
    expect(await screen.findByDisplayValue(/Fil N\+2 \/ N\+1/)).toBeVisible();
    expect(await screen.findByText("Point d'avancement")).toBeVisible();
    await user.click(screen.getByText("Visibilité du message"));
    expect(screen.getByText("Visible par N+2")).toBeVisible();
    const openDecisions = screen.getByRole("button", { name: "Examiner une décision" });
    await waitFor(() => {
      expect(openDecisions).toBeEnabled();
    });
    await user.click(openDecisions);

    // La confirmation humaine est décochée par défaut et bloque le bouton tant qu'elle n'est pas cochée
    const confirmCheckbox = screen.getByRole("checkbox", {
      name: /Confirmer la décision explicite/i,
    });
    const confirmDecisionBtn = screen.getByRole("button", { name: /Confirmer décision mission/i });
    expect(confirmCheckbox).not.toBeChecked();
    expect(confirmDecisionBtn).toBeDisabled();

    // En cas d'échec/OutcomeUnknown, SendHumanMessage ne vide pas le brouillon local
    const msgInput = screen.getByLabelText(/Message humain/i);
    await user.type(msgInput, "Valider le lot GUI");
    await user.click(screen.getByRole("button", { name: /Envoyer le message/i }));
    await waitFor(() => {
      expect(screen.getByTestId("missions-command-feedback")).toHaveTextContent(/OutcomeUnknown/i);
    });
    expect(msgInput).toHaveValue("Valider le lot GUI");
    expect(screen.getByText(/Brouillon local non enregistré/i)).toBeInTheDocument();

    // La lecture du reçu attendu confirme l'envoi initial et évite une nouvelle soumission.
    expect(screen.getByRole("button", { name: /Envoyer le message/i })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: /^Inspecter le reçu$/i }));
    await waitFor(() => {
      expect(msgInput).toHaveValue("");
    });
    expect(transport.commands("SendHumanMessage")).toHaveLength(1);
    expect(transport.commands("SendHumanMessage")[0]?.request.payload).toEqual({
      body: "Valider le lot GUI",
      citations: [],
    });

    await user.type(screen.getByLabelText("Motif de la décision"), "Critères vérifiés");
    await user.click(confirmCheckbox);
    expect(confirmDecisionBtn).toBeEnabled();
    await user.click(confirmDecisionBtn);
    expect(transport.commands("RecordMissionDecision")).toHaveLength(1);
    expect(transport.commands("RecordMissionDecision")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      aggregate_id: AGGREGATE_ID,
      expected_revision: 3,
      payload: {
        subject_id: AGGREGATE_ID,
        verdict: "accept",
        criteria_revision: 3,
        reviewed_revision: 3,
      },
    });
  });

  it("WorkflowsSpace : aligne CreateWorkflowDraft, SaveWorkflowDraft, ValidateWorkflowDraft et PublishWorkflowVersion sur F006", async () => {
    const user = userEvent.setup();
    let draftId = "";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]),
        ListWorkflows: okQuery([
          { workflow_id: "wf.demo", version: 1, status: "published", digest: "sha256:aa" },
        ]),
        ListRuns: okQuery({
          items: [
            {
              run_id: AGGREGATE_ID,
              workflow_id: "wf.demo",
              workflow_version: 1,
              state: "running",
              revision: 2,
            },
          ],
          next_cursor: null,
        }),
        GetWorkflowDraft: okQuery({
          draft_id: AGGREGATE_ID,
          revision: 1,
          text: "workflow demo {}",
          status: "draft",
        }),
        GetWorkflowValidation: () =>
          okQuery({
            project_id: PROJECT_ID,
            draft_id: draftId,
            draft_revision: 2,
            validation_report_id: VALIDATION_REPORT_ID,
            status: "valid",
            normalized_digest: NORMALIZED_DIGEST,
            diagnostics: [],
          }),
      },
      commands: {
        CreateWorkflowDraft: ({ command_id, aggregate_id }) => {
          draftId = aggregate_id;
          return okReceipt(command_id, aggregate_id, "completed", 1);
        },
        SaveWorkflowDraft: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 2),
        ValidateWorkflowDraft: ({ command_id, aggregate_id }) =>
          okReceipt(
            command_id,
            aggregate_id,
            "completed",
            0,
            `workflow-validation:${VALIDATION_REPORT_ID}`,
          ),
        PublishWorkflowVersion: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 2),
      },
    });

    render(<WorkflowsSpace transport={transport} />);
    expect(
      await screen.findByRole("heading", { name: "Exécutions de workflow" }),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Brouillons & Validation/i }));
    expect(await screen.findByText("Wf demo · v1")).toBeInTheDocument();

    await user.click(screen.getByText("Édition avancée et contrôle des exécutions"));
    await user.click(screen.getByRole("button", { name: /Créer un brouillon workflow/i }));
    const createCmd = transport.commands("CreateWorkflowDraft")[0];
    expect(createCmd?.request.project_id).toBe(PROJECT_ID);
    expect(createCmd?.request.expected_revision).toBe(0);
    const createPayload = createCmd?.request.payload as {
      source: { kind: string; text: string };
    };
    expect(createPayload.source.kind).toBe("text");
    expect(createPayload.source.text).toContain("workflow sample");

    await user.click(screen.getByRole("button", { name: /Sauvegarder brouillon/i }));
    const saveCmd = transport.commands("SaveWorkflowDraft")[0];
    expect(saveCmd?.request.project_id).toBe(PROJECT_ID);
    expect(saveCmd?.request.expected_revision).toBe(1);
    const savePayload = saveCmd?.request.payload as { text: string };
    expect(savePayload.text).toContain("workflow sample");

    await user.click(screen.getByRole("button", { name: /Valider brouillon/i }));
    const validateCmd = transport.commands("ValidateWorkflowDraft")[0];
    expect(validateCmd?.request).toMatchObject({
      project_id: PROJECT_ID,
      expected_revision: 0,
      payload: {
        draft_id: createCmd?.request.aggregate_id,
        draft_revision: 2,
        catalogue_snapshot_ref: null,
      },
    });
    expect(validateCmd?.request.aggregate_id).not.toBe(createCmd?.request.aggregate_id);

    const reportInput = screen.getByLabelText(/Référence du rapport de validation/i);
    await waitFor(() => {
      expect(reportInput).toHaveValue(VALIDATION_REPORT_ID);
    });
    expect(screen.getByLabelText(/Empreinte de validation/i)).toHaveValue(NORMALIZED_DIGEST);
    await user.click(screen.getByRole("button", { name: /Publier version/i }));
    expect(transport.commands("PublishWorkflowVersion")[0]?.request.payload).toMatchObject({
      draft_revision: 2,
      validation_report_id: VALIDATION_REPORT_ID,
      normalized_digest: NORMALIZED_DIGEST,
      workflow_id: "wf.sample",
      expected_previous_version: 0,
    });
  });

  it("AutomationsSpace : zéro dérivation locale, GetSetupPreview réel, libellé live honnête avec confirmation", async () => {
    const user = userEvent.setup();
    const HUMAN_STEP_ID = "00000000-0000-4000-8000-000000000311";
    let automationDraftId = "";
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
            mode: "custom_unqualified",
            status: "missing_provider",
          },
          {
            template_id: "template.dev-merge-only",
            version: 1,
            mode: "dev_workflow",
            status: "missing_repo",
          },
          {
            template_id: "template.dev-feature",
            version: 1,
            mode: "dev_workflow",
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
        GetAutomationDraft: ({ payload }) => {
          expect(payload).toEqual({ draft_id: automationDraftId });
          return okQuery({
            draft_id: automationDraftId,
            project_id: PROJECT_ID,
            entry_id: "auto.eval",
            origin_kind: "manual",
            content_hash: NORMALIZED_DIGEST,
            supported_modes: ["replay"],
            state: "draft",
            revision: 1,
            created_by_principal_id: "fixture-user",
            created_at_ms: 0,
            updated_at_ms: 0,
          });
        },
        GetSetupPreview: ({ payload }) =>
          okQuery({
            draft_id: payload.draft_id,
            draft_revision: 1,
            preview_digest: NORMALIZED_DIGEST,
            template_id: "template.reconcile-csv",
            planned_effects: ["Création mission mécanique (aucun agent)"],
          }),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 1),
        CreateAutomationDraft: ({ command_id, aggregate_id }) => {
          automationDraftId = aggregate_id;
          return okReceipt(command_id, aggregate_id, "completed", 1);
        },
        EvaluateAutomationDraft: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 2),
        AcceptStep: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 3),
      },
    });

    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    await user.click(screen.getByText("Préparer les données CSV et évaluer une automatisation"));
    expect(await screen.findByText(/^Rapprocher deux fichiers CSV$/)).toBeInTheDocument();
    await user.click(screen.getByText(/Autres gabarits disponibles/i));
    expect(screen.getByText(/Mode non qualifié : custom_unqualified/i)).toBeVisible();
    expect(screen.getAllByText(/Workflow de développement/i).length).toBeGreaterThanOrEqual(2);

    // Étape 1 -> Enregistrer et continuer : ne dérive pas localement un mode différent du template
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    expect(transport.commands("CreateGuidedSetupDraft")[0]?.request.payload).toMatchObject({
      template_id: "template.reconcile-csv",
      mode: "forbidden",
    });

    // GetSetupPreview affiche réellement sa projection dans un bloc aria-live="polite"
    await user.click(screen.getByRole("button", { name: /Étape 4/i }));
    await user.click(screen.getByRole("button", { name: /^Prévisualiser$/i }));
    const previewRegion = await screen.findByTestId("setup-preview-panel");
    expect(previewRegion).toHaveAttribute("aria-live", "polite");
    await waitFor(() => {
      expect(previewRegion).toHaveTextContent("Création mission mécanique (aucun agent)");
    });
    await user.click(
      within(screen.getByTestId("guided-technical-details")).getByText("Détails techniques", {
        exact: true,
      }),
    );
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(NORMALIZED_DIGEST);

    // La préparation Q-20 ne suffit pas à autoriser une évaluation.
    const dryRunBtn = screen.getByRole("button", { name: "Lancer l'évaluation dry-run" });
    expect(dryRunBtn).toBeDisabled();
    expect(transport.commands("EvaluateAutomationDraft")).toHaveLength(0);

    const dataTools = within(
      screen.getByRole("region", {
        name: "Automatisations, données CSV et supervision",
      }),
    );
    await user.click(dataTools.getByText("Brouillon, publication et références avancées"));
    await user.type(
      dataTools.getByRole("combobox", { name: "Identifiant du brouillon" }),
      "auto.eval",
    );
    await user.keyboard("{Escape}");
    await user.click(dataTools.getByRole("button", { name: /Créer brouillon d'automatisation/i }));
    await waitFor(() => {
      expect(dryRunBtn).toBeEnabled();
    });
    await user.click(dryRunBtn);
    expect(transport.commands("EvaluateAutomationDraft")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      aggregate_id: automationDraftId,
      expected_revision: 1,
      payload: {
        target: "fixture",
        dry_run: true,
        explicit_real_target_confirmed: false,
      },
    });

    // Passage en cible live : libellé honnête, alerte explicite, confirmation décochée bloquante
    await user.selectOptions(screen.getByLabelText(/Cible d'évaluation/i), "live");
    const liveEvalBtn = screen.getByRole("button", {
      name: "Lancer l'évaluation sur cible réelle (effets explicites)",
    });
    expect(liveEvalBtn).toBeDisabled();
    expect(dataTools.getByRole("alert")).toHaveTextContent(/véritables effets externes/i);

    const liveConfirm = screen.getByRole("checkbox", {
      name: /Confirmer l'évaluation sur cible réelle/i,
    });
    expect(liveConfirm).not.toBeChecked();
    await user.click(liveConfirm);
    expect(liveEvalBtn).toBeEnabled();
    await user.click(liveEvalBtn);
    expect(transport.commands("EvaluateAutomationDraft")[1]?.request.payload).toMatchObject({
      target: "live",
      dry_run: false,
      explicit_real_target_confirmed: true,
    });

    const acceptStep = dataTools.getByRole("button", { name: /Reprendre après étape humaine/i });
    expect(acceptStep).toBeDisabled();
    await user.type(
      dataTools.getByRole("textbox", { name: "Identifiant de l’étape à accepter" }),
      HUMAN_STEP_ID,
    );
    await user.type(dataTools.getByRole("spinbutton", { name: "Révision de l’étape" }), "4");
    await user.click(acceptStep);
    expect(transport.commands("AcceptStep")).toHaveLength(1);
    expect(transport.commands("AcceptStep")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      aggregate_id: HUMAN_STEP_ID,
      expected_revision: 4,
      payload: { reason: "AUTOMATION_HUMAN_STEP_REQUIRED résolu par l'utilisateur" },
    });
  });

  it("AgentsSpace : CreateAgent envoie mission/task revisions et contrôles ciblent des entités réelles", async () => {
    const user = userEvent.setup();
    const agents = buildAgentTree(6);
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]),
        ListMissions: okQuery([
          { mission_id: AGGREGATE_ID, project_id: PROJECT_ID, title: "M5", revision: 4 },
        ]),
        ListAgents: okQuery(agents),
        ListInvocations: okQuery([
          {
            invocation_id: DISPATCH_ID,
            agent_id: "leader-001",
            state: "running",
            attempt: 1,
            revision: 2,
          },
        ]),
        GetContextManifest: okQuery({
          manifest_id: "ctx-1",
          selection: "included",
          availability: "retained",
          transmission_state: "completed",
        }),
      },
      commands: {
        CreateAgent: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 1),
        PauseMission: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 5),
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

    await user.click(screen.getByRole("button", { name: "Ajouter un agent" }));
    await user.click(screen.getByText("Détails techniques de la tâche"));
    await user.type(screen.getByLabelText(/Identifiant de tâche \(task_id\)/i), ACTION_ID);
    await user.type(screen.getByLabelText(/Révision de tâche/i), "1");
    await user.click(screen.getByRole("button", { name: /Créer agent/i }));
    expect(transport.commands("CreateAgent")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      expected_revision: 0,
      payload: {
        mission_id: AGGREGATE_ID,
        mission_revision: 4,
        task_id: ACTION_ID,
        task_revision: 1,
      },
    });

    await user.click(screen.getByText("Exécutions et commandes d’agent"));
    await user.click(await screen.findByRole("button", { name: /Pause mission/i }));
    expect(transport.commands("PauseMission")[0]?.request.aggregate_id).toBe(AGGREGATE_ID);

    const interrupt = screen.getByRole("button", { name: /Interrompre invocation/i });
    await waitFor(() => {
      expect(interrupt).toBeEnabled();
    });
    await user.click(interrupt);
    expect(transport.commands("RequestInterruption")[0]?.request.aggregate_id).toBe(DISPATCH_ID);
  });

  it("StudioSpace : registre versionné Skills / Rôles / Contrats (brouillon, validation, publication, révocation)", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        SearchSkills: okQuery([
          {
            draft_id: AGGREGATE_ID,
            skill_id: "skill.tdd",
            version: 1,
            namespace: "global",
            status: "published",
            revision: 3,
          },
        ]),
        SearchRoles: okQuery([
          { role_id: "role.verifier", version: 1, namespace: "project", status: "draft" },
        ]),
        SearchKnowledge: okQuery({
          items: [
            {
              entry_id: VALIDATION_REPORT_ID,
              title: "create",
              provenance: { source_kind: "discovery_receipt" },
            },
          ],
        }),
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
    expect(await screen.findByText("skill.tdd")).toBeInTheDocument();
    expect(screen.getByText(/role\.verifier/)).toBeInTheDocument();

    await user.click(screen.getByText("Nouvelle compétence", { selector: "summary" }));
    await user.click(screen.getByRole("button", { name: "Créer le brouillon" }));
    expect(transport.commands("CreateSkillDraft")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: "Vérifier le brouillon" }));
    expect(transport.commands("ValidateSkill")).toHaveLength(1);

    await user.click(screen.getByRole("combobox", { name: "Reçu de découverte" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Création consignée" }));
    await user.click(screen.getByRole("button", { name: "Publier la compétence" }));
    expect(transport.commands("PublishSkillVersion")).toHaveLength(1);

    await user.click(screen.getByText("Gérer skill.tdd · version 1", { selector: "summary" }));
    await user.click(screen.getByRole("button", { name: "Révoquer la version" }));
    expect(transport.commands("RevokeSkillVersion")[0]?.request.aggregate_id).toBe(AGGREGATE_ID);
  });

  it("KnowledgeSpace & WorkspacesSpace : payloads fermés ListWorktrees, DeclareWorkIntent, DiscoverResources et PrepareIntegration", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([
          {
            project_id: PROJECT_ID,
            name: "Atlas",
            revision: 2,
            repositories: [{ repo_id: "repo-unleash", root_path: "/repos/unleash" }],
          },
        ]),
        ListMissions: okQuery([
          { mission_id: AGGREGATE_ID, project_id: PROJECT_ID, title: "M5", revision: 2 },
        ]),
        SearchKnowledge: okQuery([
          { entry_id: "doc-adr-09", title: "ADR-09 Worktrees", freshness: "stale", kind: "adr" },
        ]),
        ListWorktrees: okQuery({
          project_id: PROJECT_ID,
          repo_id: "repo-unleash",
          object_format: "sha1",
          items: [
            {
              path: ".claude/worktrees/g0006",
              head_oid: { format: "sha1", hex: OID_HEX_A },
              branch_ref: "refs/heads/task/gui",
              dirty: "clean",
              operations: [],
              operations_complete: true,
              operation_branches: [],
              operation_branches_complete: true,
              ownership: "managed",
            },
          ],
          coverage: { status: "complete" },
          next_cursor: null,
        }),
        ListWorkspaces: okQuery([
          { workspace_id: "ws-core", repo_id: "repo-unleash", status: "ready" },
        ]),
        ReadPolicySummary: okQuery({ global_policy: { policy_version: "v1" } }),
        BrowseResources: okQuery([]),
        GetCommandReceipt: okQuery({ catalog_revision: 7 }),
      },
      commands: {
        DeclareWorkIntent: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 1),
        DiscoverResources: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 1, `discovery-query:${aggregate_id}`),
        RecordDiscoveryDecision: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 1),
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
    expect(transport.queries("ListWorktrees")[0]?.request.payload).toEqual({
      repo_id: "repo-unleash",
    });

    await user.click(screen.getByText("Découvrir une ressource", { selector: "summary" }));
    await user.type(screen.getByLabelText("Objectif"), "Vérifier provenance ADR-09");
    await user.click(screen.getByRole("button", { name: "Enregistrer l’objectif" }));
    expect(transport.commands("DeclareWorkIntent")[0]?.request.payload).toMatchObject({
      category: "technical_resource",
      objective: "Vérifier provenance ADR-09",
      mission_id: null,
      constraints: [],
      deadline_at: null,
    });

    await user.click(screen.getByRole("button", { name: "Lancer la recherche" }));
    const discoverReq = transport.commands("DiscoverResources")[0]?.request;
    expect(discoverReq?.payload).toMatchObject({
      intent_revision: 1,
      resource_kinds: ["technical_resource"],
      required_freshness: "current_or_explicitly_partial",
      scope: { project_id: PROJECT_ID, repo_ids: [], registry_scopes: ["project"] },
    });

    await user.type(screen.getByLabelText("Motif de création"), "Ressource absente");
    await user.click(screen.getByRole("button", { name: "Consigner la création d’une ressource" }));
    expect(transport.commands("RecordDiscoveryDecision")[0]?.request.payload).toMatchObject({
      purpose: "pre_creation",
      decision: "create",
      strategy: "new",
      candidate_ids: [],
      expected_catalog_revision: 7,
    });
    unmount();

    render(<WorkspacesSpace transport={transport} diff={diff} reportAst={ast} />);
    expect(await screen.findByText("ws-core", { selector: "strong" })).toBeVisible();
    await user.click(await screen.findByText("Préparer une intégration", { selector: "summary" }));
    await user.type(screen.getByRole("combobox", { name: "Branche cible" }), "unleash/managed-dev");
    await user.click(
      screen.getByText("Détails techniques de l’intégration", { selector: "summary" }),
    );
    await user.type(screen.getByLabelText(/OID cible attendu/i), OID_HEX_B);
    await user.type(screen.getByLabelText(/ID Run workflow/i), ACTION_ID);
    await user.click(screen.getByRole("button", { name: "Préparer l’intégration" }));
    expect(transport.commands("PrepareIntegration")[0]?.request.payload).toMatchObject({
      repo_id: "repo-unleash",
      mission_id: AGGREGATE_ID,
      source_oid: { format: "sha1", hex: OID_HEX_A },
      target_ref: "refs/heads/unleash/managed-dev",
      expected_target_oid: { format: "sha1", hex: OID_HEX_B },
      strategy: "ff_only",
      workflow_run_id: ACTION_ID,
    });
    expect(await screen.findByTestId("workspaces-command-feedback")).toHaveTextContent(/blocked/);
  });

  it("TerminalsSpace : contrats daemon réels, OutcomeUnknown sans retry auto et inspection GetCommandReceipt", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 2 }]),
        ListProcesses: okQuery([
          {
            terminal_id: TERMINAL_ID,
            process_run_uuid: PROCESS_RUN_UUID,
            worktree: ".claude/worktrees/g0006",
            lease_id: LEASE_ID,
            fence: 7,
            control_revision: 3,
            state: "running",
          },
        ]),
        ReadTerminalLog: okQuery({
          terminal_id: TERMINAL_ID,
          process_run_uuid: PROCESS_RUN_UUID,
          pid: 4242,
          text: "[pty] ligne paginée 1\n[pty] ligne paginée 2",
          durable_log_seq: 128,
          log: { durable_watermark_seq: 128, segments: [] },
        }),
        InspectRecovery: okQuery({
          daemon_mode: "ready",
          storage_corrupt: false,
          items: [
            {
              action_id: ACTION_ID,
              run_id: null,
              invocation_id: null,
              project_id: PROJECT_ID,
              scope_key: "terminal",
              state: "outcome_unknown",
              classification: "unknown",
              reconcile_strategy: "observe_then_decide",
              reconciliation_status: null,
              disposition: null,
              disposition_reason: null,
              approval_scope: null,
              payload_hash: NORMALIZED_DIGEST,
              last_dispatch_id: DISPATCH_ID,
              last_receipt_hash: null,
              reason: "Coupure transport après dispatch",
              allowed_operations: ["ReconcileAction", "ResolveActionOutcome"],
              revision: 4,
            },
          ],
        }),
        GetCommandReceipt: okQuery({
          lineage_status: "current",
          authority_generation: AUTHORITY_GENERATION,
          receipt: { state: "accepted", command_id: "cmd-unknown" },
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
          okReceipt(command_id, aggregate_id, "completed", 5),
        ResolveActionOutcome: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 6),
      },
    });

    render(<TerminalsSpace transport={transport} terminal={M0_TERMINAL_INITIAL} />);
    const history = await screen.findByText("Historique du terminal", { selector: "summary" });
    await user.click(history);
    if (history.parentElement === null) throw new Error("L’historique doit être dépliable.");
    expect(await within(history.parentElement).findByText(/ligne paginée 1/)).toBeVisible();
    expect(transport.queries("ReadTerminalLog")[0]?.request.payload).toEqual({
      terminal_id: TERMINAL_ID,
      after_offset: 0,
      max_bytes: 4096,
    });

    // OutcomeUnknown sur SendTerminalInput : zéro retry automatique + brouillon PTY préservé + payload binaire exact
    const ptyInput = screen.getByTestId("terminals-pty-input");
    await user.type(ptyInput, "cargo --version");
    await user.click(screen.getByRole("button", { name: /Envoyer au terminal/i }));

    await waitFor(() => {
      expect(screen.getByTestId("terminals-command-feedback")).toHaveTextContent(/OutcomeUnknown/i);
    });
    expect(screen.getByTestId("terminals-command-feedback")).toHaveTextContent(
      /aucune réémission automatique/i,
    );
    expect(ptyInput).toHaveValue("cargo --version");
    expect(transport.commands("SendTerminalInput")).toHaveLength(1);
    expect(transport.commands("SendTerminalInput")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      aggregate_id: TERMINAL_ID,
      expected_revision: 3,
      payload: {
        terminal_id: TERMINAL_ID,
        process_run_uuid: PROCESS_RUN_UUID,
        lease_id: LEASE_ID,
        fence: 7,
        input_seq: 1,
        payload_bytes: Array.from(new TextEncoder().encode("cargo --version\n")),
      },
    });

    // Inspection manuelle du reçu via GetCommandReceipt
    await user.click(screen.getByRole("button", { name: /^Inspecter le reçu$/i }));
    expect(transport.queries("GetCommandReceipt")).toHaveLength(1);
    expect(await screen.findByTestId("terminals-command-feedback")).toHaveTextContent(
      /Lineage status|current_lineage/i,
    );

    // Réconciliation manuelle exacte
    await user.click(screen.getByText(/^Actions à réconcilier/u, { selector: "summary" }));
    const reconcile = screen.getByRole("button", { name: "Enregistrer le constat" });
    expect(reconcile).toBeDisabled();
    await user.selectOptions(
      screen.getByRole("combobox", { name: "Issue constatée" }),
      "confirmed_failure_no_effect",
    );
    await user.click(reconcile);
    expect(transport.commands("ReconcileAction")[0]?.request).toMatchObject({
      aggregate_id: ACTION_ID,
      expected_revision: 4,
      payload: {
        action_id: ACTION_ID,
        outcome: "confirmed_failure_no_effect",
      },
    });

    // Disposition humaine explicite (jamais "observed_uncertain")
    const resolveCheckbox = screen.getByRole("checkbox", {
      name: "Confirmer la décision. L’issue enregistrée reste inconnue.",
    });
    const resolveBtn = screen.getByRole("button", {
      name: "Enregistrer la décision",
    });
    expect(resolveCheckbox).not.toBeChecked();
    expect(resolveBtn).toBeDisabled();
    await user.selectOptions(
      screen.getByRole("combobox", { name: "Décision humaine" }),
      "abandon_effect",
    );
    await user.click(resolveCheckbox);
    await user.click(resolveBtn);
    expect(transport.commands("ResolveActionOutcome")[0]?.request.payload).toMatchObject({
      action_id: ACTION_ID,
      disposition: "abandon_effect",
    });
  });

  it("TerminalsSpace : désactive ReconcileAction / ReconcileProcess / ResolveActionOutcome sans cible réelle", async () => {
    const user = userEvent.setup();
    const emptyRecoveryTransport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([]),
        ListProcesses: okQuery([]),
        InspectRecovery: okQuery({ items: [] }),
      },
    });

    render(<TerminalsSpace transport={emptyRecoveryTransport} terminal={M0_TERMINAL_INITIAL} />);
    await user.click(screen.getByText(/^Actions à réconcilier/u, { selector: "summary" }));
    expect(await screen.findByText(/Aucune action en issue inconnue en attente/i)).toBeVisible();
    expect(screen.getByRole("button", { name: "Enregistrer le constat" })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Réconcilier processus/i })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Enregistrer la décision" })).toBeDisabled();
  });

  it("TerminalsSpace : préserve les actions à réconcilier et le contrôle terminal pendant un rafraîchissement en vol", async () => {
    const user = userEvent.setup();
    let deferRefresh = false;
    const pendingResolvers: Array<() => void> = [];
    const processesPayload = [
      {
        terminal_id: TERMINAL_ID,
        process_run_uuid: PROCESS_RUN_UUID,
        worktree: ".claude/worktrees/g0006",
        lease_id: LEASE_ID,
        fence: 7,
        control_revision: 3,
        state: "running",
      },
    ];
    const recoveryPayload = {
      daemon_mode: "ready",
      storage_corrupt: false,
      items: [
        {
          action_id: ACTION_ID,
          run_id: null,
          invocation_id: null,
          project_id: PROJECT_ID,
          scope_key: "terminal",
          state: "outcome_unknown",
          classification: "unknown",
          reconcile_strategy: "observe_then_decide",
          reconciliation_status: null,
          disposition: null,
          disposition_reason: null,
          approval_scope: null,
          payload_hash: NORMALIZED_DIGEST,
          last_dispatch_id: DISPATCH_ID,
          last_receipt_hash: null,
          reason: "Coupure transport après dispatch",
          allowed_operations: ["ReconcileAction", "ResolveActionOutcome"],
          revision: 4,
        },
      ],
    };
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 2 }]),
        ListProcesses: () =>
          deferRefresh
            ? new Promise((resolve) => {
                pendingResolvers.push(() => {
                  resolve(okQuery(processesPayload));
                });
              })
            : okQuery(processesPayload),
        ReadTerminalLog: okQuery({
          terminal_id: TERMINAL_ID,
          process_run_uuid: PROCESS_RUN_UUID,
          pid: 4242,
          text: "[pty] prêt",
          durable_log_seq: 10,
          log: { durable_watermark_seq: 10, segments: [] },
        }),
        InspectRecovery: () =>
          deferRefresh
            ? new Promise((resolve) => {
                pendingResolvers.push(() => {
                  resolve(okQuery(recoveryPayload));
                });
              })
            : okQuery(recoveryPayload),
      },
      commands: {
        ReconcileAction: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 5),
      },
    });

    render(<TerminalsSpace transport={transport} terminal={M0_TERMINAL_INITIAL} />);
    await user.click(screen.getByText(/^Actions à réconcilier/u, { selector: "summary" }));
    expect(await screen.findByText("Coupure transport après dispatch")).toBeVisible();
    await user.selectOptions(
      screen.getByRole("combobox", { name: "Issue constatée" }),
      "confirmed_failure_no_effect",
    );

    // Simule un rafraîchissement en vol (identique au poll 1s de TerminalsSpace)
    deferRefresh = true;
    await user.click(screen.getByRole("button", { name: "Actualiser les sessions" }));

    const reconcile = screen.getByRole("button", { name: "Enregistrer le constat" });
    expect(reconcile).toBeEnabled();
    expect(screen.getByTestId("terminals-pty-input")).toBeEnabled();
    await user.click(reconcile);
    expect(transport.commands("ReconcileAction")[0]?.request).toMatchObject({
      aggregate_id: ACTION_ID,
      expected_revision: 4,
      payload: {
        action_id: ACTION_ID,
        outcome: "confirmed_failure_no_effect",
      },
    });

    for (const resolve of pendingResolvers) {
      resolve();
    }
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
    const accountsRegion = screen.getByRole("region", { name: "Comptes documentaires connectés" });
    expect(await within(accountsRegion).findByText("Google Drive")).toBeInTheDocument();
    expect(within(accountsRegion).getByText("OneDrive")).toBeInTheDocument();
    expect(within(accountsRegion).getByText("Notion")).toBeInTheDocument();
    expect(within(accountsRegion).getByText("Autorisation attendue")).toBeInTheDocument();

    await user.click(screen.getByText("Ajouter un compte", { selector: "summary" }));
    await user.click(screen.getByRole("button", { name: "Connecter le compte" }));
    expect(transport.commands("ConnectAccount")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: "Synchroniser les documents" }));
    expect(transport.commands("RefreshResource")).toHaveLength(1);
  });

  it("ReportsSpace : lit les rapports, compare et soumet RepairAutomation avec source_automation_version_id (BUG-M58-07)", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]),
        ListReports: okQuery([
          {
            report_id: AGGREGATE_ID,
            title: "Rapport M5",
            status: "partial_unknown",
            scope: PROJECT_ID,
          },
        ]),
        SearchAutomations: okQuery({
          items: [
            {
              automation_id: "auto.asterive.finops",
              version: 1,
              mode: "replay",
              model_policy: "forbidden",
              status: "published",
            },
          ],
          next_cursor: null,
        }),
        GetAutomationVersion: okQuery({
          automation_version_id: "av-asterive-finops-v1",
          entry_id: "auto.asterive.finops",
          version: 1,
          modes: [{ automation_mode: "replay" }],
        }),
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
    await user.click(screen.getByText("Réparation d’automatisation", { selector: "summary" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Demander une réparation" })).toBeEnabled();
    });
    await user.click(screen.getByRole("button", { name: "Demander une réparation" }));
    const repairCmds = transport.commands("RepairAutomation");
    expect(repairCmds).toHaveLength(1);
    expect(repairCmds[0]?.request.payload).toMatchObject({
      source_automation_version_id: "av-asterive-finops-v1",
      source_report_id: AGGREGATE_ID,
    });
  });

  it("SettingsSpace : lit effective_isolation_mode=strict, utilise authority_generation pour SetSettings, et garde 0 input password", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          authority_generation: AUTHORITY_GENERATION,
          revision: 5,
        }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 2 }]),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ReadGuardHealth: okQuery({
          guard_mode: "broker_only",
          health_status: "unknown",
          guard_mapping_profile: "none_accepted",
          capabilities: [],
        }),
        ReadPolicySummary: okQuery({
          global_policy: { revision: 3, isolation_mode: "strict" },
          project_policy: null,
          effective_isolation_mode: "strict",
          model_policy_versions: [],
          active_suspensions_count: 0,
          active_revocations_count: 0,
          provider_probe_mandates: [],
        }),
        ReadSettings: okQuery({
          scope_kind: "user",
          scope_id: "default",
          revision: 7,
          execution_pool: {
            max_active_executions: 5,
            control_reserve_mode: "soft",
            control_reserved_units: 1,
            control_burst_limit: 2,
            checkpoint_escalation_s: 60,
            project_weight: 1,
          },
          retention_policy: { policy_version: "unleash.retention.default.v1" },
          model_policy_versions: [],
        }),
        GetSecretReferenceStatus: okQuery({
          references: [{ ref_id: "sec-openai", status: "active" }],
        }),
      },
      commands: {
        BeginSecretImport: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 1),
        SetPolicy: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 4),
        SetSettings: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "completed", 8),
      },
    });

    const { container } = render(<SettingsSpace transport={transport} />);
    expect(await screen.findByRole("heading", { name: "Profils de modèles" })).toBeInTheDocument();
    expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);

    await user.click(screen.getByRole("tab", { name: "Sécurité & Garde" }));
    const isolation = screen.getByRole("region", { name: "Mode d’isolation" });
    expect(await within(isolation).findByText("Strict · confinement OS")).toBeVisible();
    expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);

    await user.click(screen.getByRole("button", { name: "Appliquer le mode strict" }));
    expect(transport.commands("SetPolicy")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      aggregate_id: PROJECT_ID,
      payload: {
        scope_kind: "project",
        scope_id: PROJECT_ID,
        isolation_mode: "strict",
      },
    });

    await user.selectOptions(screen.getByLabelText(/Mode d'isolation cible/i), "standard");
    expect(screen.getByRole("button", { name: "Appliquer le mode standard" })).toBeVisible();

    // SetSettings user/default doit envoyer aggregate_id = authority_generation et revision lue
    await user.click(screen.getByRole("tab", { name: "Budgets & Capacité" }));
    const capacity = screen.getByRole("region", { name: "Capacité des exécutions" });
    expect(await within(capacity).findByText("5 / 50")).toBeVisible();
    await user.click(within(capacity).getByRole("button", { name: "Enregistrer la capacité" }));
    expect(transport.commands("SetSettings")[0]?.request).toMatchObject({
      project_id: null,
      aggregate_id: AUTHORITY_GENERATION,
      expected_revision: 7,
      payload: {
        scope_kind: "user",
        scope_id: "default",
        patch: {
          confirm_retention_shortening: false,
          execution_pool: {
            max_active_executions: 5,
            control_reserve_mode: "soft",
            control_reserved_units: 1,
            control_burst_limit: 2,
            checkpoint_escalation_s: 60,
            project_weight: 1,
          },
        },
      },
    });

    await user.click(screen.getByRole("tab", { name: "Sécurité & Garde" }));
    await user.click(screen.getByRole("button", { name: "Coffre de secrets" }));
    expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Importer un secret" }));
    expect(transport.commands("BeginSecretImport")).toHaveLength(1);
    expect(await screen.findByTestId("settings-command-feedback")).toHaveTextContent(/accepted/);
    expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);
  });

  it("ParityOperationDrawer : exige confirmation explicite sur commandes destructives et gère SubscribeEvents proprement", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          authority_generation: AUTHORITY_GENERATION,
          revision: 2,
        }),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ListProjects: okQuery([]),
        ListProcesses: okQuery([]),
        InspectRecovery: okQuery({ items: [] }),
        ListReports: okQuery([]),
      },
      commands: {
        PurgeHistory: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 1),
        StopDaemon: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 3),
      },
      stream: { cursor: { stream_id: STREAM_ID, sequence: 7 } },
    });

    // Test dans SettingsSpace (Maintenance) : tiroir structuré avec validation JSON et garde destructive
    const firstRender = render(<SettingsSpace transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Système & Sauvegardes" }));
    await user.click(screen.getByRole("button", { name: "Maintenance" }));

    await user.click(screen.getByText("Commandes avancées", { selector: "summary" }));

    // Cliquer un verbe destructif (PurgeHistory) ouvre l'inspecteur sans lancer de commande aveugle
    await user.click(screen.getByRole("button", { name: /PurgeHistory \(op_purge_history\)/i }));
    expect(transport.commands("PurgeHistory")).toHaveLength(0);

    const execBtn = screen.getByRole("button", { name: /Exécuter l'opération/i });
    const destructiveConfirm = screen.getByRole("checkbox", {
      name: /Je confirme l'exécution explicite de l'acte sensible/i,
    });
    expect(destructiveConfirm).not.toBeChecked();
    expect(execBtn).toBeDisabled();

    await user.click(destructiveConfirm);
    expect(execBtn).toBeEnabled();
    await user.click(execBtn);
    expect(transport.commands("PurgeHistory")).toHaveLength(1);
    firstRender.unmount();

    // Test SubscribeEvents via Activity drawer (reste ouvert et reçoit les notifications jusqu'à Arrêter)
    render(<TerminalsSpace transport={transport} terminal={M0_TERMINAL_INITIAL} />);
    await user.click(screen.getByText("Commandes avancées", { selector: "summary" }));
    await user.click(
      screen.getByRole("button", { name: /SubscribeEvents \(op_subscribe_events\)/i }),
    );
    await user.click(screen.getByRole("button", { name: /Exécuter l'opération/i }));

    expect(transport.subscriptions()).toHaveLength(1);
    const stopBtn = await screen.findByRole("button", { name: /Arrêter l'abonnement/i });
    act(() => {
      transport.pushNotification({
        kind: "events",
        events: [],
        cursor: { stream_id: STREAM_ID, sequence: 9 },
      });
      transport.pushNotification({ kind: "disconnected", reason: "resync_lagging" });
    });
    expect(await screen.findByText(/resync_lagging/i)).toBeInTheDocument();
    await user.click(stopBtn);
    expect(screen.queryByRole("button", { name: /Arrêter l'abonnement/i })).not.toBeInTheDocument();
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
    await userEvent.click(screen.getByRole("button", { name: "Voir les échanges" }));
    const convRegion = screen.getByRole("region", { name: "Échanges de mission" });
    expect(within(convRegion).getByRole("status")).toHaveTextContent(/Chargement/i);
    await act(async () => {
      await loadingTransport.release("ListConversations");
    });
    expect(await within(convRegion).findByText(/Aucune conversation/i)).toBeInTheDocument();
    unmount();

    const studioEmpty = render(<StudioSpace transport={loadingTransport} projectId={PROJECT_ID} />);
    expect(await screen.findByText(/Aucune compétence/i)).toBeInTheDocument();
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

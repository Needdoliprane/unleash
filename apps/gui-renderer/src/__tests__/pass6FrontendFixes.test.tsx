// SPDX-License-Identifier: Apache-2.0
// Pass 6 Frontend P1/P2/P3 fixes: UXP6-01..UXP6-11, UXP6-14..15, RBH-014..RBH-017.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { TimelinePanel } from "../components/TimelinePanel";
import { ProviderSetupWizard } from "../components/wizards/ProviderSetupWizard";
import { WorkflowCreationWizard } from "../components/wizards/WorkflowCreationWizard";
import { PublishedWorkflowGraph } from "../components/workflows/PublishedWorkflowGraph";
import { WorkflowInputFields, WorkflowTextField } from "../components/workflows/WorkflowNodeFields";
import { WorkflowScaleWorkbench } from "../components/workflows/WorkflowScaleWorkbench";
import { NavigationTargetContext, type NavigationTarget } from "../ipc/navigationTarget";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import type { CommandReceipt, EventEnvelope, GuiCommandInput, QueryResponse } from "../ipc/types";
import { AutomationsSpace } from "../spaces/AutomationsSpace";
import { SettingsSpace } from "../spaces/SettingsSpace";
import { SkillDraftEditor } from "../spaces/SkillDraftEditor";
import { StudioSpace } from "../spaces/StudioSpace";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { formatEnumLabel } from "../spaces/shared";
import { FixtureTransport } from "../test/fixtureTransport";
import appCssRaw from "virtual:app-css";

const PROJECT_ID = "00000000-0000-4000-8000-000000000601";
const STREAM_ID = "00000000-0000-4000-8000-000000000602";
const DRAFT_ID = "00000000-0000-4000-8000-000000000603";
const VERSION_ID_7 = "00000000-0000-4000-8000-000000000607";
const RUN_ID = "00000000-0000-4000-8000-000000000608";
const DIGEST = `sha256:${"a".repeat(64)}`;

function okQuery(result: unknown, sequence = 1): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000699",
    watermark: { stream_id: STREAM_ID, sequence },
    result,
  };
}

function okReceipt(
  input: GuiCommandInput,
  newRevision = 1,
  resultRef: string | null = null,
): CommandReceipt {
  return {
    receipt_id: "00000000-0000-4000-8000-000000000698",
    command_id: input.command_id,
    aggregate_id: input.aggregate_id,
    accepted_at: "2026-12-26T15:00:00Z",
    new_revision: newRevision,
    operation_id: null,
    state: "completed",
    event_cursor: { stream_id: STREAM_ID, sequence: newRevision },
    result_ref: resultRef,
  };
}

function makeRuntime(overrides: Partial<RuntimeContextValue> = {}): RuntimeContextValue {
  return {
    runtimeMode: "web",
    remoteSession: {
      auth_mode: "oidc",
      authenticated: true,
      actor_label: "oidc:viewer",
      display_name: "Claire Lectrice",
      read_only: true,
      csrf_token: "csrf-ro",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
    },
    persistentWorkspace: null,
    scribePublicUrl: null,
    allowLocalApiKeys: false,
    hasNativeSecretChannel: false,
    hasAifmConfigured: false,
    localOnlyEnforced: false,
    sseConnected: true,
    openProviderWizard: vi.fn(),
    openWorkflowWizard: vi.fn(),
    openQuickModelSwitch: vi.fn(),
    openSecurityGuard: vi.fn(),
    openDiffWorkspace: vi.fn(),
    openTerminalActivity: vi.fn(),
    ...overrides,
  };
}

const SAMPLE_WORKFLOW_SOURCE = JSON.stringify(
  {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf.alpha",
    version: 1,
    name: "Workflow Alpha",
    description: "Définition déterministe",
    model_policy: "forbidden",
    bindings: {},
    budget: {
      max_duration_seconds: 60,
      max_step_activations: 2,
      max_llm_calls: 0,
      max_output_tokens: 0,
      max_cost_microusd: 0,
      max_agent_executions: 0,
      max_concurrent_action_executions: 0,
    },
    body: { id: "root", kind: "fail", code: "DONE", message: "Fin" },
    completion: { success_when: { op: "exists", path: "/results/root/status" } },
  },
  null,
  2,
);

describe("UXP6-01 — Garde read_only cohérente sur Workflows, Export publié, Automatisations et Studio", () => {
  it("désactive les contrôles mutatifs dans WorkflowDraftsSection en session read_only tout en gardant les exports de lecture", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListWorkflows: okQuery({ items: [] }),
        ListRuns: okQuery({
          items: [{ run_id: RUN_ID, workflow_id: "wf.alpha", state: "running", revision: 1 }],
        }),
        SearchRoles: okQuery({ items: [] }),
      },
    });
    const { rerender } = render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <WorkflowDraftsSection
          transport={transport}
          projectId={PROJECT_ID}
          onNavigateRuns={vi.fn()}
          initialIntent="Classer les factures"
          intentRequest={1}
        />
      </RuntimeContext.Provider>,
    );

    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Créer le brouillon" })).toBeDisabled();
    });
    expect(screen.getByTestId("tier-preset-load-tier-1-debutant")).toBeDisabled();
    expect(screen.getByRole("button", { name: /Dupliquer/i })).toBeDisabled();
    expect(screen.getByTestId("workflow-export-markdown")).toBeEnabled();

    fireEvent.click(screen.getByText("Édition avancée et contrôle des exécutions"));
    expect(screen.getByRole("button", { name: "Créer un brouillon workflow" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Mettre en pause" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Reprendre l’exécution" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Annuler l’exécution" })).toBeDisabled();

    rerender(
      <RuntimeContext.Provider value={makeRuntime()}>
        <WorkflowDraftsSection
          transport={transport}
          projectId={PROJECT_ID}
          onNavigateRuns={vi.fn()}
          createdDraft={{ id: DRAFT_ID, source: SAMPLE_WORKFLOW_SOURCE, nonce: 1 }}
        />
      </RuntimeContext.Provider>,
    );

    expect(await screen.findByLabelText("Titre du workflow")).toBeDisabled();
    expect(screen.getByTestId("workflow-dry-run-button")).toBeDisabled();
    expect(screen.getByTestId("workflow-clone-button")).toBeDisabled();
    expect(screen.getByTestId("workflow-import-json-toggle")).toBeDisabled();
    expect(screen.getByTestId("workflow-export-json")).toBeEnabled();
    expect(screen.getByRole("button", { name: "Nouveau brouillon" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Sauvegarder brouillon" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Normaliser le brouillon" })).toBeDisabled();

    fireEvent.click(screen.getByRole("button", { name: "Continuer vers la vérification" }));
    expect(await screen.findByRole("button", { name: "Valider brouillon" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Publier version" })).toBeDisabled();
  });

  it("désactive ExportBundle dans PublishedWorkflowGraph en session read_only", async () => {
    const transport = new FixtureTransport({
      queries: {
        GetWorkflowVersion: okQuery({
          workflow_version_id: VERSION_ID_7,
          content_hash: DIGEST,
          visibility: "published",
        }),
      },
    });
    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <PublishedWorkflowGraph
          transport={transport}
          projectId={PROJECT_ID}
          versionId={VERSION_ID_7}
          digest={DIGEST}
        />
      </RuntimeContext.Provider>,
    );

    const exportBtn = await screen.findByRole("button", {
      name: "Créer un export local et afficher les étapes",
    });
    expect(exportBtn).toBeDisabled();
    expect(screen.getByText(/désactivé en session lecture seule/i)).toBeVisible();
  });

  it("désactive les actions mutatives de AutomationsSpace et AutomationDataTools en session read_only", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: okQuery({
          templates: [
            {
              template_id: "template.reconcile-csv",
              label: "Rapprochement CSV",
              mode: "forbidden",
              recommended: true,
              required_sources: ["csv"],
            },
          ],
        }),
        SearchAutomations: okQuery({ items: [] }),
        GetProject: okQuery({ project_id: PROJECT_ID, name: "Atlas", sources: [] }),
      },
    });

    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <AutomationsSpace transport={transport} projectId={PROJECT_ID} />
      </RuntimeContext.Provider>,
    );

    const saveStep1 = await screen.findByRole("button", { name: "Enregistrer et continuer" });
    expect(saveStep1).toBeDisabled();

    fireEvent.click(screen.getByText("Préparer les données CSV et évaluer une automatisation"));
    expect(screen.getByRole("button", { name: "Importer données CSV" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Valider données CSV" })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Lancer l'évaluation/i })).toBeDisabled();
  });

  it("propage readOnlySession de StudioSpace à SkillDraftEditor, autorise la lecture d’aperçus et bloque toutes les mutations", async () => {
    const user = userEvent.setup();
    const skillAggId = "00000000-0000-4000-8000-000000000621";
    const revokedSkillId = "00000000-0000-4000-8000-000000000622";
    const roleAggId = "00000000-0000-4000-8000-000000000623";
    const transport = new FixtureTransport({
      queries: {
        SearchSkills: okQuery({
          items: [
            {
              skill_id: "skill.audit",
              version_id: skillAggId,
              version: 2,
              revision: 3,
              namespace: PROJECT_ID,
              scope_kind: "project",
              status: "published",
            },
            {
              skill_id: "skill.ancienne",
              version_id: revokedSkillId,
              version: 1,
              revision: 2,
              namespace: "global",
              scope_kind: "global",
              status: "revoked",
            },
          ],
        }),
        SearchRoles: okQuery({
          items: [
            {
              role_id: "role.auditeur",
              version_id: roleAggId,
              version: 1,
              revision: 1,
              namespace: "autre-scope",
              scope_kind: "project",
              status: "published",
            },
          ],
        }),
        GetSkillVersion: okQuery({ id: "skill.audit", version: 2, content_hash: DIGEST }),
        GetRoleVersion: okQuery({ id: "role.auditeur", version: 1, content_hash: DIGEST }),
      },
    });

    const { unmount } = render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <StudioSpace transport={transport} projectId={PROJECT_ID} />
      </RuntimeContext.Provider>,
    );

    const previewSkillBtns = await screen.findAllByRole("button", {
      name: "Voir les consignes et le contrat",
    });
    expect(previewSkillBtns.length).toBeGreaterThan(0);
    await user.click(previewSkillBtns[0] as HTMLElement);
    expect(previewSkillBtns[0]).toHaveAttribute("aria-expanded", "true");
    await user.click(previewSkillBtns[0] as HTMLElement);
    expect(previewSkillBtns[0]).toHaveAttribute("aria-expanded", "false");

    const previewRoleBtn = await screen.findByRole("button", {
      name: "Voir le rôle et ses autorisations",
    });
    await user.click(previewRoleBtn);
    expect(previewRoleBtn).toHaveAttribute("aria-expanded", "true");
    await user.click(previewRoleBtn);
    expect(previewRoleBtn).toHaveAttribute("aria-expanded", "false");

    fireEvent.click(screen.getByText("Gérer skill.audit · version 2"));
    expect(screen.getAllByRole("button", { name: "Déprécier la version" })[0]).toBeDisabled();
    expect(screen.getAllByRole("button", { name: "Révoquer la version" })[0]).toBeDisabled();

    fireEvent.click(screen.getByText("Nouveau rôle"));
    expect(screen.getByRole("button", { name: "Créer le brouillon de rôle" })).toBeDisabled();

    fireEvent.click(screen.getByText("Nouvelle compétence"));
    expect(screen.getByRole("button", { name: "Créer le brouillon" })).toBeDisabled();
    expect(screen.getByLabelText("Consignes")).toBeDisabled();

    unmount();

    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <SkillDraftEditor
          draftId={DRAFT_ID}
          transport={transport}
          projectId={PROJECT_ID}
          onChange={vi.fn()}
        />
      </RuntimeContext.Provider>,
    );
    fireEvent.click(screen.getByText("Nouvelle compétence"));
    expect(screen.getByRole("button", { name: "Créer le brouillon" })).toBeDisabled();
  });
});

describe("UXP6-02 / UXP6-03 / UXP6-08 / UXP6-15 — Jetons CSS, contraste et cibles mobiles 44px", () => {
  it("remplace --ovpt-accent, --radius-sm et --color-danger-border et protège le TopBar mobile <= 640px", () => {
    expect(appCssRaw).not.toMatch(/\.persistent-workspace[\s\S]{0,600}var\(--ovpt-accent/);
    expect(appCssRaw).not.toContain("--radius-sm");
    expect(appCssRaw).toContain("color: var(--color-accent-border);");
    expect(appCssRaw).toContain("border-radius: var(--radius-control);");

    const editorCss = readFileSync(
      resolve(process.cwd(), "src/components/workflows/visualWorkflowEditor.css"),
      "utf8",
    );
    expect(editorCss).not.toContain("--color-danger-border");
    expect(editorCss).toContain("border-inline-start: 3px solid var(--color-danger);");

    const ui2026Css = readFileSync(resolve(process.cwd(), "src/styles/ui2026.css"), "utf8");
    const shellCss = readFileSync(resolve(process.cwd(), "src/styles/shell.css"), "utf8");
    expect(ui2026Css).toContain("@media (max-width: 640px)");
    expect(ui2026Css).toContain("min-inline-size: 44px;");
    expect(ui2026Css).toContain("min-width: 44px;");
    expect(ui2026Css).toContain("min-height: 44px;");
    expect(shellCss).toContain("min-width: 44px;");
    expect(shellCss).toContain("min-height: 44px;");
  });
});

describe("UXP6-04 — Synchronisation dynamique de initialSubView dans SettingsSpace", () => {
  it("met à jour la catégorie et sous-section quand initialSubView ou subViewRequest change après montage", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProviderProfiles: okQuery({ items: [] }),
        ReadGuardHealth: okQuery({
          guard_mode: "broker_only",
          health_status: "healthy",
          guard_mapping_profile: "unleash.guard_mapping.approval_v1",
          capabilities: [],
        }),
        ReadPolicySummary: okQuery({
          global_policy: { revision: 1, isolation_mode: "standard" },
          effective_isolation_mode: "standard",
          guard_mode: "broker_only",
          guard_configured: false,
        }),
        InspectRecovery: okQuery({ items: [] }),
        ListProjects: okQuery([]),
        ReadSettings: okQuery({ revision: 1, settings: {} }),
        GetDaemonStatus: okQuery({ mode: "ready", authority_generation: PROJECT_ID }),
        SearchEvents: okQuery({ items: [], next_cursor: null }),
      },
    });

    const { rerender } = render(
      <SettingsSpace transport={transport} initialSubView="profiles" subViewRequest={0} />,
    );
    expect(screen.getByRole("tab", { name: "Modèles IA" })).toHaveAttribute(
      "aria-selected",
      "true",
    );

    rerender(
      <SettingsSpace transport={transport} initialSubView="guard_isolation" subViewRequest={1} />,
    );
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: "Sécurité & Garde" })).toHaveAttribute(
        "aria-selected",
        "true",
      );
    });

    rerender(<SettingsSpace transport={transport} initialSubView="backups" subViewRequest={2} />);
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: "Système & Sauvegardes" })).toHaveAttribute(
        "aria-selected",
        "true",
      );
    });

    rerender(<SettingsSpace transport={transport} initialSubView="budgets" subViewRequest={3} />);
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: "Budgets & Capacité" })).toHaveAttribute(
        "aria-selected",
        "true",
      );
    });

    // Bascule manuelle vers Sécurité puis nouveau déclenchement sur la même vue initiale "budgets"
    await user.click(screen.getByRole("tab", { name: "Sécurité & Garde" }));
    expect(screen.getByRole("tab", { name: "Sécurité & Garde" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    rerender(<SettingsSpace transport={transport} initialSubView="budgets" subViewRequest={4} />);
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: "Budgets & Capacité" })).toHaveAttribute(
        "aria-selected",
        "true",
      );
    });
  });

  it("navigue vers Sécurité & Garde via la palette de commandes même déjà sur Paramètres > Modèles IA", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready", authority_generation: PROJECT_ID }),
        GetOverview: okQuery({ mode: "ready", projects_count: 1 }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]),
        ListProviderProfiles: okQuery({ items: [] }),
        ReadGuardHealth: okQuery({
          guard_mode: "broker_only",
          health_status: "healthy",
          guard_mapping_profile: "unleash.guard_mapping.approval_v1",
          capabilities: [],
        }),
        ReadPolicySummary: okQuery({
          global_policy: { revision: 1, isolation_mode: "standard" },
          effective_isolation_mode: "standard",
          guard_mode: "broker_only",
          guard_configured: false,
        }),
        InspectRecovery: okQuery({ items: [] }),
        ListAgents: okQuery([]),
        ListMissions: okQuery([]),
        ListGoals: okQuery([]),
        ListReports: okQuery([]),
        ListProcesses: okQuery([]),
        ListAlerts: okQuery([]),
        GetActivitySnapshot: okQuery({
          stream_id: STREAM_ID,
          sequence: 1,
          active_runs: 0,
          active_terminals: 0,
          unknown_outcome_actions: 0,
          recent_events: [],
        }),
        SearchEvents: okQuery({ items: [], next_cursor: null }),
      },
      stream: { cursor: { stream_id: STREAM_ID, sequence: 1 } },
    });

    render(<App transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Paramètres" }));
    expect(await screen.findByRole("tab", { name: "Modèles IA" })).toHaveAttribute(
      "aria-selected",
      "true",
    );

    await user.click(screen.getByRole("button", { name: /Palette de commandes/i }));
    await user.click(await screen.findByRole("button", { name: /Sécurité & approbations/i }));
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: "Sécurité & Garde" })).toHaveAttribute(
        "aria-selected",
        "true",
      );
    });
  });
});

describe("UXP6-05 — Fermeture Escape et clic extérieur du tiroir Inspecter la sélection", () => {
  it("ferme le tiroir sur Escape (avec retour focus) et sur pointerdown extérieur, sans fermer au clic intérieur", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready" }),
        GetOverview: okQuery({ mode: "ready", projects_count: 1 }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]),
        ListAgents: okQuery([]),
        ListMissions: okQuery([]),
        ListGoals: okQuery([]),
        ListReports: okQuery([]),
        ListProcesses: okQuery([]),
        ListAlerts: okQuery([]),
        GetActivitySnapshot: okQuery({
          stream_id: STREAM_ID,
          sequence: 1,
          active_runs: 0,
          active_terminals: 0,
          unknown_outcome_actions: 0,
          recent_events: [],
        }),
        SearchEvents: okQuery({ items: [], next_cursor: null }),
      },
      stream: { cursor: { stream_id: STREAM_ID, sequence: 1 } },
    });

    render(<App transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Activité et terminaux" }));

    const summary = await screen.findByText("Inspecter la sélection", { selector: "summary" });
    const details = summary.closest("details") as HTMLDetailsElement;
    expect(details.open).toBe(false);

    await user.click(summary);
    expect(details.open).toBe(true);

    // Clic à l'intérieur : reste ouvert
    fireEvent.pointerDown(screen.getByRole("heading", { name: "Inspecteur de détail" }));
    expect(details.open).toBe(true);

    // Touche Escape : ferme et rend le focus au summary
    fireEvent.keyDown(document, { key: "Escape" });
    expect(details.open).toBe(false);
    expect(summary).toHaveFocus();

    // Rouverture puis pointerdown extérieur : ferme
    await user.click(summary);
    expect(details.open).toBe(true);
    fireEvent.pointerDown(document.body);
    expect(details.open).toBe(false);
  });
});

describe("UXP6-06 / UXP6-14 / UXP6-15 — Localisation Sensitivity/event_type, Exécutions et useId", () => {
  it("traduit en français les 4 sensibilités et les types d’événements PascalCase dans formatEnumLabel", () => {
    expect(formatEnumLabel("public")).toBe("Publique");
    expect(formatEnumLabel("project")).toBe("Projet");
    expect(formatEnumLabel("confidential")).toBe("Confidentielle");
    expect(formatEnumLabel("restricted")).toBe("Restreinte");
    expect(formatEnumLabel("ProjectCreated")).toBe("Projet créé");
    expect(formatEnumLabel("ProjectRevised")).toBe("Projet mis à jour");
    expect(formatEnumLabel("WorkflowVersionPublished")).toBe("Version du workflow publiée");
    expect(formatEnumLabel("RunCreated")).toBe("Exécution préparée");
    expect(formatEnumLabel("RunStarted")).toBe("Exécution démarrée");
    expect(formatEnumLabel("RunCompleted")).toBe("Exécution terminée");
    expect(formatEnumLabel("RunFailed")).toBe("Exécution échouée");
    expect(formatEnumLabel("RunCancelled")).toBe("Exécution annulée");
    expect(formatEnumLabel("MissionCreated")).toBe("Mission créée");
    expect(formatEnumLabel("MissionCompleted")).toBe("Mission terminée");
    expect(formatEnumLabel("AgentCreated")).toBe("Agent créé");
    expect(formatEnumLabel("ActionAuthorized")).toBe("Action autorisée");
    expect(formatEnumLabel("ActionBlocked")).toBe("Action bloquée");
  });

  it("localise la sensibilité, le libellé Exécutions, le détail modal et génère des IDs uniques via useId", async () => {
    const user = userEvent.setup();
    const event: EventEnvelope = {
      event_id: "00000000-0000-4000-8000-000000000650",
      stream_id: STREAM_ID,
      sequence: 7,
      event_type: "WorkflowVersionPublished",
      schema_version: 1,
      occurred_at: "2026-12-26T12:00:00Z",
      recorded_at: "2026-12-26T12:00:00Z",
      project_id: PROJECT_ID,
      aggregate_id: VERSION_ID_7,
      aggregate_revision: 1,
      actor_ref: "user:louis",
      correlation_id: PROJECT_ID,
      command_id: PROJECT_ID,
      causation: { kind: "command", id: PROJECT_ID },
      payload_hash: DIGEST,
      payload: { summary: "Publication v7" },
      sensitivity: "confidential",
    };
    const transport = new FixtureTransport({
      queries: {
        GetActivitySnapshot: okQuery({
          stream_id: STREAM_ID,
          sequence: 7,
          active_runs: 2,
          active_terminals: 1,
          unknown_outcome_actions: 0,
          recent_events: [event],
        }),
        SearchEvents: okQuery({ items: [event], next_cursor: null }),
      },
      stream: { cursor: { stream_id: STREAM_ID, sequence: 7 } },
    });

    render(
      <>
        <TimelinePanel
          transport={transport}
          projectId={PROJECT_ID}
          selectedEventId={null}
          onSelectEvent={vi.fn()}
        />
        <TimelinePanel demoMode selectedEventId={null} onSelectEvent={vi.fn()} />
      </>,
    );

    expect(await screen.findByText("Confidentielle")).toBeVisible();
    expect(screen.getByText(/Exécutions : 2 · Terminaux : 1/)).toBeVisible();
    expect(screen.queryByText(/Runs : 2/)).toBeNull();

    const headings = screen.getAllByRole("heading", { level: 2 });
    expect(headings).toHaveLength(2);
    expect(headings[0]?.id).toBeTruthy();
    expect(headings[1]?.id).toBeTruthy();
    expect(headings[0]?.id).not.toBe(headings[1]?.id);

    await user.click(screen.getByTestId("structured-detail-open-event"));
    const modal = await screen.findByRole("dialog");
    expect(within(modal).getByText("Sensibilité : Confidentielle")).toBeVisible();
    expect(within(modal).getByText("Version du workflow publiée")).toBeVisible();
  });
});

describe("UXP6-07 & UXP6-10 & UXP6-14 — Import sans backticks, Enter/title et doublon d’entrée", () => {
  it("retire les backticks bruts dans le libellé d’import JSON de WorkflowScaleWorkbench", async () => {
    const user = userEvent.setup();
    render(
      <WorkflowScaleWorkbench
        definition={JSON.parse(SAMPLE_WORKFLOW_SOURCE) as Record<string, unknown>}
        sourceText={SAMPLE_WORKFLOW_SOURCE}
        onUpdateDocument={vi.fn()}
        onCloneWorkflow={vi.fn()}
        onImportWorkflowJson={vi.fn()}
        onDryRun={vi.fn()}
        dryRunReport={null}
        validationStatusLabel="À vérifier"
      />,
    );

    await user.click(screen.getByTestId("workflow-import-json-toggle"));
    const labelText = screen.getByText(
      "Importer une définition workflow JSON (unleash.workflow.v1.2)",
    );
    expect(labelText).toBeVisible();
    expect(labelText.textContent).not.toContain("`");
  });

  it("valide WorkflowTextField sur Entrée avec attribut title explicite et affiche un indice de clé dupliquée", async () => {
    const user = userEvent.setup();
    const onStepIdChange = vi.fn();
    render(
      <>
        <WorkflowTextField
          label="Identifiant de l’étape"
          commitOnBlur
          value="step.1"
          onChange={onStepIdChange}
        />
        <WorkflowInputFields
          value={{ source_csv: { source: "literal", value: "a.csv" } }}
          action
          suggestions={[]}
          onChange={vi.fn()}
        />
      </>,
    );

    const stepInput = screen.getByLabelText("Identifiant de l’étape");
    expect(stepInput).toHaveAttribute(
      "title",
      expect.stringContaining("Lettres minuscules, chiffres"),
    );

    // Valeur invalide + Enter -> bloquée
    await user.clear(stepInput);
    await user.type(stepInput, "INVALID SPACE{Enter}");
    expect(onStepIdChange).not.toHaveBeenCalled();

    // Valeur valide + Enter -> validée immédiatement
    await user.clear(stepInput);
    await user.type(stepInput, "etape.valide_2{Enter}");
    expect(onStepIdChange).toHaveBeenCalledWith("etape.valide_2");

    // Saisie d'une clé dupliquée -> bouton désactivé + indice visible
    const keyInput = screen.getByLabelText("Nom de la nouvelle entrée");
    await user.type(keyInput, "source_csv");
    expect(screen.getByRole("button", { name: "Ajouter l’entrée" })).toBeDisabled();
    expect(screen.getByText("Une entrée nommée « source_csv » existe déjà.")).toBeVisible();
  });
});

describe("UXP6-11 & RBH-014 — Navigation fléchée radiogroup et masquage étape 2 sur savedNotice", () => {
  it("assure la navigation fléchée et tabIndex itinérant dans WorkflowCreationWizard + masque étape 2 si validation échoue", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]),
      },
      commands: {
        CreateWorkflowDraft: (input) => okReceipt(input, 1, `workflow-draft:${input.aggregate_id}`),
        ValidateWorkflowDraft: () => Promise.reject(new Error("Validation impossible")),
      },
    });

    render(
      <WorkflowCreationWizard
        isOpen
        onClose={vi.fn()}
        transport={transport}
        initialProjectId={PROJECT_ID}
        onCreated={vi.fn()}
      />,
    );

    const radios = screen.getAllByRole("radio");
    expect(radios.length).toBeGreaterThan(2);
    expect(radios[0]).toHaveAttribute("tabindex", "0");
    expect(radios[1]).toHaveAttribute("tabindex", "-1");

    act(() => {
      radios[0]?.focus();
    });
    fireEvent.keyDown(radios[0] as HTMLElement, { key: "ArrowRight" });
    expect(radios[1]).toHaveAttribute("aria-checked", "true");
    expect(radios[1]).toHaveAttribute("tabindex", "0");
    expect(radios[0]).toHaveAttribute("tabindex", "-1");
    expect(radios[1]).toHaveFocus();

    fireEvent.keyDown(radios[1] as HTMLElement, { key: "ArrowLeft" });
    expect(radios[0]).toHaveAttribute("aria-checked", "true");
    expect(radios[0]).toHaveFocus();

    fireEvent.keyDown(radios[0] as HTMLElement, { key: "ArrowUp" });
    expect(radios[radios.length - 1]).toHaveAttribute("aria-checked", "true");
    expect(radios[radios.length - 1]).toHaveFocus();

    fireEvent.keyDown(radios[radios.length - 1] as HTMLElement, { key: "ArrowDown" });
    expect(radios[0]).toHaveAttribute("aria-checked", "true");
    expect(radios[0]).toHaveFocus();

    // Non-arrow key ignored cleanly
    fireEvent.keyDown(radios[0] as HTMLElement, { key: "Home" });
    expect(radios[0]).toHaveAttribute("aria-checked", "true");

    // RBH-014 : étape 2 masquée dès que savedNotice est affiché après échec ValidateWorkflowDraft
    fireEvent.click(screen.getByTestId("workflow-wizard-next"));
    expect(screen.getByLabelText("Nom du workflow")).toBeVisible();
    fireEvent.click(screen.getByTestId("workflow-wizard-save"));

    await waitFor(() => {
      expect(screen.getByRole("alert")).toHaveTextContent(/Validation impossible/);
    });
    expect(screen.queryByLabelText("Nom du workflow")).toBeNull();
    expect(screen.queryByLabelText("Objectif")).toBeNull();
    expect(screen.getByRole("button", { name: "Ouvrir le brouillon enregistré" })).toBeVisible();
  });

  it("assure la navigation fléchée et tabIndex itinérant dans ProviderSetupWizard y compris après filtrage de famille", () => {
    const transport = new FixtureTransport({});
    render(
      <RuntimeContext.Provider value={makeRuntime({ remoteSession: null })}>
        <ProviderSetupWizard
          isOpen
          onClose={vi.fn()}
          transport={transport}
          scope={null}
          onSaved={vi.fn()}
        />
      </RuntimeContext.Provider>,
    );

    const radios = screen.getAllByRole("radio");
    expect(radios.length).toBeGreaterThan(2);
    expect(radios.filter((r) => r.getAttribute("tabindex") === "0")).toHaveLength(1);

    act(() => {
      radios[0]?.focus();
    });
    fireEvent.keyDown(radios[0] as HTMLElement, { key: "ArrowRight" });
    expect(radios[1]).toHaveAttribute("aria-checked", "true");
    expect(radios[1]).toHaveFocus();

    fireEvent.keyDown(radios[1] as HTMLElement, { key: "ArrowLeft" });
    expect(radios[0]).toHaveAttribute("aria-checked", "true");
    expect(radios[0]).toHaveFocus();

    // Filtrage vers "Cloud chiffré" (masque le preset local actif) : le 1er radio visible garde tabIndex=0
    fireEvent.click(screen.getByRole("button", { name: "Cloud chiffré" }));
    const cloudRadios = screen.getAllByRole("radio");
    expect(cloudRadios.length).toBeGreaterThan(0);
    expect(cloudRadios[0]).toHaveAttribute("tabindex", "0");
    fireEvent.keyDown(cloudRadios[0] as HTMLElement, { key: "ArrowDown" });
    expect(cloudRadios[1] ?? cloudRadios[0]).toHaveAttribute("aria-checked", "true");
    fireEvent.keyDown((cloudRadios[1] ?? cloudRadios[0]) as HTMLElement, { key: "ArrowUp" });
    expect(cloudRadios[0]).toHaveAttribute("aria-checked", "true");
    fireEvent.keyDown(cloudRadios[0] as HTMLElement, { key: "Home" });
    expect(cloudRadios[0]).toHaveAttribute("aria-checked", "true");
  });
});

describe("UXP6-09 & RBH-015 & RBH-016 & RBH-017 — WorkflowDraftsSection fiabilité R5", () => {
  it("UXP6-09 & RBH-017 : affiche un état vide sur filtre sans résultat et réinitialise le graphe sur id logique absent", async () => {
    const user = userEvent.setup();
    const published = {
      workflow_id: "wf.recueil",
      workflow_version_id: VERSION_ID_7,
      status: "published",
      version: 7,
      digest: DIGEST,
    };
    const transport = new FixtureTransport({
      queries: {
        ListWorkflows: ({ payload }) =>
          okQuery({ items: payload.visibility === "draft" ? [] : [published] }),
        ListRuns: okQuery({ items: [] }),
        SearchRoles: okQuery({ items: [] }),
        GetWorkflowVersion: okQuery({ workflow_version_id: VERSION_ID_7 }),
      },
    });

    const renderWithTarget = (target: NavigationTarget) => (
      <NavigationTargetContext.Provider value={target}>
        <WorkflowDraftsSection
          transport={transport}
          projectId={PROJECT_ID}
          onNavigateRuns={vi.fn()}
        />
      </NavigationTargetContext.Provider>
    );

    const { rerender } = render(
      renderWithTarget({ kind: "workflow", id: "wf.recueil", projectId: PROJECT_ID, nonce: 1 }),
    );
    expect(await screen.findByRole("button", { name: "Masquer le graphe" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );

    // RBH-017 : navigation vers un id logique introuvable ferme la sélection précédente + bandeau
    rerender(
      renderWithTarget({ kind: "workflow", id: "wf.inexistant", projectId: PROJECT_ID, nonce: 2 }),
    );
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: "Masquer le graphe" })).toBeNull();
    });
    expect(screen.getByText("La version demandée ne figure pas dans le catalogue.")).toBeVisible();

    // UXP6-09 : filtre vide explicite quand aucun résultat ne correspond
    const search = screen.getByLabelText("Rechercher une version publiée");
    await user.clear(search);
    await user.type(search, "zzz-introuvable");
    expect(screen.getByText("Aucune version publiée ne correspond à ce filtre.")).toBeVisible();
  });

  it("RBH-015 & RBH-016 : Continuer vers la vérification crée un brouillon neuf (CreateWorkflowDraft) et NormalizeWorkflowDraft lit latestDraftIdRef", async () => {
    const user = userEvent.setup();
    let createdAggregateId = "";
    const transport = new FixtureTransport({
      queries: {
        ListWorkflows: okQuery({ items: [] }),
        ListRuns: okQuery({ items: [] }),
        SearchRoles: okQuery({ items: [] }),
        GetWorkflowDraft: ({ payload }) =>
          okQuery({
            project_id: PROJECT_ID,
            draft_id: payload.draft_id,
            revision: 2,
            text: SAMPLE_WORKFLOW_SOURCE,
          }),
        GetWorkflowSimulation: ({ payload }) =>
          okQuery({
            simulation_id: payload.draft_id,
            result_status: "completed",
            explored_paths_count: 1,
            max_paths: 8,
            trace: { steps: [{ node_id: "root" }] },
          }),
      },
      commands: {
        CreateWorkflowDraft: (input) => {
          createdAggregateId = input.aggregate_id;
          return okReceipt(input, 1, `workflow-draft:${input.aggregate_id}`);
        },
        NormalizeWorkflowDraft: (input) =>
          okReceipt(input, 2, `workflow-draft:${input.aggregate_id}`),
      },
    });

    // Charge un preset sans projet -> stage="graph" avec draftRevision=0 et dirty=true
    const { rerender } = render(
      <WorkflowDraftsSection transport={transport} projectId={null} onNavigateRuns={vi.fn()} />,
    );
    await user.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));
    expect(await screen.findByLabelText("Titre du workflow")).toBeVisible();

    // Sélectionne ensuite un projet et clique « Continuer vers la vérification »
    rerender(
      <WorkflowDraftsSection
        transport={transport}
        projectId={PROJECT_ID}
        onNavigateRuns={vi.fn()}
      />,
    );
    await user.click(screen.getByRole("button", { name: "Continuer vers la vérification" }));

    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);
    });
    expect(transport.commands("SaveWorkflowDraft")).toHaveLength(0);
    expect(await screen.findByRole("button", { name: "Valider brouillon" })).toBeVisible();

    // Vérifie que NormalizeWorkflowDraft relit bien le draftId courant (latestDraftIdRef)
    fireEvent.click(screen.getByText("Édition avancée et contrôle des exécutions"));
    await user.click(screen.getByRole("button", { name: "Normaliser le brouillon" }));
    await waitFor(() => {
      expect(transport.queries("GetWorkflowDraft")).toHaveLength(1);
    });
    expect(transport.queries("GetWorkflowDraft")[0]?.request.payload.draft_id).toBe(
      createdAggregateId,
    );
  });
});

// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { CommandPalette } from "../components/CommandPalette";
import { ProjectContext } from "../ipc/projectContext";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import type { QueryResponse } from "../ipc/types";
import { WorkflowsSpace } from "../spaces/WorkflowsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

function queryResp(result: unknown): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    watermark: { stream_id: "00000000-0000-4000-8000-000000000002", sequence: 1 },
    result,
  };
}

function makeReadOnlyRuntime(): RuntimeContextValue {
  return {
    runtimeMode: "web",
    remoteSession: {
      auth_mode: "oidc",
      authenticated: true,
      actor_label: "oidc:viewer-1",
      display_name: "Claire Lectrice",
      read_only: true,
      csrf_token: "csrf-ro",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: {
        secret_write_only: false,
        remote_oauth: false,
      },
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
  };
}

describe("HYP-UNL-043 — secondary mutation controls disabled for read-only viewer sessions", () => {
  it("omits mutation shortcuts in CommandPalette while keeping read destinations", () => {
    render(
      <CommandPalette
        theme="light"
        readOnly
        selectSpace={vi.fn()}
        closePalette={vi.fn()}
        onCreate={vi.fn()}
        onSwitchModel={vi.fn()}
        onAddProvider={vi.fn()}
        onCreateWorkflow={vi.fn()}
        onOpenSecurityGuard={vi.fn()}
        onOpenDiffTerminal={vi.fn()}
      />,
    );

    expect(screen.queryByTestId("command-palette-model-switch")).toBeNull();
    expect(screen.queryByText("Ajouter un fournisseur IA")).toBeNull();
    expect(screen.queryByText("Nouveau workflow guidé")).toBeNull();
    expect(screen.getByText("Ouvrir Diff & Terminal")).toBeInTheDocument();
    expect(screen.getByText("Sécurité & approbations")).toBeInTheDocument();
  });

  it("disables the workflow creation trigger and omits empty-state CTA in WorkflowsSpace for read-only sessions", async () => {
    const projectId = "00000000-0000-4000-8000-000000000058";
    const transport = new FixtureTransport({
      queries: {
        ListRuns: () =>
          queryResp({
            project_id: projectId,
            coverage: { status: "complete" },
            items: [],
            next_cursor: null,
          }),
        ListProjects: () =>
          queryResp({ items: [{ project_id: projectId, name: "Astérive", state: "active" }] }),
      },
    });
    render(
      <RuntimeContext.Provider value={makeReadOnlyRuntime()}>
        <ProjectContext.Provider value={{ projectId, setProjectId: vi.fn(), workspace: null }}>
          <WorkflowsSpace transport={transport} daemonReady />
        </ProjectContext.Provider>
      </RuntimeContext.Provider>,
    );

    const button = screen.getByTestId("workflow-wizard-open");
    expect(button).toBeDisabled();
    expect(await screen.findByText("Aucune exécution sur cette page.")).toBeVisible();
    // M58 UX fix: empty-state CTA button inside WorkflowRunPanel must also be omitted in read-only mode
    expect(screen.queryByRole("button", { name: "Créer un workflow guidé" })).toBeNull();
  });
});

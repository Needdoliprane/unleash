// SPDX-License-Identifier: Apache-2.0

import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { PersistentWorkspaceBanner } from "../components/PersistentWorkspaceBanner";
import { TopBar } from "../components/TopBar";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import {
  formatReadableWorkspaceLabel,
  parseWebAuthStatus,
  type DataWorkspaceScopeStatus,
  type PersistentWorkspaceStatus,
  type WebAuthStatus,
} from "../ipc/webBridge";
import type { TransportAdapter } from "../ipc/types";
import { GuardSettings } from "../spaces/settings/GuardSettings";

const WS_B_UUID = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

function makeDataWorkspaceScope(
  overrides: Partial<DataWorkspaceScopeStatus> = {},
): DataWorkspaceScopeStatus {
  return {
    workspace_id: WS_B_UUID,
    slug: "ws-rh",
    label: "Ressources Humaines",
    allow_public_workspace_read: true,
    confined: true,
    authorized_workspaces: [],
    ...overrides,
  };
}

function makeRuntime(scope: DataWorkspaceScopeStatus | null): RuntimeContextValue {
  return {
    runtimeMode: "web",
    remoteSession: null,
    persistentWorkspace: null,
    dataWorkspaceScope: scope,
    scribePublicUrl: null,
    allowLocalApiKeys: false,
    hasNativeSecretChannel: false,
    hasAifmConfigured: true,
    localOnlyEnforced: false,
    sseConnected: true,
    openProviderWizard: () => {},
    openWorkflowWizard: () => {},
    openQuickModelSwitch: () => {},
    openSecurityGuard: () => {},
    openDiffWorkspace: () => {},
    openTerminalActivity: () => {},
  };
}

describe("Mandat 55 — Périmètre Workspace métier (UI Web confinée & OIDC)", () => {
  it("parse data_workspace_scope et n'expose jamais un UUID brut à la place du nom humain", () => {
    expect(formatReadableWorkspaceLabel(WS_B_UUID, "ws-rh")).toBe("RH");
    expect(formatReadableWorkspaceLabel(WS_B_UUID, WS_B_UUID)).toBe("Workspace actif");
    expect(formatReadableWorkspaceLabel("Ressources Humaines", "ws-rh")).toBe(
      "Ressources Humaines",
    );

    const parsed = parseWebAuthStatus({
      auth_mode: "persistent_confined_ui",
      authenticated: true,
      actor_label: "aiguard:user-w",
      csrf_token: "csrf-1",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
      data_workspace_scope: {
        workspace_id: WS_B_UUID,
        slug: "ws-rh",
        label: WS_B_UUID,
        allow_public_workspace_read: true,
        confined: true,
        authorized_workspaces: [],
      },
    });
    expect(parsed?.data_workspace_scope?.label).toBe("RH");
    expect(parsed?.data_workspace_scope?.label).not.toContain(WS_B_UUID);
  });

  it("affiche le badge « Workspace : Ressources Humaines » et l'infobulle explicite dans PersistentWorkspaceBanner sans UUID brut", () => {
    const ws: PersistentWorkspaceStatus = {
      workspace_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
      tenant_id: "11111111-1111-4111-8111-111111111111",
      label: "Atelier Persistant W",
      return_url: "https://hector.qa.k8s.home.arpa/workspaces",
      guardport_mode: "required_fail_closed",
      c14_relay_configured: true,
      model_profile_id: "c14-sovereign",
      allow_local_api_keys: false,
      data_workspace_id: WS_B_UUID,
      data_workspace_slug: "ws-rh",
      data_workspace_label: "Ressources Humaines",
      allow_public_workspace_read: true,
    };
    render(
      <PersistentWorkspaceBanner
        workspace={ws}
        dataWorkspaceScope={makeDataWorkspaceScope()}
        connected={true}
      />,
    );

    const badge = screen.getByTestId("data-workspace-scope-badge");
    expect(badge.textContent).toContain("Workspace : Ressources Humaines");
    expect(badge.textContent).not.toContain(WS_B_UUID);
    expect(badge.getAttribute("title")).toBe("Confiné à ce workspace (+ Commun en lecture)");
  });

  it("affiche le badge Workspace dans TopBar en mode Web autonome OIDC", () => {
    const oidcSession: WebAuthStatus = {
      auth_mode: "oidc",
      authenticated: true,
      actor_label: "oidc:user-w",
      display_name: "Utilisateur W",
      csrf_token: "csrf-oidc",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
      data_workspace_scope: {
        workspace_id: null,
        slug: "ws-rh",
        label: "RH",
        allow_public_workspace_read: true,
        confined: false,
        authorized_workspaces: ["ws-rh", "public"],
      },
    };
    render(
      <TopBar
        projects={[]}
        workspaces={[]}
        projectId={null}
        workspace={null}
        onSelect={() => {}}
        onCreate={() => {}}
        onMenu={() => {}}
        navExpanded={false}
        onPalette={() => {}}
        theme="light"
        onTheme={() => {}}
        status="Connecté"
        statusClass="status-ok"
        diagnostics={null}
        projectsError={false}
        workspacesError={false}
        liveStatus=""
        remoteSession={oidcSession}
      />,
    );

    const badge = screen.getByTestId("data-workspace-scope-badge");
    expect(badge.textContent).toContain("Workspace : RH");
    expect(badge.getAttribute("title")).toBe("Périmètre actif (+ Commun en lecture)");
  });

  it("affiche le workspace lisible dans la file d'approbations GuardPort", async () => {
    const executeQuery = vi.fn((op: string) => {
      if (op === "GetDaemonStatus") {
        return Promise.resolve({
          result: {
            authority_generation: "11111111-1111-4111-8111-111111111111",
            mode: "running",
          },
        });
      }
      if (op === "ListProjects") {
        return Promise.resolve({ result: { projects: [] } });
      }
      if (op === "ReadGuardHealth") {
        return Promise.resolve({ result: { guard_mode: "guard_required", status: "healthy" } });
      }
      if (op === "ReadPolicySummary") {
        return Promise.resolve({
          result: {
            effective_isolation_mode: "strict",
            active_suspensions_count: 0,
            active_revocations_count: 0,
            guard_config: {
              guard_mode: "guard_required",
              endpoint: "https://ai-guard.internal",
              transport: "https_mtls",
              guard_mapping_profile: "unleash.guard_mapping.approval_v1",
              revision: 1,
            },
          },
        });
      }
      if (op === "GetSecretReferenceStatus") {
        return Promise.resolve({ result: { items: [] } });
      }
      if (op === "InspectRecovery") {
        return Promise.resolve({
          result: {
            items: [
              {
                action_id: "22222222-2222-4222-8222-222222222222",
                state: "approval_required",
                classification: "external_effect",
                reason: "Publication ERP",
                command_summary: "erp.order_calibration",
                revision: 1,
              },
            ],
          },
        });
      }
      return Promise.resolve({ result: {} });
    });

    const transport: TransportAdapter = {
      executeQuery: executeQuery as unknown as TransportAdapter["executeQuery"],
      submitCommand: vi.fn(),
      subscribeEvents: vi.fn(),
      renderMarkdownAst: vi.fn(),
      listExposedOperations: vi.fn(() => Promise.resolve([])),
    };

    render(
      <RuntimeContext.Provider value={makeRuntime(makeDataWorkspaceScope())}>
        <GuardSettings transport={transport} />
      </RuntimeContext.Provider>,
    );

    await waitFor(() => {
      const badge = screen.getByTestId("guard-approval-workspace-badge");
      expect(badge.textContent).toContain("Workspace : Ressources Humaines");
      expect(badge.textContent).not.toContain(WS_B_UUID);
      expect(screen.getByText(/Effet externe/)).toBeTruthy();
    });

    // UX-M58-06 : dans le panneau d'examen de décision, le workspace concerné doit aussi être rappelé lisiblement
    fireEvent.click(screen.getByRole("button", { name: "Examiner" }));
    await waitFor(() => {
      const examineWorkspace = screen.getByTestId("approval-examine-workspace");
      expect(examineWorkspace.textContent).toContain("Ressources Humaines");
      expect(examineWorkspace.textContent).not.toContain(WS_B_UUID);
      expect(examineWorkspace.getAttribute("title")).toBe(
        "Confiné à ce workspace (+ Commun en lecture)",
      );
    });
  });
});

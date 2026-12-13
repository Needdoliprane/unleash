// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { CommandPalette } from "../components/CommandPalette";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import { WorkflowsSpace } from "../spaces/WorkflowsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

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

  it("disables the workflow creation trigger in WorkflowsSpace for read-only sessions", () => {
    render(
      <RuntimeContext.Provider value={makeReadOnlyRuntime()}>
        <WorkflowsSpace transport={new FixtureTransport()} demoMode />
      </RuntimeContext.Provider>,
    );

    const button = screen.getByTestId("workflow-wizard-open");
    expect(button).toBeDisabled();
  });
});

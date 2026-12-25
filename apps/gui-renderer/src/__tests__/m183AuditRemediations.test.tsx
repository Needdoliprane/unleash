// SPDX-License-Identifier: Apache-2.0

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CommandPalette } from "../components/CommandPalette";
import { CloudProviderProfileForm } from "../components/CloudProviderProfileForm";
import { HomeDiagnosticsContents } from "../components/HomeDiagnosticsContents";
import { InspectorPanel } from "../components/InspectorPanel";
import { PersistentWorkspaceBanner } from "../components/PersistentWorkspaceBanner";
import { RemoteAuthGate } from "../components/RemoteAuthGate";
import { TopBar } from "../components/TopBar";
import { Drawer } from "../components/ui/Drawer";
import { GlobalHealthPill } from "../components/ui/GlobalHealthPill";
import { ToastProvider } from "../components/ui/ToastProvider";
import { WorkflowCreationWizard } from "../components/wizards/WorkflowCreationWizard";
import { ProviderSetupWizard } from "../components/wizards/ProviderSetupWizard";
import { RemoteAccessWizard } from "../components/wizards/RemoteAccessWizard";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import type {
  CommandReceipt,
  GuiCommandInput,
  GuiQueryInput,
  OperationName,
  QueryResponse,
  TransportAdapter,
} from "../ipc/types";
import { createWebTransportAdapter, type WebAuthStatus } from "../ipc/webBridge";
import { GuardSettings } from "../spaces/settings/GuardSettings";
import { MaintenanceSettings } from "../spaces/settings/MaintenanceSettings";
import { BackupsPanel } from "../spaces/terminals/BackupsPanel";
import { SkillDraftEditor } from "../spaces/SkillDraftEditor";

afterEach(() => {
  cleanup();
});

function queryResp(result: unknown): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    watermark: { stream_id: "00000000-0000-4000-8000-000000000002", sequence: 1 },
    result,
  };
}

function cmdReceipt(req: GuiCommandInput): CommandReceipt {
  return {
    command_id: req.command_id,
    receipt_id: "11111111-1111-4111-8111-111111111111",
    aggregate_id: req.aggregate_id,
    new_revision: req.expected_revision + 1,
    state: "completed",
    result_ref: null,
    accepted_at: "2026-12-24T12:00:00Z",
    operation_id: "00000000-0000-4000-8000-000000000003",
    event_cursor: { stream_id: "00000000-0000-4000-8000-000000000002", sequence: 2 },
  };
}

function makeRuntime(overrides: Partial<RuntimeContextValue> = {}): RuntimeContextValue {
  return {
    runtimeMode: "web",
    remoteSession: null,
    persistentWorkspace: null,
    dataWorkspaceScope: null,
    scribePublicUrl: null,
    allowLocalApiKeys: true,
    hasNativeSecretChannel: false,
    hasAifmConfigured: false,
    localOnlyEnforced: false,
    openrouterFreeOnly: false,
    sseConnected: true,
    openProviderWizard: vi.fn(),
    openProviderSettings: vi.fn(),
    openWorkflowWizard: vi.fn(),
    openQuickModelSwitch: vi.fn(),
    openSecurityGuard: vi.fn(),
    openDiffWorkspace: vi.fn(),
    openTerminalActivity: vi.fn(),
    ...overrides,
  };
}

function makeStubTransport(
  handlers: {
    query?: (op: OperationName, req: GuiQueryInput) => Promise<QueryResponse>;
    command?: (op: OperationName, req: GuiCommandInput) => Promise<CommandReceipt>;
  } = {},
): {
  transport: TransportAdapter;
  executeQueryMock: ReturnType<typeof vi.fn>;
  submitCommandMock: ReturnType<typeof vi.fn>;
} {
  const executeQueryMock = vi.fn((op: OperationName, req: GuiQueryInput) =>
    handlers.query ? handlers.query(op, req) : Promise.resolve(queryResp({})),
  );
  const submitCommandMock = vi.fn((op: OperationName, req: GuiCommandInput) =>
    handlers.command ? handlers.command(op, req) : Promise.resolve(cmdReceipt(req)),
  );
  const transport: TransportAdapter = {
    executeQuery: executeQueryMock,
    submitCommand: submitCommandMock,
    subscribeEvents: vi.fn(() =>
      Promise.resolve({
        cursor: { stream_id: "00000000-0000-4000-8000-000000000001", sequence: 0 },
        close: vi.fn(),
      }),
    ),
    renderMarkdownAst: vi.fn(() =>
      Promise.resolve({
        blocks: [],
        truncated: false,
        total_nodes: 0,
        blocked_raw_html_count: 0,
        blocked_url_count: 0,
      }),
    ),
    listExposedOperations: vi.fn(() => Promise.resolve([])),
  };
  return { transport, executeQueryMock, submitCommandMock };
}

function requestUrl(input: RequestInfo | URL): string {
  if (typeof input === "string") return input;
  if (input instanceof URL) return input.toString();
  return input.url;
}

describe("M183 Audit Remediations (RED -> GREEN)", () => {
  it("AUD-P5-UNLEASH-001 & 003: CloudProviderProfileForm hides external cloud providers in Airgap and blocks non-:free OpenRouter when openrouterFreeOnly=true", () => {
    const { transport, submitCommandMock } = makeStubTransport();
    transport.completeNativeSecretImport = vi.fn(() =>
      Promise.resolve({
        import_session_id: "imp-1",
        secret_ref_id: "sec-1",
        state: "completed" as const,
        byte_length_accepted: 32,
      }),
    );

    const { rerender } = render(
      <RuntimeContext.Provider value={makeRuntime({ localOnlyEnforced: true })}>
        <CloudProviderProfileForm
          transport={transport}
          scope={null}
          onSaved={vi.fn()}
          suggestedModels={[]}
        />
      </RuntimeContext.Provider>,
    );
    const airgapSelect = screen.getByLabelText<HTMLSelectElement>("Fournisseur");
    const airgapOptions = Array.from(airgapSelect.options).map((o) => o.value);
    expect(airgapOptions).not.toContain("openai");
    expect(airgapOptions).not.toContain("anthropic");
    expect(airgapOptions).not.toContain("openrouter");

    rerender(
      <RuntimeContext.Provider
        value={makeRuntime({ localOnlyEnforced: false, openrouterFreeOnly: true })}
      >
        <CloudProviderProfileForm
          transport={transport}
          scope={null}
          onSaved={vi.fn()}
          suggestedModels={[]}
        />
      </RuntimeContext.Provider>,
    );
    const providerSelect = screen.getByLabelText<HTMLSelectElement>("Fournisseur");
    fireEvent.change(providerSelect, { target: { value: "openrouter" } });
    const modelInput = screen.getByRole("combobox", { name: "Modèle" });
    fireEvent.change(modelInput, { target: { value: "openai/gpt-6-luna" } });
    const form = providerSelect.closest("form");
    expect(form).not.toBeNull();
    if (form) fireEvent.submit(form);
    expect(screen.getByText(/Politique OPENROUTER_FREE_ONLY active/i)).toBeTruthy();
    expect(submitCommandMock).not.toHaveBeenCalled();
  });

  it("AUD-P5-UNLEASH-002 & 029: webBridge sends X-Unleash-Workspace and TopBar exposes workspace switcher", async () => {
    const fetchSpy = vi.fn((_input: RequestInfo | URL, init?: RequestInit) => {
      const headers = new Headers(init?.headers);
      expect(headers.get("X-Unleash-Workspace")).toBe("ws-beta");
      return Promise.resolve(
        new Response(JSON.stringify(queryResp({ projects: [] })), {
          status: 200,
          headers: { "content-type": "application/json" },
        }),
      );
    });
    const web = createWebTransportAdapter({
      baseUrl: "https://unleash.dev.k8s.home.arpa",
      fetchImpl: fetchSpy as unknown as typeof fetch,
      getCsrfToken: () => "csrf-test",
    });
    web.setActiveWorkspace?.("ws-beta");
    await web.executeQuery("ListProjects", { project_id: null, payload: {} });
    expect(fetchSpy).toHaveBeenCalledTimes(1);

    const onSelectDataWorkspace = vi.fn();
    const session: WebAuthStatus = {
      auth_mode: "oidc",
      authenticated: true,
      actor_label: "oidc:op",
      csrf_token: "csrf-test",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
      data_workspace_scope: {
        workspace_id: "ws-1",
        slug: "ws-alpha",
        label: "Alpha",
        allow_public_workspace_read: true,
        confined: false,
        authorized_workspaces: ["ws-alpha", "ws-beta"],
      },
    };
    render(
      <TopBar
        projects={[]}
        workspaces={[]}
        projectId={null}
        workspace={null}
        onSelect={vi.fn()}
        onCreate={vi.fn()}
        onMenu={vi.fn()}
        navExpanded={false}
        onPalette={vi.fn()}
        theme="light"
        onTheme={vi.fn()}
        status="Connecté"
        statusClass="badge badge-success"
        diagnostics={null}
        projectsError={false}
        workspacesError={false}
        liveStatus=""
        remoteSession={session}
        activeDataWorkspace="ws-alpha"
        onSelectDataWorkspace={onSelectDataWorkspace}
      />,
    );
    const select = screen.getByTestId<HTMLSelectElement>("data-workspace-scope-select");
    fireEvent.change(select, { target: { value: "ws-beta" } });
    expect(onSelectDataWorkspace).toHaveBeenCalledWith("ws-beta");
  });

  it("AUD-P5-UNLEASH-004 & 022: WorkflowCreationWizard does not offer misleading local_only option and surfaces ValidateWorkflowDraft errors", async () => {
    const { transport } = makeStubTransport({
      query: (op) => {
        if (op === "ListProjects") {
          return Promise.resolve(
            queryResp({
              items: [
                {
                  project_id: "11111111-1111-4111-8111-111111111111",
                  name: "Atlas",
                  state: "active",
                },
              ],
            }),
          );
        }
        return Promise.resolve(queryResp({}));
      },
      command: (op, req) => {
        if (op === "ValidateWorkflowDraft") {
          return Promise.reject(new Error("Validation refusée par le daemon"));
        }
        return Promise.resolve(cmdReceipt(req));
      },
    });
    const onClose = vi.fn();
    render(
      <RuntimeContext.Provider value={makeRuntime({ localOnlyEnforced: true })}>
        <WorkflowCreationWizard
          isOpen
          onClose={onClose}
          transport={transport}
          initialProjectId="11111111-1111-4111-8111-111111111111"
          onCreated={vi.fn()}
        />
      </RuntimeContext.Provider>,
    );
    fireEvent.click(screen.getByRole("button", { name: /Continuer/i }));
    expect(screen.queryByText(/Modèle local uniquement/i)).toBeNull();
    fireEvent.click(
      screen.getByRole("button", { name: /Enregistrer et ouvrir|Créer le brouillon/i }),
    );
    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toMatch(/Validation refusée par le daemon/i);
    });
    expect(onClose).not.toHaveBeenCalled();
  });

  it("AUD-P5-UNLEASH-009: GuardSettings SuspendSubject sends subject_kind and expectedRevision=0", async () => {
    const submitted: Array<{ op: OperationName; req: GuiCommandInput }> = [];
    const { transport } = makeStubTransport({
      query: (op) => {
        if (op === "ReadPolicySummary") {
          return Promise.resolve(
            queryResp({
              global_policy: { revision: 1, isolation_mode: "standard" },
              effective_isolation_mode: "standard",
              guard_mode: "broker_only",
              guard_configured: false,
            }),
          );
        }
        return Promise.resolve(
          queryResp({ items: [], approvals: [], suspensions: [], revocations: [] }),
        );
      },
      command: (op, req) => {
        submitted.push({ op, req });
        return Promise.resolve(cmdReceipt(req));
      },
    });

    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <GuardSettings transport={transport} />
      </RuntimeContext.Provider>,
    );
    fireEvent.click(screen.getByText(/Suspension d’un sujet/i));
    const kindSelect = await screen.findByLabelText("Type de sujet à suspendre");
    fireEvent.change(kindSelect, { target: { value: "provider_account" } });
    const subjectInput = screen.getByLabelText(/Identifiant du sujet/i);
    fireEvent.change(subjectInput, {
      target: { value: "33333333-3333-4333-8333-333333333333" },
    });
    fireEvent.click(screen.getByRole("button", { name: /Suspendre le sujet/i }));

    await waitFor(() => {
      const suspend = submitted.find((entry) => entry.op === "SuspendSubject");
      expect(suspend).toBeDefined();
      expect(suspend?.req.expected_revision).toBe(0);
      expect(suspend?.req.payload.subject_kind).toBe("provider_account");
    });
  });

  it("AUD-P5-UNLEASH-011 & 021: readOnlySession disables mutative controls across Maintenance & Backups panels", () => {
    const { transport } = makeStubTransport();
    const readOnlySession: WebAuthStatus = {
      auth_mode: "oidc",
      authenticated: true,
      actor_label: "oidc:viewer",
      read_only: true,
      csrf_token: "csrf-test",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
    };

    render(
      <RuntimeContext.Provider value={makeRuntime({ remoteSession: readOnlySession })}>
        <MaintenanceSettings
          transport={transport}
          projectId="11111111-1111-4111-8111-111111111111"
        />
        <BackupsPanel transport={transport} daemonReady />
      </RuntimeContext.Provider>,
    );

    const rebuildBtn = screen.getByRole<HTMLButtonElement>("button", {
      name: /Reconstruire l’index/i,
    });
    const backupBtn = screen.getByRole<HTMLButtonElement>("button", {
      name: /Créer une sauvegarde/i,
    });
    expect(rebuildBtn.disabled).toBe(true);
    expect(backupBtn.disabled).toBe(true);
  });

  it("AUD-P5-UNLEASH-012 & 028: GlobalHealthPill fails closed on ReadGuardHealth error, probes before open, and Gérer calls openProviderSettings", async () => {
    const openProviderSettings = vi.fn();
    const openProviderWizard = vi.fn();
    const { transport } = makeStubTransport({
      query: (op) => {
        if (op === "ReadGuardHealth") {
          return Promise.reject(new Error("AI-Guard injoignable"));
        }
        if (op === "ListProviderProfiles") {
          return Promise.resolve(
            queryResp({
              profiles: [
                {
                  profile_id: "11111111-1111-4111-8111-111111111111",
                  profile_version: 1,
                  profile_version_ref: "provider:global:11111111-1111-4111-8111-111111111111@1",
                  provider_kind: "ollama",
                  model: "nemotron",
                  qualification: "qualified",
                  subject_status: "active",
                  data_locality: "local_only",
                  placement_class: "local_loopback",
                },
              ],
              next_after_profile_id: null,
            }),
          );
        }
        return Promise.resolve(queryResp({ approvals: [], unknown_outcomes: [] }));
      },
    });

    render(
      <RuntimeContext.Provider value={makeRuntime({ openProviderSettings, openProviderWizard })}>
        <GlobalHealthPill
          transport={transport}
          connectionState="connected"
          enabled
          refreshSignal={0}
        />
        <PersistentWorkspaceBanner
          workspace={{
            workspace_id: "ws-1",
            tenant_id: "t-1",
            label: "Atelier",
            return_url: null,
            guardport_mode: "guard_required",
            c14_relay_configured: true,
            model_profile_id: null,
            allow_local_api_keys: false,
          }}
          connected
          guardHealthStatus="unavailable"
        />
      </RuntimeContext.Provider>,
    );

    const pill = screen.getByTestId("global-health-pill");
    await waitFor(() => {
      expect(["warn", "error"]).toContain(pill.getAttribute("data-tone"));
    });
    const guardPill = screen.getByTestId("persistent-workspace-guard-pill");
    expect(guardPill.getAttribute("data-guard-health")).toBe("unavailable");
    expect(guardPill.className).not.toContain("persistent-workspace-pill-ok");

    fireEvent.click(pill);
    expect(screen.getByTestId("global-health-status-guard").textContent).toMatch(/indisponible/i);
    fireEvent.click(screen.getByRole("button", { name: "Gérer" }));
    expect(openProviderSettings).toHaveBeenCalledTimes(1);
    expect(openProviderWizard).not.toHaveBeenCalled();
  });

  it("AUD-P5-UNLEASH-018: SkillDraftEditor queries SearchKnowledge for discovery receipts in global scope (projectId=null)", async () => {
    const { transport, executeQueryMock } = makeStubTransport({
      query: (op) => {
        if (op === "SearchKnowledge") {
          return Promise.resolve(
            queryResp({
              entries: [
                {
                  entry_id: "66666666-6666-4666-8666-666666666666",
                  title: "create",
                  kind: "document",
                  provenance: {
                    source_kind: "discovery_receipt",
                    source_ref: "discovery-receipt:66666666-6666-4666-8666-666666666666",
                  },
                },
              ],
            }),
          );
        }
        return Promise.resolve(queryResp({}));
      },
    });

    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <SkillDraftEditor
          draftId="77777777-7777-4777-8777-777777777777"
          transport={transport}
          projectId={null}
          onChange={vi.fn()}
        />
      </RuntimeContext.Provider>,
    );

    fireEvent.click(screen.getByText(/Nouvelle compétence/i));
    fireEvent.click(screen.getByRole("button", { name: /Créer le brouillon/i }));
    await waitFor(() => {
      expect(executeQueryMock).toHaveBeenCalledWith(
        "SearchKnowledge",
        expect.objectContaining({ project_id: null }),
      );
    });
  });

  it("AUD-P5-UNLEASH-019: webBridge.logout() sends POST /api/v1/auth/logout before tearing down SSE streams", async () => {
    let calledLogout = false;
    const fetchSpy = vi.fn((input: RequestInfo | URL) => {
      const url = requestUrl(input);
      if (url.endsWith("/api/v1/auth/logout")) {
        calledLogout = true;
        return Promise.resolve(
          new Response(JSON.stringify({ error: "Service unavailable" }), {
            status: 503,
            headers: { "content-type": "application/json" },
          }),
        );
      }
      return Promise.resolve(new Response("{}", { status: 200 }));
    });
    const web = createWebTransportAdapter({
      baseUrl: "https://unleash.dev.k8s.home.arpa",
      fetchImpl: fetchSpy as unknown as typeof fetch,
      getCsrfToken: () => "csrf-123",
    });

    await expect(web.logout()).rejects.toThrow();
    expect(calledLogout).toBe(true);
  });

  it("AUD-P5-UNLEASH-025, 026 & 027: Localized InspectorPanel, clean RemoteAuthGate, CommandPalette keyboard quick-actions, and ProviderSetupWizard Cancel", () => {
    const onSwitchModel = vi.fn();
    const closePalette = vi.fn();
    render(
      <ToastProvider>
        <RuntimeContext.Provider value={makeRuntime()}>
          <InspectorPanel
            selectedAgent={null}
            selectedEvent={{
              summary: "Test event",
              severity: "attention",
              envelope: {
                event_id: "e1",
                stream_id: "s1",
                sequence: 1,
                schema_version: 1,
                occurred_at: "2026-12-24T12:00:00Z",
                recorded_at: "2026-12-24T12:00:00Z",
                project_id: null,
                aggregate_id: "a1",
                aggregate_revision: 1,
                actor_ref: "user:test",
                correlation_id: "corr-1",
                event_type: "outcome_unknown",
                sensitivity: "restricted",
                causation: { kind: "command", id: "c1" },
                command_id: "c1",
                payload_hash: "sha256:0000",
                payload: {},
              },
            }}
          />
          <RemoteAuthGate
            authStatus={{
              auth_mode: "none",
              authenticated: false,
              actor_label: null,
              csrf_token: null,
              unauthenticated_remote_warning: false,
              remote_mode: false,
              secure_context_required_for_clipboard: true,
              capabilities: { secret_write_only: false, remote_oauth: false },
            }}
            theme="light"
            onSubmitLogin={vi.fn()}
            onAuthenticated={vi.fn()}
            onRetryStatus={vi.fn()}
          />
          <CommandPalette
            theme="light"
            selectSpace={vi.fn()}
            closePalette={closePalette}
            onCreate={vi.fn()}
            onSwitchModel={onSwitchModel}
          />
          <RemoteAccessWizard />
        </RuntimeContext.Provider>
      </ToastProvider>,
    );

    expect(screen.getByTestId("remote-auth-gate").textContent).not.toMatch(/`|--launch-token-file/);
    expect(screen.getByTestId("inspector-event").textContent).toMatch(/Issue inconnue/);

    const input = screen.getByLabelText("Filtrer un espace ou une action");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onSwitchModel).toHaveBeenCalledTimes(1);
    expect(closePalette).toHaveBeenCalledTimes(1);

    cleanup();
    const { transport } = makeStubTransport();
    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <ProviderSetupWizard
          isOpen
          onClose={vi.fn()}
          transport={transport}
          scope={null}
          onSaved={vi.fn()}
        />
      </RuntimeContext.Provider>,
    );
    expect(screen.getByRole("button", { name: "Annuler" })).toBeTruthy();
  });

  it("AUD-P5-UNLEASH-013: HomeDiagnosticsContents retry button and ui/Drawer close button invoke real callbacks", () => {
    const { transport } = makeStubTransport();
    const onRefresh = vi.fn();
    const onCloseDrawer = vi.fn();

    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <HomeDiagnosticsContents
          status="connected"
          transport={transport}
          refreshSignal={0}
          onRefresh={onRefresh}
          projectId={null}
          project={null}
          projects={{ state: "error", message: "Projets indisponibles", previousData: undefined }}
          workspace={null}
          overview={{ state: "error", message: "Vue indisponible", previousData: undefined }}
          initialReportAst={null}
          demo={null}
          agentTree={{ agents: [], pool: null, selectedAgentId: null, onSelectAgent: vi.fn() }}
          timeline={{ totalEvents: 0, selectedEventId: null, onSelectEvent: vi.fn() }}
        />
      </RuntimeContext.Provider>,
    );

    const retryBtn = screen.getByRole("button", { name: "Réessayer" });
    fireEvent.click(retryBtn);
    expect(onRefresh).toHaveBeenCalledTimes(1);

    cleanup();
    render(
      <Drawer isOpen onClose={onCloseDrawer} title="Inspection" subtitle="Sous-titre test">
        <p>Contenu du panneau</p>
      </Drawer>,
    );

    const closeBtn = screen.getByRole("button", { name: "Fermer le panneau" });
    fireEvent.click(closeBtn);
    expect(onCloseDrawer).toHaveBeenCalledTimes(1);
  });
});

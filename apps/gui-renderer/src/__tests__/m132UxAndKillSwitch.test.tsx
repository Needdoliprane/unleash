// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { ProviderProfilesPanel } from "../components/ProviderProfilesPanel";
import { ModelCostComparisonChart } from "../components/charts/ModelCostComparisonChart";
import { WorkflowRunFlowChart } from "../components/charts/WorkflowRunFlowChart";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import type { QueryResponse } from "../ipc/types";
import { createWebTransportAdapter, parseWebAuthStatus } from "../ipc/webBridge";
import { FixtureTransport } from "../test/fixtureTransport";

function query(result: unknown): QueryResponse {
  return { request_id: NEMOTRON_ID, result, watermark: null };
}

const AIRGAP_RUNTIME: RuntimeContextValue = {
  runtimeMode: "web",
  remoteSession: null,
  persistentWorkspace: null,
  dataWorkspaceScope: null,
  scribePublicUrl: null,
  allowLocalApiKeys: true,
  hasNativeSecretChannel: false,
  hasAifmConfigured: false,
  localOnlyEnforced: true,
  sseConnected: true,
  openProviderWizard: () => {},
  openWorkflowWizard: () => {},
  openQuickModelSwitch: () => {},
  openSecurityGuard: () => {},
  openDiffWorkspace: () => {},
  openTerminalActivity: () => {},
};

const NEMOTRON_ID = "30000000-0000-4000-8000-000000000132";

describe("M132 — Simplification UI, souveraineté Airgap, fluidité & Kill-Switch SSE", () => {
  it("parse capabilities.local_only_enforced dans /api/v1/auth/status", () => {
    const parsed = parseWebAuthStatus({
      auth_mode: "oidc",
      authenticated: true,
      actor_label: "op-airgap",
      csrf_token: "csrf-132",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: {
        secret_write_only: false,
        remote_oauth: false,
        local_only_enforced: true,
      },
    });
    expect(parsed?.capabilities.local_only_enforced).toBe(true);
  });

  it("arrête immédiatement les reconnexions SSE et déclenche onAuthRequired sur 403/410 (Kill-Switch AI-Guard)", async () => {
    for (const status of [403, 410] as const) {
      const onAuthRequired = vi.fn();
      const notifications: unknown[] = [];
      const scheduled: (() => void)[] = [];
      let callCount = 0;
      const fetchMock = vi.fn((input: RequestInfo | URL) => {
        callCount += 1;
        const url =
          typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
        expect(url).toContain("/api/v1/events");
        if (callCount === 1) {
          // Premier flux SSE qui se ferme par EOF lors de la coupure Kill-Switch
          return Promise.resolve(
            new Response(
              'id: s1:1\ndata: {"kind":"snapshot_loaded","watermark":{"stream_id":"s1","sequence":1}}\n\n',
              {
                status: 200,
                headers: { "Content-Type": "text/event-stream" },
              },
            ),
          );
        }
        return Promise.resolve(
          new Response(JSON.stringify({ code: "ScopeDenied", message: "Workspace révoqué" }), {
            status,
            headers: { "Content-Type": "application/json" },
          }),
        );
      });

      const adapter = createWebTransportAdapter({
        fetchImpl: fetchMock,
        onAuthRequired,
        reconnectDelaysMs: [10, 20, 40],
        scheduleReconnect: (fn) => {
          scheduled.push(fn);
          return scheduled.length;
        },
        cancelReconnect: vi.fn(),
      });

      const sub = await adapter.subscribeEvents(
        { project_id: null, aggregate_id: null, batch_limit: 20 },
        (n) => {
          notifications.push(n);
        },
      );

      // Attend la fin du stream initial et la planification de la première reconnexion
      await vi.waitFor(() => {
        expect(scheduled).toHaveLength(1);
      });
      // Exécute la reconnexion qui reçoit HTTP 403/410
      scheduled[0]?.();
      await vi.waitFor(() => {
        expect(onAuthRequired).toHaveBeenCalledOnce();
      });
      // Aucune nouvelle reconnexion planifiée (0 boucle infinie)
      expect(scheduled).toHaveLength(1);
      expect(notifications.some((n) => (n as { kind?: string }).kind === "disconnected")).toBe(
        true,
      );
      sub.close();
    }
  });

  it("affiche Nemotron self_hosted_private comme Auto-hébergé privé et masque les options cloud en Airgap", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: query([]),
        ListProviderProfiles: query({
          profiles: [
            {
              profile_id: NEMOTRON_ID,
              profile_version: 1,
              profile_version_ref: `${NEMOTRON_ID}@1`,
              provider_kind: "openai_compatible",
              model: "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
              data_locality: "approved_remote",
              placement_class: "self_hosted_private",
              qualification: "qualified",
              extra_headers: { "X-Unleash-Profile-Label": "Nemotron 3.5 Local" },
            },
          ],
          next_after_profile_id: null,
        }),
        GetProviderProfile: query({
          profile_id: NEMOTRON_ID,
          profile_version: 1,
          profile_version_ref: `${NEMOTRON_ID}@1`,
          provider_kind: "openai_compatible",
          model: "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
          data_locality: "approved_remote",
          placement_class: "self_hosted_private",
          qualification: "qualified",
          observations: [],
        }),
        ReadSettings: query({ revision: 1, chat_default_profile: null }),
        GetDaemonStatus: query({ authority_generation: "00000000-0000-4000-8000-000000000001" }),
        ReadPolicySummary: query({ provider_probe_mandates: [] }),
      },
    });

    render(
      <RuntimeContext.Provider value={AIRGAP_RUNTIME}>
        <ProviderProfilesPanel transport={transport} />
      </RuntimeContext.Provider>,
    );

    expect(await screen.findByText(/Auto-hébergé privé/)).toBeVisible();
    expect(screen.queryByText(/cloud possible/i)).not.toBeInTheDocument();

    // Menu Plus : pas d'option "Ajouter un profil cloud" en Airgap
    await user.click(screen.getByRole("button", { name: "Plus d’actions profils" }));
    expect(screen.getByRole("menuitem", { name: "Ajouter un profil local" })).toBeVisible();
    expect(screen.getByRole("menuitem", { name: "Actualiser les profils" })).toBeVisible();
    expect(screen.queryByRole("menuitem", { name: /cloud/i })).not.toBeInTheDocument();
    await user.keyboard("{Escape}");

    // Wizard : l'onglet Cloud et les presets cloud sont masqués en Airgap
    await user.click(screen.getByTestId("provider-wizard-open"));
    expect(screen.queryByRole("button", { name: "Cloud chiffré" })).not.toBeInTheDocument();
    expect(screen.queryByTestId("provider-preset-openai")).not.toBeInTheDocument();
    expect(screen.queryByTestId("provider-preset-anthropic")).not.toBeInTheDocument();
    expect(screen.getByTestId("provider-preset-ollama")).toBeVisible();

    // Graphique de coûts en Airgap : 0 barre cloud de référence
    const costChart = screen.getByTestId("model-cost-chart");
    expect(within(costChart).getByText(/mode souverain/i)).toBeVisible();
    expect(within(costChart).queryByText(/modèles cloud de référence/i)).not.toBeInTheDocument();
  });

  it("n'affiche pas 100 % sur WorkflowRunFlowChart tant que le backend n'a pas confirmé l'état terminal réussi", () => {
    render(
      <WorkflowRunFlowChart
        state="running"
        stepCount={3}
        liveSteps={[
          { id: "s1", label: "Collecte", state: "succeeded" },
          { id: "s2", label: "Analyse", state: "succeeded" },
          { id: "s3", label: "Synthèse", state: "succeeded" },
        ]}
      />,
    );
    const bar = screen.getByTestId("workflow-run-progress-bar");
    expect(bar).toHaveAttribute("aria-valuenow", "95");
    const fill = bar.querySelector(".ui-flow-progress-fill");
    expect(fill).not.toBeNull();
    expect(fill?.getAttribute("style")).toContain("width: 95%");
    expect(fill?.getAttribute("data-status")).toBe("active");
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("rend ModelCostComparisonChart sans références cloud lorsque localOnlyEnforced est actif", () => {
    render(
      <RuntimeContext.Provider value={AIRGAP_RUNTIME}>
        <ModelCostComparisonChart profiles={[]} />
      </RuntimeContext.Provider>,
    );
    expect(screen.getByText(/mode souverain/i)).toBeVisible();
    expect(screen.queryByText(/références cloud affichées/i)).not.toBeInTheDocument();
  });

  it("déclenche onAuthRequired et ferme le SSE sur 403 proxy AI-Guard (GetDaemonStatus) sans révoquer sur 403 métier CapabilityDenied", async () => {
    const onAuthRequired = vi.fn();
    const cancelReconnect = vi.fn();
    let sseOpenCalls = 0;

    const fetchMock = vi.fn<typeof fetch>((input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.includes("/api/v1/events")) {
        sseOpenCalls += 1;
        return Promise.resolve(
          new Response(
            'id: s1:1\ndata: {"kind":"snapshot_loaded","watermark":{"stream_id":"s1","sequence":1}}\n\n',
            { status: 200, headers: { "Content-Type": "text/event-stream" } },
          ),
        );
      }
      if (url.endsWith("/api/v1/command/CreateProject")) {
        // 403 métier unleash-web (ex. viewer) : ne doit JAMAIS déclencher onAuthRequired
        return Promise.resolve(
          new Response(
            JSON.stringify({
              code: "CapabilityDenied",
              reason_code: null,
              retry_class: "never",
              message: "Action refusée en lecture seule",
            }),
            { status: 403, headers: { "Content-Type": "application/json" } },
          ),
        );
      }
      // 403 proxy AI-Guard après Kill-Switch (corps proxy sans GuiErrorPayload Unleash)
      return Promise.resolve(
        new Response(JSON.stringify({ error: "forbidden", reason: "workspace_revoked" }), {
          status: 403,
          headers: { "Content-Type": "application/json" },
        }),
      );
    });

    const adapter = createWebTransportAdapter({
      fetchImpl: fetchMock,
      onAuthRequired,
      reconnectDelaysMs: [10_000],
      cancelReconnect,
    });

    const sub = await adapter.subscribeEvents(
      { project_id: null, aggregate_id: null, batch_limit: 10 },
      () => {},
    );
    expect(sseOpenCalls).toBe(1);

    // 1. 403 métier Unleash sur une commande : pas de révocation de session
    await expect(
      adapter.submitCommand("CreateProject", {
        project_id: null,
        aggregate_id: "00000000-0000-4000-8000-000000000132",
        expected_revision: 0,
        command_id: "00000000-0000-4000-8000-000000000133",
        payload: { name: "Refusé" },
      }),
    ).rejects.toThrow("Action refusée en lecture seule");
    expect(onAuthRequired).not.toHaveBeenCalled();

    // 2. 403 proxy AI-Guard sur GetDaemonStatus : déclenche onAuthRequired immédiatement
    await expect(
      adapter.executeQuery("GetDaemonStatus", { project_id: null, payload: {} }),
    ).rejects.toThrow(/Accès refusé/);
    expect(onAuthRequired).toHaveBeenCalledOnce();
    sub.close();
  });

  it("affiche RemoteAuthGate avec retour Hector/AIFM et stoppe le polling après Kill-Switch 403 en mode persistent_confined_ui", async () => {
    let killed = false;
    let revokedQueriesAfterKill = 0;
    let statusPollsAfterKill = 0;

    const fetchMock = vi.fn<typeof fetch>((input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (killed) {
        if (url.includes("/api/v1/query/")) {
          revokedQueriesAfterKill += 1;
        }
        if (url.includes("/api/v1/query/GetDaemonStatus")) {
          statusPollsAfterKill += 1;
        }
        return Promise.resolve(
          new Response(JSON.stringify({ error: "forbidden", reason: "workspace_revoked" }), {
            status: 403,
            headers: { "Content-Type": "application/json" },
          }),
        );
      }
      if (url.includes("/api/v1/events")) {
        const encoder = new TextEncoder();
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            controller.enqueue(
              encoder.encode(
                'id: s1:1\ndata: {"kind":"snapshot_loaded","watermark":{"stream_id":"s1","sequence":1}}\n\n',
              ),
            );
            init?.signal?.addEventListener("abort", () => {
              try {
                controller.close();
              } catch {
                // Stream already closed
              }
            });
          },
        });
        return Promise.resolve(
          new Response(stream, {
            status: 200,
            headers: { "Content-Type": "text/event-stream" },
          }),
        );
      }
      if (url.endsWith("/api/v1/auth/status")) {
        return Promise.resolve(
          new Response(
            JSON.stringify({
              auth_mode: "persistent_confined_ui",
              authenticated: true,
              actor_label: "alice@example.com",
              csrf_token: "csrf-confined-132",
              unauthenticated_remote_warning: false,
              remote_mode: true,
              secure_context_required_for_clipboard: true,
              capabilities: {
                secret_write_only: false,
                remote_oauth: false,
                local_only_enforced: false,
              },
              persistent_workspace: {
                workspace_id: "00000000-0000-4000-8000-000000000132",
                tenant_id: "tenant-alpha",
                label: "Atelier M132",
                return_url: "https://aifm.dev.k8s.home.arpa/workspaces",
                guardport_mode: "approval_v1",
                c14_relay_configured: true,
                model_profile_id: null,
                allow_local_api_keys: false,
              },
            }),
            { status: 200, headers: { "Content-Type": "application/json" } },
          ),
        );
      }
      if (url.endsWith("/api/v1/query/GetDaemonStatus")) {
        return Promise.resolve(
          new Response(
            JSON.stringify({
              request_id: "r-ds",
              watermark: null,
              result: {
                mode: "ready",
                authority_generation: "00000000-0000-4000-8000-000000000001",
                pool: { active_slots: 0, configured_limit: 5, hard_max_limit: 50 },
              },
            }),
            { status: 200, headers: { "Content-Type": "application/json" } },
          ),
        );
      }
      return Promise.resolve(
        new Response(JSON.stringify({ request_id: "r-empty", watermark: null, result: [] }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App />);

    // 1. L'atelier confiné est monté et connecté (toutes les requêtes initiales terminées)
    expect(await screen.findByTestId("persistent-workspace-banner")).toBeVisible();
    await waitFor(() => {
      expect(
        within(screen.getByRole("banner")).getByTestId("connection-status-badge"),
      ).toHaveTextContent(/connecté/i);
    });

    // 2. Kill-Switch AI-Guard : toutes les requêtes suivantes renvoient HTTP 403 proxy
    killed = true;

    // 3. La prochaine requête API (ou sondage GetDaemonStatus) bascule proprement vers RemoteAuthGate
    const gate = await screen.findByTestId("remote-auth-gate", {}, { timeout: 6000 });
    expect(gate).toBeVisible();
    expect(within(gate).getByTestId("remote-auth-workspace-return-link")).toHaveAttribute(
      "href",
      "https://aifm.dev.k8s.home.arpa/workspaces",
    );
    expect(revokedQueriesAfterKill).toBeGreaterThanOrEqual(1);
    expect(statusPollsAfterKill).toBeLessThanOrEqual(2);
  });
});

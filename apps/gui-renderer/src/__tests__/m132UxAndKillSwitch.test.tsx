// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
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

  it("rend ModelCostComparisonChart sans références cloud lorsque localOnlyEnforced est actif", () => {
    render(
      <RuntimeContext.Provider value={AIRGAP_RUNTIME}>
        <ModelCostComparisonChart profiles={[]} />
      </RuntimeContext.Provider>,
    );
    expect(screen.getByText(/mode souverain/i)).toBeVisible();
    expect(screen.queryByText(/références cloud affichées/i)).not.toBeInTheDocument();
  });
});

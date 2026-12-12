// SPDX-License-Identifier: Apache-2.0

import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { PersistentWorkspaceBanner } from "../components/PersistentWorkspaceBanner";
import { ProviderProfilesPanel } from "../components/ProviderProfilesPanel";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import type { TransportAdapter } from "../ipc/types";
import {
  createWebTransportAdapter,
  parseWebAuthStatus,
  readWebBasePath,
  sanitizeWebBasePath,
  type PersistentWorkspaceStatus,
  type WebAuthStatus,
} from "../ipc/webBridge";
import { NativeSecretsSettings } from "../spaces/settings/NativeSecretsSettings";

const BASE_PREFIX = "/ui-proxy/workspaces/00420042-0042-0042-0042-004200420042";

function installBasePathMeta(content: string): () => void {
  const existing = document.head.querySelector('meta[name="unleash-base-path"]');
  existing?.remove();
  const meta = document.createElement("meta");
  meta.setAttribute("name", "unleash-base-path");
  meta.setAttribute("content", content);
  document.head.appendChild(meta);
  return () => {
    meta.remove();
  };
}

function makePersistentAuthStatus(overrides?: Partial<WebAuthStatus>): WebAuthStatus {
  const workspace: PersistentWorkspaceStatus = {
    workspace_id: "00420042-0042-0042-0042-004200420042",
    tenant_id: "22223333-4444-5555-6666-777788889999",
    label: "Atelier Persistant X",
    return_url: "https://hector.qa.k8s.home.arpa/workspaces",
    guardport_mode: "required_fail_closed",
    c14_relay_configured: true,
    model_profile_id: "sovereign-c14-mistral",
    allow_local_api_keys: false,
  };
  return {
    auth_mode: "persistent_confined_ui",
    authenticated: true,
    actor_label: "aiguard:alice-ent-a",
    display_name: "Alice Martin",
    csrf_token: "csrf-stateless-token-123",
    unauthenticated_remote_warning: false,
    remote_mode: true,
    secure_context_required_for_clipboard: true,
    capabilities: {
      secret_write_only: false,
      remote_oauth: false,
    },
    persistent_workspace: workspace,
    ...overrides,
  };
}

afterEach(() => {
  cleanup();
  document.head.querySelector('meta[name="unleash-base-path"]')?.remove();
  vi.restoreAllMocks();
});

describe("Mandat 42 — Mode Workspace Persistant Confiné (AI-Guard / AIFM)", () => {
  it("valide et lit strictement <meta name='unleash-base-path'> via sanitizeWebBasePath/readWebBasePath", () => {
    expect(sanitizeWebBasePath(`${BASE_PREFIX}/`)).toBe(BASE_PREFIX);
    expect(sanitizeWebBasePath("/")).toBe("");
    expect(sanitizeWebBasePath("ui-proxy/no-leading-slash")).toBe("");
    expect(sanitizeWebBasePath("/ui-proxy/../escape")).toBe("");
    expect(sanitizeWebBasePath("/ui-proxy//double")).toBe("");
    expect(sanitizeWebBasePath("/ui-proxy/x?foo=1")).toBe("");

    expect(readWebBasePath()).toBe("");
    const restore = installBasePathMeta(BASE_PREFIX);
    try {
      expect(readWebBasePath()).toBe(BASE_PREFIX);
    } finally {
      restore();
    }
  });

  it("parse persistent_workspace dans WebAuthStatus et rejette toute return_url non-HTTPS", () => {
    const valid = parseWebAuthStatus(makePersistentAuthStatus());
    expect(valid).not.toBeNull();
    expect(valid?.auth_mode).toBe("persistent_confined_ui");
    expect(valid?.persistent_workspace?.label).toBe("Atelier Persistant X");
    expect(valid?.persistent_workspace?.return_url).toBe(
      "https://hector.qa.k8s.home.arpa/workspaces",
    );
    expect(valid?.persistent_workspace?.allow_local_api_keys).toBe(false);

    const unsafeReturn = parseWebAuthStatus({
      ...makePersistentAuthStatus(),
      persistent_workspace: {
        ...makePersistentAuthStatus().persistent_workspace,
        return_url: "javascript:alert(1)",
      },
    });
    expect(unsafeReturn?.persistent_workspace?.return_url).toBeNull();

    const httpReturn = parseWebAuthStatus({
      ...makePersistentAuthStatus(),
      persistent_workspace: {
        ...makePersistentAuthStatus().persistent_workspace,
        return_url: "http://hector.internal/workspaces",
      },
    });
    expect(httpReturn?.persistent_workspace?.return_url).toBeNull();
  });

  it("préfixe automatiquement toutes les requêtes API et SSE avec UNLEASH_WEB_BASE_PATH", async () => {
    const restore = installBasePathMeta(BASE_PREFIX);
    const urls: string[] = [];
    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      urls.push(url);
      if (url === `${BASE_PREFIX}/api/v1/auth/status`) {
        return Promise.resolve(
          new Response(JSON.stringify(makePersistentAuthStatus()), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
        );
      }
      if (url === `${BASE_PREFIX}/api/v1/query/GetDaemonStatus`) {
        return Promise.resolve(
          new Response(
            JSON.stringify({
              watermark: { stream_id: "s", sequence: 1 },
              result: { mode: "ready" },
            }),
            { status: 200, headers: { "Content-Type": "application/json" } },
          ),
        );
      }
      if (url === `${BASE_PREFIX}/api/v1/operations`) {
        return Promise.resolve(
          new Response(JSON.stringify(["GetDaemonStatus"]), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
        );
      }
      if (url.startsWith(`${BASE_PREFIX}/api/v1/events`)) {
        return Promise.resolve(
          new Response(
            `event: snapshot_loaded\ndata: ${JSON.stringify({ kind: "snapshot_loaded", watermark: { stream_id: "s", sequence: 1 }, snapshot: null, resync_reason: null })}\n\n`,
            { status: 200, headers: { "Content-Type": "text/event-stream" } },
          ),
        );
      }
      return Promise.resolve(new Response("not found", { status: 404 }));
    });

    try {
      const adapter = createWebTransportAdapter({
        fetchImpl: fetchMock as unknown as typeof fetch,
      });
      const auth = await adapter.fetchAuthStatus();
      expect(auth?.authenticated).toBe(true);
      await adapter.executeQuery("GetDaemonStatus", { project_id: null, payload: {} });
      await adapter.listExposedOperations();
      const sub = await adapter.subscribeEvents(
        { project_id: null, aggregate_id: null, batch_limit: 20 },
        () => {},
      );
      sub.close();

      expect(urls.length).toBe(4);
      for (const u of urls) {
        expect(u.startsWith(`${BASE_PREFIX}/api/v1/`)).toBe(true);
      }
    } finally {
      restore();
    }
  });

  it("affiche PersistentWorkspaceBanner avec badges GuardPort/C14 et lien retour HTTPS strict", () => {
    const ws = makePersistentAuthStatus().persistent_workspace;
    expect(ws).toBeTruthy();
    if (!ws) return;
    render(<PersistentWorkspaceBanner workspace={ws} connected={true} />);

    expect(screen.getByTestId("persistent-workspace-banner")).toBeInTheDocument();
    expect(screen.getByTestId("persistent-workspace-badge")).toHaveTextContent(
      "Workspace persistant · Confiné par AI-Guard · Modèles via AIFM",
    );
    expect(screen.getByTestId("persistent-workspace-label")).toHaveTextContent(
      "Atelier Persistant X",
    );
    expect(screen.getByTestId("persistent-workspace-guard-pill")).toHaveTextContent(
      "GuardPort v1.1 actif",
    );
    expect(screen.getByTestId("persistent-workspace-c14-pill")).toHaveTextContent(
      "Relais AIFM C14",
    );
    const link = screen.getByTestId("persistent-workspace-return-link");
    expect(link).toHaveAttribute("href", "https://hector.qa.k8s.home.arpa/workspaces");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(link).toHaveTextContent("Retour vers Hector / AIFM");
  });

  it("monte App sous UNLEASH_WEB_BASE_PATH sans aucun appel racine /api/v1/ ni bouton logout", async () => {
    const restore = installBasePathMeta(BASE_PREFIX);
    const seenUrls: string[] = [];
    const fetchStub = vi.fn((input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      seenUrls.push(url);
      if (url === `${BASE_PREFIX}/api/v1/auth/status`) {
        return Promise.resolve(
          new Response(JSON.stringify(makePersistentAuthStatus()), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
        );
      }
      if (url === `${BASE_PREFIX}/api/v1/query/GetDaemonStatus`) {
        return Promise.resolve(
          new Response(
            JSON.stringify({
              watermark: { stream_id: "s1", sequence: 1 },
              result: {
                mode: "ready",
                authority_generation: "00000000-0000-4000-8000-000000000001",
              },
            }),
            { status: 200, headers: { "Content-Type": "application/json" } },
          ),
        );
      }
      if (url.startsWith(`${BASE_PREFIX}/api/v1/query/`)) {
        return Promise.resolve(
          new Response(
            JSON.stringify({ watermark: { stream_id: "s1", sequence: 1 }, result: { items: [] } }),
            { status: 200, headers: { "Content-Type": "application/json" } },
          ),
        );
      }
      if (url.startsWith(`${BASE_PREFIX}/api/v1/events`)) {
        return Promise.resolve(
          new Response(": keepalive\n\n", {
            status: 200,
            headers: { "Content-Type": "text/event-stream" },
          }),
        );
      }
      return Promise.resolve(
        new Response(JSON.stringify({ message: "unexpected" }), { status: 404 }),
      );
    });
    vi.stubGlobal("fetch", fetchStub);

    try {
      render(<App />);
      expect(await screen.findByTestId("persistent-workspace-banner")).toBeInTheDocument();
      expect(screen.getByTestId("persistent-workspace-return-link")).toHaveAttribute(
        "href",
        "https://hector.qa.k8s.home.arpa/workspaces",
      );
      expect(screen.queryByTestId("remote-logout-button")).not.toBeInTheDocument();
      expect(screen.getByTestId("remote-proxy-session-note")).toHaveTextContent(
        "Confiné par AI-Guard",
      );
      await waitFor(() => {
        expect(seenUrls.some((u) => u === `${BASE_PREFIX}/api/v1/query/GetDaemonStatus`)).toBe(
          true,
        );
      });
      expect(seenUrls.every((u) => u.startsWith(`${BASE_PREFIX}/api/v1/`))).toBe(true);
    } finally {
      restore();
    }
  });

  it("masque la saisie de clés API locales quand allowLocalApiKeys est false", async () => {
    const mockTransport: TransportAdapter = {
      executeQuery: vi.fn((op) => {
        if (op === "ListProviderProfiles") {
          return Promise.resolve({
            request_id: "req-1",
            watermark: { stream_id: "s1", sequence: 1 },
            result: {
              profiles: [
                {
                  profile_id: "00000000-0000-4000-8000-000000000010",
                  profile_version: 1,
                  provider_kind: "aifm_relay",
                  model: "sovereign-c14-mistral",
                  locality: "approved_remote",
                  placement_class: "self_hosted_private",
                  qualification_status: "ready",
                  subject_status: "active",
                },
              ],
              next_cursor: null,
            },
          });
        }
        if (op === "ReadSettings") {
          return Promise.resolve({
            request_id: "req-2",
            watermark: { stream_id: "s1", sequence: 1 },
            result: { revision: 1, chat_default_profile: null },
          });
        }
        return Promise.resolve({
          request_id: "req-3",
          watermark: { stream_id: "s1", sequence: 1 },
          result: {
            items: [],
            references: [],
            authority_generation: "00000000-0000-4000-8000-000000000001",
          },
        });
      }),
      submitCommand: vi.fn(() =>
        Promise.resolve({
          receipt_id: "rcpt-1",
          command_id: "c1",
          accepted_at: "2026-12-12T00:00:00Z",
          state: "completed" as const,
          aggregate_id: "a1",
          new_revision: 1,
          operation_id: null,
          event_cursor: { stream_id: "s1", sequence: 1 },
          result_ref: null,
        }),
      ),
      subscribeEvents: vi.fn(() =>
        Promise.resolve({
          cursor: { stream_id: "s1", sequence: 1 },
          close: () => {},
        }),
      ),
      renderMarkdownAst: vi.fn(() =>
        Promise.resolve({
          blocks: [],
          total_nodes: 0,
          truncated: false,
          blocked_raw_html_count: 0,
          blocked_url_count: 0,
        }),
      ),
      listExposedOperations: vi.fn(() => Promise.resolve([])),
    };

    const status = makePersistentAuthStatus();
    const runtimeValue: RuntimeContextValue = {
      runtimeMode: "web",
      remoteSession: status,
      persistentWorkspace: status.persistent_workspace ?? null,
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

    render(
      <RuntimeContext.Provider value={runtimeValue}>
        <ProviderProfilesPanel transport={mockTransport} />
        <NativeSecretsSettings transport={mockTransport} />
      </RuntimeContext.Provider>,
    );

    expect(await screen.findByTestId("managed-models-aifm-notice")).toHaveTextContent(
      "Modèles gérés par votre organisation via AIFM",
    );
    expect(screen.queryByTestId("provider-wizard-open")).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /Ajouter un profil cloud/i }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /Ajouter un profil local/i }),
    ).not.toBeInTheDocument();

    expect(screen.getByTestId("managed-secrets-aifm-notice")).toHaveTextContent(
      "Modèles gérés par votre organisation via AIFM",
    );
    expect(screen.queryByRole("button", { name: /Importer un secret/i })).not.toBeInTheDocument();
  });
});

// SPDX-License-Identifier: Apache-2.0
/**
 * Deterministic in-memory HTTP + SSE stub backend for `@ci-hermetic` Web E2E tests.
 *
 * Strictly isolated under `apps/gui-renderer/tests/ci-e2e-mocked/`:
 * - ZERO Docker, Kubernetes, Keycloak, OpenBao, or live LLM dependencies.
 * - NEVER imported or referenced by Live Homelab zero-mock Playwright suites (`e2e/`).
 * - Exercises the real `createWebTransportAdapter` (`src/ipc/webBridge.ts`) wire protocol.
 */

import type {
  CommandReceipt,
  GuiStreamNotification,
  MarkdownDocumentAst,
  OperationName,
  QueryResponse,
} from "../../src/ipc/types";
import { buildSafeFallbackMarkdownAst } from "../../src/ipc/tauriBridge";
import type { WebAuthStatus, WebLogoutResult } from "../../src/ipc/webBridge";

export const HERMETIC_STREAM_ID = "00000000-0000-4000-8000-00000000c1e2";
export const HERMETIC_PROJECT_ID = "00000000-0000-4000-8000-000000000201";
export const HERMETIC_CSRF_TOKEN = "csrf-hermetic-ci-token-2026";

export type RecordedHttpCall = {
  readonly method: string;
  readonly pathname: string;
  readonly search: string;
  readonly csrfHeader: string | null;
  readonly workspaceHeader: string | null;
  readonly authHeader: string | null;
  readonly lastEventId: string | null;
  readonly body: unknown;
};

export type ControlledSseChannel = {
  readonly pushFrame: (rawSseChunk: string) => void;
  readonly pushNotification: (notification: GuiStreamNotification, id?: string) => void;
  readonly close: () => void;
  readonly fail: (err: Error) => void;
};

export type HermeticBackendOptions = {
  readonly initialAuthStatus?: WebAuthStatus;
  readonly expectedPassword?: string;
  readonly expectedOtp?: string;
  readonly logoutResult?: WebLogoutResult;
  readonly queryOverrides?: Partial<Record<OperationName, (body: unknown) => unknown>>;
  readonly commandOverrides?: Partial<Record<OperationName, (body: unknown) => unknown>>;
  readonly exposedOperations?: readonly OperationName[];
};

function makeJsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8" },
  });
}

function defaultAuthStatus(): WebAuthStatus {
  return {
    auth_mode: "password",
    authenticated: true,
    actor_label: "password:ci-operator",
    display_name: "CI Hermetic Operator",
    read_only: false,
    csrf_token: HERMETIC_CSRF_TOKEN,
    unauthenticated_remote_warning: false,
    remote_mode: true,
    secure_context_required_for_clipboard: true,
    capabilities: {
      secret_write_only: true,
      remote_oauth: false,
      local_only_enforced: false,
      openrouter_free_only: true,
    },
    scribe_public_url: "https://scribe.ci-hermetic.invalid",
    data_workspace_scope: {
      workspace_id: "00000000-0000-4000-8000-000000000301",
      slug: "ws-ci-hermetic",
      label: "Workspace CI Hermétique",
      allow_public_workspace_read: true,
      confined: false,
      authorized_workspaces: ["ws-ci-hermetic", "public"],
    },
  };
}

function defaultQueryResult(op: string): QueryResponse {
  const reqId = "00000000-0000-4000-8000-000000009001";
  switch (op) {
    case "GetDaemonStatus":
      return {
        request_id: reqId,
        result: {
          mode: "ready",
          daemon_version: "1.0.0-ci-hermetic",
          operator_uid: 1000,
          active_runs: 1,
          max_inflight: 5,
        },
      };
    case "GetHealth":
      return {
        request_id: reqId,
        result: {
          status: "healthy",
          sqlite_wal: "ok",
          inflight_slots: 1,
          max_inflight: 5,
        },
      };
    case "ReadGuardHealth":
      return {
        request_id: reqId,
        result: {
          mode: "enforce",
          status: "healthy",
          reachable: true,
          pending_approvals: 1,
        },
      };
    case "ReadPolicySummary":
      return {
        request_id: reqId,
        result: {
          guard_mode: "enforce",
          local_only: false,
          allow_external_models: true,
          pending_approvals: [
            {
              approval_id: "appr-ci-001",
              action_verb: "RequestBackup",
              summary: "Sauvegarde de diagnostic CI",
              status: "pending",
              requested_at: "2026-12-26T00:00:00Z",
            },
          ],
        },
      };
    case "ListProjects":
      return {
        request_id: reqId,
        result: [
          {
            project_id: HERMETIC_PROJECT_ID,
            name: "Projet CI Hermétique",
            revision: 1,
            created_at: "2026-12-26T00:00:00Z",
            updated_at: "2026-12-26T00:00:00Z",
          },
        ],
      };
    case "ListWorkspaces":
      return {
        request_id: reqId,
        result: [
          {
            workspace_id: "00000000-0000-4000-8000-000000000301",
            project_id: HERMETIC_PROJECT_ID,
            name: "Workspace CI Hermétique",
            root_path: "/ci-hermetic/workspace",
            revision: 1,
          },
        ],
      };
    case "ListProviderProfiles":
      return {
        request_id: reqId,
        result: {
          profiles: [
            {
              profile_id: "prof-ci-ollama",
              label: "Ollama Hermétique",
              provider_kind: "ollama",
              model_id: "llama3.2:3b",
              endpoint_url: "http://127.0.0.1:11434",
              status: "ready",
              local_only: true,
            },
          ],
          next_after_profile_id: null,
        },
      };
    case "GetOverview":
      return {
        request_id: reqId,
        result: {
          daemon_mode: "ready",
          active_runs: 1,
          active_agents: 2,
          pending_approvals: 1,
          capacity_used: 1,
          capacity_limit: 5,
          projects_count: 1,
          recent_events: [],
        },
      };
    case "ListConversations":
    case "ListMissions":
    case "ListAgents":
    case "ListWorkflows":
    case "ListRuns":
    case "ListProcesses":
    case "ListReports":
    case "ListConnectorAccounts":
    case "ListWorktrees":
    case "SearchKnowledge":
    case "SearchSkills":
    case "SearchRoles":
    case "SearchAutomations":
    case "SearchEvents":
      return {
        request_id: reqId,
        result: { items: [], total: 0, next_cursor: null },
      };
    case "ReadSettings":
      return {
        request_id: reqId,
        result: {
          max_inflight: 5,
          daily_budget_micros: 5_000_000,
          spent_today_micros: 250_000,
        },
      };
    default:
      return {
        request_id: reqId,
        result: {},
      };
  }
}

export function createHermeticWebBackend(options: HermeticBackendOptions = {}) {
  let authStatus: WebAuthStatus = options.initialAuthStatus ?? defaultAuthStatus();
  let nextSseStatusOverride: number | null = null;
  const calls: RecordedHttpCall[] = [];
  const sseChannels: ControlledSseChannel[] = [];
  const encoder = new TextEncoder();

  const openControlledSseResponse = (): Response => {
    let controller: ReadableStreamDefaultController<Uint8Array> | null = null;
    const stream = new ReadableStream<Uint8Array>({
      start(ctrl) {
        controller = ctrl;
      },
    });
    const channel: ControlledSseChannel = {
      pushFrame(rawSseChunk: string): void {
        controller?.enqueue(encoder.encode(rawSseChunk));
      },
      pushNotification(notification: GuiStreamNotification, id?: string): void {
        const prefix = id ? `id: ${id}\n` : "";
        controller?.enqueue(
          encoder.encode(`${prefix}event: message\ndata: ${JSON.stringify(notification)}\n\n`),
        );
      },
      close(): void {
        try {
          controller?.close();
        } catch {
          // Stream already closed.
        }
      },
      fail(err: Error): void {
        try {
          controller?.error(err);
        } catch {
          // Stream already closed or errored.
        }
      },
    };
    sseChannels.push(channel);
    // Automatically emit initial snapshot so `<App />` reaches connected state deterministically.
    channel.pushNotification(
      {
        kind: "snapshot_loaded",
        watermark: { stream_id: HERMETIC_STREAM_ID, sequence: 1 },
        snapshot: null,
        resync_reason: null,
      },
      `${HERMETIC_STREAM_ID}:1`,
    );
    return new Response(stream, {
      status: 200,
      headers: { "Content-Type": "text/event-stream; charset=utf-8" },
    });
  };

  const fetchImpl: typeof fetch = (input, init) => {
    const rawUrl =
      typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
    const parsed = new URL(rawUrl, "https://unleash.ci-hermetic.invalid");
    const method = (init?.method ?? "GET").toUpperCase();
    const headers = new Headers(init?.headers);
    let parsedBody: unknown = undefined;
    if (typeof init?.body === "string" && init.body.length > 0) {
      try {
        parsedBody = JSON.parse(init.body);
      } catch {
        parsedBody = init.body;
      }
    }
    calls.push({
      method,
      pathname: parsed.pathname,
      search: parsed.search,
      csrfHeader: headers.get("X-Unleash-CSRF"),
      workspaceHeader: headers.get("X-Unleash-Workspace"),
      authHeader: headers.get("Authorization"),
      lastEventId: headers.get("Last-Event-ID"),
      body: parsedBody,
    });

    if (parsed.pathname.endsWith("/api/v1/auth/status") && method === "GET") {
      return Promise.resolve(makeJsonResponse(authStatus, 200));
    }

    if (parsed.pathname.endsWith("/api/v1/auth/login") && method === "POST") {
      const rec =
        typeof parsedBody === "object" && parsedBody !== null
          ? (parsedBody as Record<string, unknown>)
          : {};
      if (authStatus.auth_mode === "password") {
        const okUser = rec.username === "operator";
        const okPass = rec.password === (options.expectedPassword ?? "ci-hermetic-pass");
        if (!okUser || !okPass) {
          return Promise.resolve(
            makeJsonResponse(
              {
                code: "CapabilityDenied",
                reason_code: "INVALID_CREDENTIALS",
                retry_class: "never",
                message: "Identifiants refusés par l'hôte hermétique.",
              },
              401,
            ),
          );
        }
      } else if (authStatus.auth_mode === "one_time_code") {
        if (rec.code !== (options.expectedOtp ?? "123456")) {
          return Promise.resolve(
            makeJsonResponse(
              {
                code: "CapabilityDenied",
                reason_code: "INVALID_OTP",
                retry_class: "never",
                message: "Code unique invalide.",
              },
              401,
            ),
          );
        }
      }
      authStatus = {
        ...authStatus,
        authenticated: true,
        actor_label: `${authStatus.auth_mode}:operator`,
        csrf_token: HERMETIC_CSRF_TOKEN,
      };
      return Promise.resolve(makeJsonResponse(authStatus, 200));
    }

    if (parsed.pathname.endsWith("/api/v1/auth/logout") && method === "POST") {
      authStatus = {
        ...authStatus,
        authenticated: false,
        actor_label: null,
        csrf_token: null,
      };
      const logoutRes: WebLogoutResult = options.logoutResult ?? {
        logged_out: true,
        end_session_url: "https://sso.ci-hermetic.invalid/logout",
        revocation_propagation: "confirmed",
      };
      return Promise.resolve(makeJsonResponse(logoutRes, 200));
    }

    if (parsed.pathname.endsWith("/api/v1/operations") && method === "GET") {
      const ops: readonly OperationName[] = options.exposedOperations ?? [
        "GetDaemonStatus",
        "GetHealth",
        "GetOverview",
        "ListProjects",
        "CreateProject",
        "ListProviderProfiles",
        "SetProviderProfile",
        "SubscribeEvents",
      ];
      return Promise.resolve(makeJsonResponse(ops, 200));
    }

    if (parsed.pathname.endsWith("/api/v1/markdown") && method === "POST") {
      const rec =
        typeof parsedBody === "object" && parsedBody !== null
          ? (parsedBody as Record<string, unknown>)
          : {};
      const md = typeof rec.markdown === "string" ? rec.markdown : "";
      const ast: MarkdownDocumentAst = buildSafeFallbackMarkdownAst(md);
      return Promise.resolve(makeJsonResponse(ast, 200));
    }

    if (parsed.pathname.endsWith("/api/v1/events") && method === "GET") {
      if (nextSseStatusOverride !== null) {
        const status = nextSseStatusOverride;
        nextSseStatusOverride = null;
        return Promise.resolve(
          makeJsonResponse(
            {
              code: status === 401 || status === 403 ? "CapabilityDenied" : "InternalFailure",
              reason_code: `HTTP_${String(status)}`,
              retry_class: status >= 500 ? "after_backoff" : "never",
              message: `SSE status override ${String(status)}`,
            },
            status,
          ),
        );
      }
      return Promise.resolve(openControlledSseResponse());
    }

    const queryPrefix = "/api/v1/query/";
    const queryIdx = parsed.pathname.indexOf(queryPrefix);
    if (queryIdx !== -1 && method === "POST") {
      const op = decodeURIComponent(parsed.pathname.slice(queryIdx + queryPrefix.length));
      const override = options.queryOverrides?.[op as OperationName];
      if (override) {
        const out = override(parsedBody);
        return Promise.resolve(out instanceof Response ? out : makeJsonResponse(out, 200));
      }
      return Promise.resolve(makeJsonResponse(defaultQueryResult(op), 200));
    }

    const cmdPrefix = "/api/v1/command/";
    const cmdIdx = parsed.pathname.indexOf(cmdPrefix);
    if (cmdIdx !== -1 && method === "POST") {
      const op = decodeURIComponent(parsed.pathname.slice(cmdIdx + cmdPrefix.length));
      const override = options.commandOverrides?.[op as OperationName];
      if (override) {
        const out = override(parsedBody);
        return Promise.resolve(out instanceof Response ? out : makeJsonResponse(out, 200));
      }
      const receipt: CommandReceipt = {
        command_id: "00000000-0000-4000-8000-00000000c001",
        receipt_id: "00000000-0000-4000-8000-00000000r001",
        accepted_at: "2026-12-26T00:00:00Z",
        aggregate_id: HERMETIC_PROJECT_ID,
        new_revision: 2,
        operation_id: null,
        state: "completed",
        event_cursor: { stream_id: HERMETIC_STREAM_ID, sequence: 2 },
        result_ref: null,
      };
      return Promise.resolve(makeJsonResponse(receipt, 200));
    }

    return Promise.resolve(makeJsonResponse({ error: "not_found" }, 404));
  };

  return {
    fetch: fetchImpl,
    calls,
    sseChannels,
    setAuthStatus(next: WebAuthStatus): void {
      authStatus = next;
    },
    failNextSseWith(status: number): void {
      nextSseStatusOverride = status;
    },
  };
}

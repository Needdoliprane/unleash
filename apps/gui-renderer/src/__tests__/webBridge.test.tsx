// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, isTransportDisconnectError } from "../App";
import { RemoteAuthGate } from "../components/RemoteAuthGate";
import { hasTauriInternals } from "../ipc/tauriBridge";
import { PARITY_GROUPS } from "../spaces/registry";
import type { EventCursor, GuiStreamNotification, OperationName } from "../ipc/types";
import {
  DEFAULT_SSE_RECONNECT_DELAYS_MS,
  createSseParser,
  createWebTransportAdapter,
  parseSseEventId,
  parseWebAuthStatus,
  parseWebLogoutResult,
  sanitizeHttpsUrl,
  type ReconnectTimerHandle,
  type WebAuthStatus,
} from "../ipc/webBridge";

const STREAM_ID = "00000000-0000-4000-8000-000000000777";
const PROJECT_ID = "00000000-0000-4000-8000-000000000101";

function makeAuthStatus(overrides: Partial<WebAuthStatus> = {}): WebAuthStatus {
  return {
    auth_mode: "password",
    authenticated: true,
    actor_label: "password:admin",
    csrf_token: "csrf-secret-token-1234",
    unauthenticated_remote_warning: false,
    remote_mode: true,
    secure_context_required_for_clipboard: true,
    capabilities: {
      secret_write_only: false,
      remote_oauth: false,
    },
    ...overrides,
  };
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function createControlledSseResponse(): {
  response: Response;
  push: (chunk: string | Uint8Array) => void;
  close: () => void;
  error: (err: Error) => void;
} {
  const encoder = new TextEncoder();
  let controller: ReadableStreamDefaultController<Uint8Array> | null = null;
  const stream = new ReadableStream<Uint8Array>({
    start(ctrl) {
      controller = ctrl;
    },
  });
  return {
    response: new Response(stream, {
      status: 200,
      headers: { "Content-Type": "text/event-stream; charset=utf-8" },
    }),
    push(chunk: string | Uint8Array) {
      controller?.enqueue(typeof chunk === "string" ? encoder.encode(chunk) : chunk);
    },
    close() {
      controller?.close();
    },
    error(err: Error) {
      controller?.error(err);
    },
  };
}

function getRequestHeaders(call: Parameters<typeof fetch> | undefined): Headers {
  if (!call) {
    throw new Error("Appel fetch attendu");
  }
  return new Headers(call[1]?.headers);
}

const originalSecureContext = Object.getOwnPropertyDescriptor(window, "isSecureContext");

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  window.history.replaceState({}, "", "/");
  window.localStorage.clear();
  window.sessionStorage.clear();
  const win = window as unknown as { __TAURI_INTERNALS__?: unknown };
  delete win.__TAURI_INTERNALS__;
  if (originalSecureContext) {
    Object.defineProperty(window, "isSecureContext", originalSecureContext);
  }
});

describe("Lot 4 — webBridge.ts (HTTP JSON, CSRF, opérations interdites, erreurs & SSE)", () => {
  it("M37 conserve les lectures et écarte les commandes de la session en lecture seule", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(jsonResponse(makeAuthStatus({ read_only: true })))
      .mockResolvedValueOnce(jsonResponse({ result: [] }))
      .mockResolvedValueOnce(jsonResponse(makeAuthStatus({ read_only: false })))
      .mockResolvedValueOnce(jsonResponse({ receipt_id: "ok" }));
    const adapter = createWebTransportAdapter({ fetchImpl: fetchMock });
    const request = {
      project_id: PROJECT_ID,
      aggregate_id: PROJECT_ID,
      expected_revision: 0,
      command_id: "command-1",
      payload: {},
    };
    await adapter.fetchAuthStatus();
    await adapter.executeQuery("GetDaemonStatus", { project_id: null, payload: {} });
    const commands = new Set(
      PARITY_GROUPS.flatMap((group) =>
        group.operations.filter(({ kind }) => kind === "command").map(({ operation }) => operation),
      ),
    );
    expect(commands.size).toBe(108);
    for (const op of commands) {
      await expect(adapter.submitCommand(op, request)).rejects.toMatchObject({
        code: "CapabilityDenied",
        retry_class: "never",
      });
    }
    expect(fetchMock).toHaveBeenCalledTimes(2);
    await adapter.fetchAuthStatus();
    expect((await adapter.submitCommand("CreateProject", request)).receipt_id).toBe("ok");
  });

  it("transmet credentials same-origin, X-Unleash-CSRF, exclut les 4 opérations interdites et garde completeNativeSecretImport undefined", async () => {
    const fetchMock = vi.fn<typeof fetch>();
    fetchMock
      .mockResolvedValueOnce(jsonResponse(["GetOverview", "ListProjects"]))
      .mockResolvedValueOnce(
        jsonResponse({
          request_id: "req-1",
          watermark: { stream_id: STREAM_ID, sequence: 12 },
          result: { mode: "ready" },
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          receipt_id: "rcpt-1",
          command_id: "cmd-1",
          accepted_at: "2026-12-07T00:00:00Z",
          aggregate_id: PROJECT_ID,
          new_revision: 1,
          operation_id: null,
          state: "accepted",
          event_cursor: { stream_id: STREAM_ID, sequence: 13 },
          result_ref: null,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          truncated: false,
          total_nodes: 1,
          blocked_raw_html_count: 0,
          blocked_url_count: 0,
          blocks: [{ kind: "paragraph", children: [{ kind: "text", text: "ok" }] }],
        }),
      );

    const adapter = createWebTransportAdapter({ fetchImpl: fetchMock });
    adapter.setCsrfToken("tok-abc-987");

    // Fail-closed par défaut pour les secrets navigateur (`ADR-27` / `INV-052`)
    expect(adapter.completeNativeSecretImport).toBeUndefined();
    expect("completeNativeSecretImport" in adapter).toBe(false);

    // Les 4 opérations internes sont refusées sans aucun appel réseau
    const forbidden: OperationName[] = [
      "Hello",
      "RecordClaim",
      "RecordObservation",
      "RecordJudgment",
    ];
    for (const op of forbidden) {
      await expect(adapter.executeQuery(op, { project_id: null, payload: {} })).rejects.toThrow(
        /Opération interdite/,
      );
      await expect(
        adapter.submitCommand(op, {
          project_id: null,
          aggregate_id: PROJECT_ID,
          expected_revision: 0,
          command_id: "cmd-forbid",
          payload: {},
        }),
      ).rejects.toThrow(/Opération interdite/);
    }
    expect(fetchMock).not.toHaveBeenCalled();

    const ops = await adapter.listExposedOperations();
    expect(ops).toEqual(["GetOverview", "ListProjects"]);

    const queryRes = await adapter.executeQuery("GetDaemonStatus", {
      project_id: null,
      payload: {},
    });
    expect(queryRes.request_id).toBe("req-1");

    const receipt = await adapter.submitCommand("CreateProject", {
      project_id: PROJECT_ID,
      aggregate_id: PROJECT_ID,
      expected_revision: 0,
      command_id: "cmd-1",
      payload: { name: "Atlas" },
    });
    expect(receipt.receipt_id).toBe("rcpt-1");

    const ast = await adapter.renderMarkdownAst("# Bonjour");
    expect(ast.total_nodes).toBe(1);

    expect(fetchMock).toHaveBeenCalledTimes(4);
    const [opsCall, queryCall, cmdCall, mdCall] = fetchMock.mock.calls;
    expect(opsCall?.[0]).toBe("/api/v1/operations");
    expect(opsCall?.[1]?.credentials).toBe("same-origin");

    expect(queryCall?.[0]).toBe("/api/v1/query/GetDaemonStatus");
    expect(queryCall?.[1]?.method).toBe("POST");
    expect(queryCall?.[1]?.credentials).toBe("same-origin");
    expect(getRequestHeaders(queryCall).get("X-Unleash-CSRF")).toBe("tok-abc-987");

    expect(cmdCall?.[0]).toBe("/api/v1/command/CreateProject");
    expect(cmdCall?.[1]?.credentials).toBe("same-origin");
    expect(getRequestHeaders(cmdCall).get("X-Unleash-CSRF")).toBe("tok-abc-987");

    expect(mdCall?.[0]).toBe("/api/v1/markdown");
    expect(mdCall?.[1]?.credentials).toBe("same-origin");
    expect(getRequestHeaders(mdCall).get("X-Unleash-CSRF")).toBe("tok-abc-987");
  });

  it("remonte Service indisponible sur erreur réseau, notifie onAuthRequired sur 401 et assainit les URLs HTTPS", async () => {
    const onAuthRequired = vi.fn();
    const fetchMock = vi.fn<typeof fetch>();
    fetchMock
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockResolvedValueOnce(
        jsonResponse(
          {
            code: "CapabilityDenied",
            reason_code: null,
            retry_class: "never",
            message: "Session expirée",
          },
          401,
        ),
      )
      .mockResolvedValueOnce(
        jsonResponse(
          {
            code: "RateLimited",
            reason_code: null,
            retry_class: "after_backoff",
            message: "Trop de tentatives",
          },
          429,
        ),
      );

    const adapter = createWebTransportAdapter({ fetchImpl: fetchMock, onAuthRequired });

    let networkError: unknown = null;
    try {
      await adapter.executeQuery("GetOverview", { project_id: null, payload: {} });
    } catch (err) {
      networkError = err;
    }
    expect(networkError).toBeInstanceOf(Error);
    expect((networkError as Error).message).toBe("Service indisponible");
    expect(isTransportDisconnectError(networkError)).toBe(true);
    expect(onAuthRequired).not.toHaveBeenCalled();

    await expect(
      adapter.executeQuery("GetOverview", { project_id: null, payload: {} }),
    ).rejects.toThrow("Session expirée");
    expect(onAuthRequired).toHaveBeenCalledOnce();

    // 429 sur login ne déclenche pas onAuthRequired
    await expect(adapter.login({ username: "admin", password: "wrong" })).rejects.toThrow(
      "Trop de tentatives",
    );
    expect(onAuthRequired).toHaveBeenCalledOnce();

    // Validation stricte URL HTTPS de fin de session OIDC + assainissement dès parseWebLogoutResult
    expect(sanitizeHttpsUrl("https://sso.example.com/logout")).toBe(
      "https://sso.example.com/logout",
    );
    expect(sanitizeHttpsUrl("http://sso.example.com/logout")).toBeNull();
    expect(sanitizeHttpsUrl("javascript:alert(1)")).toBeNull();
    expect(sanitizeHttpsUrl("https://user:secret@sso.example.com/logout")).toBeNull();
    expect(
      parseWebLogoutResult({
        logged_out: true,
        end_session_url: "https://sso.example.com/logout",
        revocation_propagation: "confirmed",
      }),
    ).toEqual({
      logged_out: true,
      end_session_url: "https://sso.example.com/logout",
      revocation_propagation: "confirmed",
    });
    expect(
      parseWebLogoutResult({
        logged_out: true,
        end_session_url: "javascript:alert(1)",
        revocation_propagation: "local_only",
      }),
    ).toEqual({
      logged_out: true,
      end_session_url: null,
      revocation_propagation: "local_only",
    });
    expect(
      parseWebLogoutResult({
        logged_out: true,
        end_session_url: "http://sso.example.com/logout",
        revocation_propagation: "pending_propagation",
      }),
    ).toEqual({
      logged_out: true,
      end_session_url: null,
      revocation_propagation: "pending_propagation",
    });
    expect(
      parseWebLogoutResult({
        logged_out: true,
        end_session_url: null,
        revocation_propagation: "failed",
      }),
    ).toEqual({
      logged_out: true,
      end_session_url: null,
      revocation_propagation: "failed",
    });
    // ASTRA-144 : une réponse absente, incomplète ou invalide ne vaut JAMAIS confirmation globale.
    expect(
      parseWebLogoutResult({
        logged_out: true,
        end_session_url: "https://sso.example.com/logout",
      }),
    ).toEqual({
      logged_out: true,
      end_session_url: "https://sso.example.com/logout",
      revocation_propagation: "unconfirmed",
    });
    expect(
      parseWebLogoutResult({
        logged_out: true,
        end_session_url: null,
        revocation_propagation: "bogus_status",
      }),
    ).toEqual({
      logged_out: true,
      end_session_url: null,
      revocation_propagation: "unconfirmed",
    });
    expect(parseWebLogoutResult(null)).toEqual({
      logged_out: true,
      end_session_url: null,
      revocation_propagation: "unconfirmed",
    });
    expect(parseWebAuthStatus({ invalid: true })).toBeNull();

    // Tolérance aux champs optionnels de /api/v1/auth/status (défauts sûrs) + rejet si type invalide
    expect(
      parseWebAuthStatus({
        auth_mode: "password",
        authenticated: false,
        actor_label: null,
        csrf_token: null,
        capabilities: { secret_write_only: false, remote_oauth: false },
      }),
    ).toEqual({
      auth_mode: "password",
      authenticated: false,
      actor_label: null,
      csrf_token: null,
      unauthenticated_remote_warning: false,
      remote_mode: false,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
    });
    expect(
      parseWebAuthStatus({
        auth_mode: "password",
        authenticated: true,
        actor_label: "password:admin",
        csrf_token: "csrf-1",
        remote_mode: "yes",
        capabilities: { secret_write_only: false, remote_oauth: false },
      }),
    ).toBeNull();
  });

  it("parse un flux SSE incrémental avec chunks UTF-8 coupés, \\r\\n\\r\\n coupé, : keepalive et id: (avec hasId)", () => {
    const frames: Array<{ id: string | null; hasId: boolean; event: string | null; data: string }> =
      [];
    const parser = createSseParser((frame) => {
      frames.push(frame);
    });

    const encoder = new TextEncoder();
    // Caractères multi-octets "Événement 🚀" coupés au milieu de leurs octets UTF-8
    const payloadBytes = encoder.encode(`id: ${STREAM_ID}:42\r\ndata: {"label":"Événement 🚀"}\r`);
    const splitPoint = payloadBytes.indexOf(0xf0) + 2; // coupe le codepoint 🚀 (4 octets) en deux
    parser.feed(encoder.encode(": keepalive\n\n"));
    parser.feed(payloadBytes.slice(0, splitPoint));
    parser.feed(payloadBytes.slice(splitPoint));
    // Termine \r\n\r\n coupé entre chunks + deuxième événement multi-lignes SANS id:
    parser.feed(encoder.encode('\n\r\n: keepalive\r\n\r\ndata: {"a":1,\ndata: "b":2}\n\n'));
    parser.flush();

    expect(frames).toHaveLength(2);
    expect(frames[0]).toEqual({
      id: `${STREAM_ID}:42`,
      hasId: true,
      event: null,
      data: '{"label":"Événement 🚀"}',
    });
    expect(frames[1]).toEqual({
      id: `${STREAM_ID}:42`,
      hasId: false,
      event: null,
      data: '{"a":1,\n"b":2}',
    });
    expect(parseSseEventId(`${STREAM_ID}:42`)).toEqual({
      stream_id: STREAM_ID,
      sequence: 42,
    });
    expect(parseSseEventId("invalid-without-colon")).toBeNull();
  });

  it("streame SSE via fetch(), reprend sur EventCursor + Last-Event-ID avec backoff borné, propage ResyncRequired et annule tout sur close()", async () => {
    const scheduled: Array<{ fn: () => void; delayMs: number; cancelled: boolean }> = [];
    const scheduleReconnect = (fn: () => void, delayMs: number): ReconnectTimerHandle => {
      const entry = { fn, delayMs, cancelled: false };
      scheduled.push(entry);
      return scheduled.length;
    };
    const cancelReconnect = (handle: ReconnectTimerHandle): void => {
      const idx = Number(handle) - 1;
      const entry = scheduled[idx];
      if (entry) {
        entry.cancelled = true;
      }
    };

    const firstStream = createControlledSseResponse();
    const secondStream = createControlledSseResponse();
    const thirdStream = createControlledSseResponse();
    const abortSignals: AbortSignal[] = [];

    const fetchMock = vi.fn<typeof fetch>((_input, init) => {
      if (init?.signal) {
        abortSignals.push(init.signal);
      }
      const callIdx = fetchMock.mock.calls.length;
      if (callIdx === 1) return Promise.resolve(firstStream.response);
      if (callIdx === 2) return Promise.reject(new TypeError("Network down"));
      if (callIdx === 3) return Promise.resolve(secondStream.response);
      return Promise.resolve(thirdStream.response);
    });

    const adapter = createWebTransportAdapter({
      fetchImpl: fetchMock,
      reconnectDelaysMs: DEFAULT_SSE_RECONNECT_DELAYS_MS,
      scheduleReconnect,
      cancelReconnect,
    });
    adapter.setCsrfToken("csrf-sse-1");

    const received: GuiStreamNotification[] = [];
    const sub = await adapter.subscribeEvents(
      { project_id: PROJECT_ID, aggregate_id: null, batch_limit: 50 },
      (n) => {
        received.push(n);
      },
    );

    // 1er appel : URL + en-têtes SSE + X-Unleash-CSRF + same-origin (pas de Last-Event-ID)
    const firstCall = fetchMock.mock.calls[0];
    expect(firstCall?.[0]).toBe(`/api/v1/events?project_id=${PROJECT_ID}&batch_limit=50`);
    expect(firstCall?.[1]?.credentials).toBe("same-origin");
    expect(getRequestHeaders(firstCall).get("Accept")).toBe("text/event-stream");
    expect(getRequestHeaders(firstCall).get("X-Unleash-CSRF")).toBe("csrf-sse-1");
    expect(getRequestHeaders(firstCall).get("Last-Event-ID")).toBeNull();

    const watermark1: EventCursor = { stream_id: STREAM_ID, sequence: 10 };
    const cursor2: EventCursor = { stream_id: STREAM_ID, sequence: 15 };
    firstStream.push(
      `id: ${STREAM_ID}:10\ndata: ${JSON.stringify({
        kind: "snapshot_loaded",
        watermark: watermark1,
        snapshot: { ok: true },
        resync_reason: null,
      })}\n\n`,
    );
    firstStream.push(
      `: keepalive\n\nid: ${STREAM_ID}:15\ndata: ${JSON.stringify({
        kind: "events",
        events: [],
        cursor: cursor2,
      })}\n\n`,
    );

    await waitFor(() => {
      expect(received).toHaveLength(2);
    });
    expect(sub.cursor).toEqual(cursor2);

    // Coupure EOF transitoire -> planifie backoff 1000ms sans émettre disconnected avant échec de reprise
    firstStream.close();
    await waitFor(() => {
      expect(scheduled).toHaveLength(1);
    });
    expect(received).toHaveLength(2);
    expect(scheduled[0]?.delayMs).toBe(1000);

    // 1re reconnexion échoue réseau -> émet disconnected et backoff passe à 2000ms
    scheduled[0]?.fn();
    await waitFor(() => {
      expect(received[2]?.kind).toBe("disconnected");
      expect(scheduled).toHaveLength(2);
    });
    expect(scheduled[1]?.delayMs).toBe(2000);

    // Vérifie que la reconnexion transmet stream_id, after_sequence et Last-Event-ID
    const reconnectCall1 = fetchMock.mock.calls[1];
    expect(reconnectCall1?.[0]).toBe(
      `/api/v1/events?project_id=${PROJECT_ID}&batch_limit=50&stream_id=${STREAM_ID}&after_sequence=15`,
    );
    expect(getRequestHeaders(reconnectCall1).get("Last-Event-ID")).toBe(`${STREAM_ID}:15`);
    expect(getRequestHeaders(reconnectCall1).get("X-Unleash-CSRF")).toBe("csrf-sse-1");

    // 2e reconnexion réussit et renvoie SnapshotLoaded avec resync_reason="ResyncRequired"
    scheduled[1]?.fn();
    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledTimes(3);
    });

    const resyncWatermark: EventCursor = { stream_id: STREAM_ID, sequence: 99 };
    secondStream.push(
      `id: ${STREAM_ID}:99\ndata: ${JSON.stringify({
        kind: "snapshot_loaded",
        watermark: resyncWatermark,
        snapshot: { resynced: true },
        resync_reason: "ResyncRequired",
      })}\n\n`,
    );

    await waitFor(() => {
      expect(received).toHaveLength(4);
    });
    expect(received[3]).toEqual({
      kind: "snapshot_loaded",
      watermark: resyncWatermark,
      snapshot: { resynced: true },
      resync_reason: "ResyncRequired",
    });
    expect(sub.cursor).toEqual(resyncWatermark);

    // Nouvelle coupure -> backoff réinitialisé à 1000ms puis annulé immédiatement par close()
    secondStream.close();
    await waitFor(() => {
      expect(scheduled).toHaveLength(3);
    });
    expect(scheduled[2]?.delayMs).toBe(1000);

    sub.close();
    expect(scheduled[2]?.cancelled).toBe(true);
    expect(abortSignals.at(-1)?.aborted).toBe(true);
  });

  it("M37 ignore les lots SSE périmés et isole les changements de run et le rechargement", async () => {
    const streams = [
      createControlledSseResponse(),
      createControlledSseResponse(),
      createControlledSseResponse(),
    ] as const;
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(streams[0].response)
      .mockResolvedValueOnce(streams[1].response)
      .mockResolvedValueOnce(streams[2].response);
    const make = () => createWebTransportAdapter({ fetchImpl: fetchMock });
    const bridge = make();
    const seen: number[] = [];
    const subscribe = (transport: ReturnType<typeof make>, aggregate_id: string) =>
      transport.subscribeEvents({ project_id: PROJECT_ID, aggregate_id, batch_limit: 20 }, (n) => {
        if (n.kind === "events") seen.push(n.cursor.sequence);
      });
    const batch = (sequence: number) =>
      "id: " +
      STREAM_ID +
      ":" +
      String(sequence) +
      "\ndata: " +
      JSON.stringify({ kind: "events", events: [], cursor: { stream_id: STREAM_ID, sequence } }) +
      "\n\n";
    const first = await subscribe(bridge, "00000000-0000-4000-8000-000000000001");
    streams[0].push(batch(15) + batch(12));
    await waitFor(() => {
      expect(seen).toContain(15);
    });
    expect(first.cursor.sequence).toBe(15);
    first.close();
    const second = await subscribe(bridge, "00000000-0000-4000-8000-000000000002");
    streams[0].push(batch(20));
    streams[1].push(batch(4));
    await waitFor(() => {
      expect(seen).toEqual([15, 4]);
    });
    second.close();
    const fresh = await subscribe(make(), "00000000-0000-4000-8000-000000000002");
    streams[2].push(batch(2));
    await waitFor(() => {
      expect(seen).toEqual([15, 4, 2]);
    });
    fresh.close();
    for (const call of fetchMock.mock.calls) {
      expect(getRequestHeaders(call).get("Last-Event-ID")).toBeNull();
      expect(call[1]?.signal?.aborted).toBe(true);
    }
    // La trame tardive sur le premier flux a déjà entraîné reader.cancel().
    streams[1].close();
    streams[2].close();
  });

  it("arrête les reconnexions SSE et déclenche onAuthRequired si la reconnexion reçoit HTTP 401", async () => {
    const scheduled: Array<{ fn: () => void; delayMs: number }> = [];
    const onAuthRequired = vi.fn();
    const firstStream = createControlledSseResponse();
    const fetchMock = vi.fn<typeof fetch>();
    fetchMock
      .mockResolvedValueOnce(firstStream.response)
      .mockResolvedValueOnce(jsonResponse({ message: "Expiré" }, 401));

    const adapter = createWebTransportAdapter({
      fetchImpl: fetchMock,
      onAuthRequired,
      scheduleReconnect: (fn, delayMs) => {
        scheduled.push({ fn, delayMs });
        return scheduled.length;
      },
      cancelReconnect: () => {},
    });

    const received: GuiStreamNotification[] = [];
    const sub = await adapter.subscribeEvents(
      { project_id: null, aggregate_id: null, batch_limit: 20 },
      (n) => received.push(n),
    );
    firstStream.close();

    await waitFor(() => {
      expect(scheduled).toHaveLength(1);
    });
    scheduled[0]?.fn();

    await waitFor(() => {
      expect(onAuthRequired).toHaveBeenCalledOnce();
    });
    // Aucune nouvelle reconnexion planifiée après 401
    expect(scheduled).toHaveLength(1);
    sub.close();
  });

  it("plafonne le backoff exponentiel SSE exactement sur 1s -> 2s -> 4s -> 8s -> 15s -> 15s", async () => {
    const delays: number[] = [];
    const callbacks: Array<() => void> = [];
    const firstStream = createControlledSseResponse();
    const fetchMock = vi.fn<typeof fetch>();
    fetchMock.mockResolvedValueOnce(firstStream.response);
    for (let i = 0; i < 6; i += 1) {
      fetchMock.mockRejectedValueOnce(new TypeError("offline"));
    }

    const adapter = createWebTransportAdapter({
      fetchImpl: fetchMock,
      reconnectDelaysMs: DEFAULT_SSE_RECONNECT_DELAYS_MS,
      scheduleReconnect: (fn, delayMs) => {
        delays.push(delayMs);
        callbacks.push(fn);
        return callbacks.length;
      },
      cancelReconnect: () => {},
    });

    const sub = await adapter.subscribeEvents(
      { project_id: null, aggregate_id: null, batch_limit: 10 },
      () => {},
    );
    firstStream.close();

    for (let attempt = 0; attempt < 5; attempt += 1) {
      await waitFor(() => {
        expect(callbacks).toHaveLength(attempt + 1);
      });
      callbacks[attempt]?.();
    }
    await waitFor(() => {
      expect(delays).toHaveLength(6);
    });
    expect(delays).toEqual([1000, 2000, 4000, 8000, 15000, 15000]);
    sub.close();
  });

  it("reprend sur EOF transitoire sans émettre disconnected, ne régresse pas lastCursor sur trame disconnected/sans id: et n'appelle pas onAuthRequired après close()", async () => {
    const scheduled: Array<{ fn: () => void; delayMs: number }> = [];
    const onAuthRequired = vi.fn();
    const firstStream = createControlledSseResponse();
    const secondStream = createControlledSseResponse();
    const delayed401: { resolve: ((res: Response) => void) | null } = { resolve: null };

    const fetchMock = vi.fn<typeof fetch>(() => {
      const idx = fetchMock.mock.calls.length;
      if (idx === 1) return Promise.resolve(firstStream.response);
      if (idx === 2) return Promise.resolve(secondStream.response);
      return new Promise<Response>((resolve) => {
        delayed401.resolve = resolve;
      });
    });

    const adapter = createWebTransportAdapter({
      fetchImpl: fetchMock,
      onAuthRequired,
      scheduleReconnect: (fn, delayMs) => {
        scheduled.push({ fn, delayMs });
        return scheduled.length;
      },
      cancelReconnect: () => {},
    });
    adapter.setCsrfToken("csrf-sse-resume");

    const received: GuiStreamNotification[] = [];
    const sub = await adapter.subscribeEvents(
      { project_id: PROJECT_ID, aggregate_id: null, batch_limit: 20 },
      (n) => received.push(n),
    );

    // 1. Snapshot à seq 10 avec id:, puis events à seq 15 SANS ligne id:
    firstStream.push(
      `id: ${STREAM_ID}:10\ndata: ${JSON.stringify({
        kind: "snapshot_loaded",
        watermark: { stream_id: STREAM_ID, sequence: 10 },
        snapshot: {},
        resync_reason: null,
      })}\n\n`,
    );
    firstStream.push(
      `data: ${JSON.stringify({
        kind: "events",
        events: [],
        cursor: { stream_id: STREAM_ID, sequence: 15 },
      })}\n\n`,
    );
    await waitFor(() => {
      expect(received).toHaveLength(2);
    });
    expect(sub.cursor).toEqual({ stream_id: STREAM_ID, sequence: 15 });

    // 2. Coupure EOF transitoire suivie d'une reprise réussie : aucun événement `disconnected` émis !
    firstStream.close();
    await waitFor(() => {
      expect(scheduled).toHaveLength(1);
    });
    expect(received.some((item) => item.kind === "disconnected")).toBe(false);

    scheduled[0]?.fn();
    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledTimes(2);
    });
    const resumeCall = fetchMock.mock.calls[1];
    expect(resumeCall?.[0]).toBe(
      `/api/v1/events?project_id=${PROJECT_ID}&batch_limit=20&stream_id=${STREAM_ID}&after_sequence=15`,
    );
    expect(getRequestHeaders(resumeCall).get("Last-Event-ID")).toBe(`${STREAM_ID}:15`);

    // 3. Réception d'un event à seq 18 puis d'une trame `disconnected` sans id: (ne doit pas régresser le curseur)
    secondStream.push(
      `data: ${JSON.stringify({
        kind: "events",
        events: [],
        cursor: { stream_id: STREAM_ID, sequence: 18 },
      })}\n\n`,
    );
    secondStream.push(
      `data: ${JSON.stringify({
        kind: "disconnected",
        reason: "Rotation backend",
      })}\n\n`,
    );
    await waitFor(() => {
      expect(received).toHaveLength(4);
    });
    expect(received[2]?.kind).toBe("events");
    expect(received[3]?.kind).toBe("disconnected");
    expect(sub.cursor).toEqual({ stream_id: STREAM_ID, sequence: 18 });

    // 4. Reconnexion qui répond 401 APRÈS sub.close() -> onAuthRequired NE doit PAS être appelé
    secondStream.close();
    await waitFor(() => {
      expect(scheduled).toHaveLength(2);
    });
    scheduled[1]?.fn();
    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledTimes(3);
    });
    const thirdCall = fetchMock.mock.calls[2];
    expect(thirdCall?.[0]).toContain("after_sequence=18");
    expect(getRequestHeaders(thirdCall).get("Last-Event-ID")).toBe(`${STREAM_ID}:18`);

    sub.close();
    delayed401.resolve?.(jsonResponse({ message: "Expiré" }, 401));
    await Promise.resolve();
    await Promise.resolve();
    expect(onAuthRequired).not.toHaveBeenCalled();
  });
});

describe("Lot 4 — RemoteAuthGate.tsx (modes auth, accessibilité WCAG 2.2 AA, CSP)", () => {
  it("rend le formulaire password accessible, gère bascule visibilité, collage, erreurs avec focus et zéro style inline", async () => {
    const user = userEvent.setup();
    const onSubmitLogin = vi.fn<() => Promise<WebAuthStatus>>();
    const onAuthenticated = vi.fn();
    const status = makeAuthStatus({ authenticated: false, actor_label: null });

    const { container } = render(
      <RemoteAuthGate
        authStatus={status}
        theme="light"
        onSubmitLogin={onSubmitLogin}
        onAuthenticated={onAuthenticated}
        onRetryStatus={vi.fn()}
      />,
    );

    // Zéro attribut style statique (CSP stricte)
    expect(container.querySelector("[style]")).toBeNull();

    const usernameInput = screen.getByLabelText("Identifiant");
    const passwordInput = screen.getByLabelText("Mot de passe");
    expect(usernameInput).toHaveAttribute("autocomplete", "username");
    expect(usernameInput).toHaveAttribute("spellcheck", "false");
    expect(usernameInput).toHaveAttribute("autocapitalize", "none");
    expect(usernameInput).toHaveAttribute("autocorrect", "off");
    expect(usernameInput).toHaveAttribute("aria-invalid", "false");
    expect(usernameInput).not.toHaveAttribute("aria-describedby");

    expect(passwordInput).toHaveAttribute("type", "password");
    expect(passwordInput).toHaveAttribute("autocomplete", "current-password");
    expect(passwordInput).toHaveAttribute("aria-invalid", "false");
    expect(passwordInput).not.toHaveAttribute("aria-describedby");

    // Soumission vide -> focus déplacé sur Identifiant + role="alert" + aria-describedby
    await user.click(screen.getByTestId("remote-auth-submit"));
    const alert1 = await screen.findByRole("alert");
    expect(alert1).toHaveTextContent(/Saisissez votre identifiant/i);
    expect(usernameInput).toHaveFocus();
    expect(usernameInput).toHaveAttribute("aria-invalid", "true");
    expect(usernameInput).toHaveAttribute("aria-describedby", "remote-auth-error");

    // Bascule Afficher / Masquer le mot de passe
    const toggleBtn = screen.getByTestId("remote-auth-password-toggle");
    expect(toggleBtn).toHaveAttribute("aria-pressed", "false");
    await user.click(toggleBtn);
    expect(passwordInput).toHaveAttribute("type", "text");
    expect(toggleBtn).toHaveAttribute("aria-pressed", "true");
    await user.click(toggleBtn);
    expect(passwordInput).toHaveAttribute("type", "password");

    // Collage autorisé + échec 401 serveur -> focus sur mot de passe
    onSubmitLogin.mockRejectedValueOnce(new Error("Identifiants incorrects"));
    await user.type(usernameInput, "admin");
    await user.click(passwordInput);
    await user.paste("pasted-pass-123");
    expect(passwordInput).toHaveValue("pasted-pass-123");

    await user.click(screen.getByTestId("remote-auth-submit"));
    expect(await screen.findByRole("alert")).toHaveTextContent("Identifiants incorrects");
    expect(passwordInput).toHaveFocus();
    expect(passwordInput).toHaveAttribute("aria-invalid", "true");
    expect(passwordInput).toHaveAttribute("aria-describedby", "remote-auth-error");

    // Succès login
    const authenticatedStatus = makeAuthStatus({ authenticated: true });
    onSubmitLogin.mockResolvedValueOnce(authenticatedStatus);
    await user.click(screen.getByTestId("remote-auth-submit"));
    await waitFor(() => {
      expect(onAuthenticated).toHaveBeenCalledWith(authenticatedStatus);
    });
  });

  it("rend les modes one_time_code, oidc (navigation + end_session_url assainie) et trusted_proxy", async () => {
    const user = userEvent.setup();
    const onSubmitLogin = vi.fn().mockResolvedValue(
      makeAuthStatus({
        auth_mode: "one_time_code",
        authenticated: true,
        actor_label: "otp:ab12cd",
      }),
    );
    const onAuthenticated = vi.fn();

    const { rerender } = render(
      <RemoteAuthGate
        authStatus={makeAuthStatus({
          auth_mode: "one_time_code",
          authenticated: false,
          actor_label: null,
        })}
        theme="dark"
        onSubmitLogin={onSubmitLogin}
        onAuthenticated={onAuthenticated}
        onRetryStatus={vi.fn()}
      />,
    );

    const otpInput = screen.getByLabelText("Code à usage unique");
    expect(otpInput).toHaveAttribute("autocomplete", "one-time-code");
    expect(otpInput).toHaveAttribute("inputmode", "text");
    expect(otpInput).toHaveAttribute("aria-describedby", "remote-auth-otp-hint");
    await user.click(otpInput);
    await user.paste("ABCD-1234-EFGH");
    await user.click(screen.getByTestId("remote-auth-submit"));
    await waitFor(() => {
      expect(onSubmitLogin).toHaveBeenCalledWith({ code: "ABCD-1234-EFGH" });
      expect(onAuthenticated).toHaveBeenCalledOnce();
    });

    // Mode OIDC avec URL de fin de session HTTPS valide vs URL dangereuse rejetée
    const onNavigateUrl = vi.fn();
    rerender(
      <RemoteAuthGate
        authStatus={makeAuthStatus({
          auth_mode: "oidc",
          authenticated: false,
          actor_label: null,
        })}
        theme="light"
        onSubmitLogin={onSubmitLogin}
        onAuthenticated={onAuthenticated}
        onRetryStatus={vi.fn()}
        onNavigateUrl={onNavigateUrl}
        postLogoutEndSessionUrl="https://sso.example.com/realms/ovpt/protocol/openid-connect/logout"
      />,
    );
    await user.click(screen.getByTestId("remote-auth-oidc-button"));
    expect(onNavigateUrl).toHaveBeenCalledWith("/api/v1/auth/oidc/login");
    const endLink = screen.getByTestId("oidc-end-session-link");
    expect(endLink).toHaveAttribute(
      "href",
      "https://sso.example.com/realms/ovpt/protocol/openid-connect/logout",
    );

    // URL non-HTTPS ou javascript: jamais rendue
    rerender(
      <RemoteAuthGate
        authStatus={makeAuthStatus({
          auth_mode: "oidc",
          authenticated: false,
          actor_label: null,
        })}
        theme="light"
        onSubmitLogin={onSubmitLogin}
        onAuthenticated={onAuthenticated}
        onRetryStatus={vi.fn()}
        postLogoutEndSessionUrl="javascript:alert(1)"
      />,
    );
    expect(screen.queryByTestId("oidc-end-session-link")).not.toBeInTheDocument();

    // Mode trusted_proxy
    const onRetryStatus = vi.fn();
    rerender(
      <RemoteAuthGate
        authStatus={makeAuthStatus({
          auth_mode: "trusted_proxy",
          authenticated: false,
          actor_label: null,
        })}
        theme="light"
        onSubmitLogin={onSubmitLogin}
        onAuthenticated={onAuthenticated}
        onRetryStatus={onRetryStatus}
      />,
    );
    await user.click(screen.getByTestId("remote-auth-retry-button"));
    expect(onRetryStatus).toHaveBeenCalledOnce();
  });
});

describe("Lot 4 — Intégration App.tsx & TopBar.tsx (sélection auto, auth gate, bandeau none, 401 & logout)", () => {
  it("M37 signale le mode lecteur et désactive la création dans la barre de navigation", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn<typeof fetch>((input) =>
        Promise.resolve(
          jsonResponse(
            (typeof input === "string"
              ? input
              : input instanceof URL
                ? input.href
                : input.url
            ).endsWith("/auth/status")
              ? makeAuthStatus({ auth_mode: "oidc", read_only: true })
              : { request_id: "r1", watermark: { stream_id: STREAM_ID, sequence: 1 }, result: [] },
          ),
        ),
      ),
    );
    render(<App />);
    const banner = within(await screen.findByRole("banner"));
    await waitFor(() => {
      expect(banner.getByTestId("connection-status-badge")).toHaveTextContent(/lecture seule/i);
    });
    expect(banner.getByRole("button", { name: "Nouveau projet" })).toBeDisabled();
    expect(banner.getByRole("button", { name: "Ajouter un espace de travail" })).toBeDisabled();
  });

  it("sélectionne Tauri quand __TAURI_INTERNALS__ est présent et ne sonde pas /api/v1/auth/status", async () => {
    const invokeMock = vi.fn().mockResolvedValue({
      request_id: "tauri-1",
      watermark: { stream_id: STREAM_ID, sequence: 1 },
      result: { mode: "ready" },
    });
    const win = window as unknown as { __TAURI_INTERNALS__?: Record<string, unknown> };
    win.__TAURI_INTERNALS__ = { invoke: invokeMock };
    expect(hasTauriInternals()).toBe(true);

    const fetchMock = vi.fn<typeof fetch>();
    vi.stubGlobal("fetch", fetchMock);

    render(<App />);
    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalled();
    });
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("n'active pas le pont Web ni /api/v1/auth/status lorsque ?demo=1 est actif", async () => {
    window.history.replaceState({}, "", "/?demo=1");
    const fetchMock = vi.fn<typeof fetch>();
    vi.stubGlobal("fetch", fetchMock);

    render(<App agentCount={2} eventTotalCount={4} diffLineCount={4} />);
    expect(await screen.findByTestId("demo-mode-banner")).toBeInTheDocument();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("affiche RemoteAuthGate puis le shell authentifié, l'acteur, les limites distantes, gère la déconnexion et une expiration 401 sans rien stocker dans Web Storage", async () => {
    Object.defineProperty(window, "isSecureContext", {
      value: false,
      configurable: true,
    });

    let authenticated = false;
    let expireNextQuery = false;
    const canaryCsrf = "CSRF_CANARY_TOKEN_55aa99";

    const fetchMock = vi.fn<typeof fetch>((input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      const headers = new Headers(init?.headers);

      if (url === "/api/v1/auth/status") {
        return Promise.resolve(
          jsonResponse(
            makeAuthStatus({
              auth_mode: "password",
              authenticated,
              actor_label: authenticated ? "password:louis" : null,
              csrf_token: authenticated ? canaryCsrf : null,
            }),
          ),
        );
      }
      if (url === "/api/v1/auth/login") {
        authenticated = true;
        return Promise.resolve(
          jsonResponse(
            makeAuthStatus({
              auth_mode: "password",
              authenticated: true,
              actor_label: "password:louis",
              csrf_token: canaryCsrf,
            }),
          ),
        );
      }
      if (url === "/api/v1/auth/logout") {
        expect(headers.get("X-Unleash-CSRF")).toBe(canaryCsrf);
        authenticated = false;
        return Promise.resolve(
          jsonResponse({
            logged_out: true,
            end_session_url: "https://sso.example.com/logout",
          }),
        );
      }
      if (url.startsWith("/api/v1/query/") || url.startsWith("/api/v1/command/")) {
        if (!authenticated || expireNextQuery) {
          authenticated = false;
          expireNextQuery = false;
          return Promise.resolve(
            jsonResponse(
              {
                code: "CapabilityDenied",
                reason_code: null,
                retry_class: "never",
                message: "Session expirée",
              },
              401,
            ),
          );
        }
        if (url === "/api/v1/query/GetDaemonStatus") {
          return Promise.resolve(
            jsonResponse({
              request_id: "r-status",
              watermark: { stream_id: STREAM_ID, sequence: 1 },
              result: { mode: "ready" },
            }),
          );
        }
        if (url === "/api/v1/query/ListProjects") {
          return Promise.resolve(
            jsonResponse({
              request_id: "r-proj",
              watermark: { stream_id: STREAM_ID, sequence: 1 },
              result: [],
            }),
          );
        }
        return Promise.resolve(
          jsonResponse({
            request_id: "r-other",
            watermark: { stream_id: STREAM_ID, sequence: 1 },
            result: { items: [], next_cursor: null },
          }),
        );
      }
      return Promise.resolve(jsonResponse({ message: "Not found" }, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const user = userEvent.setup();
    render(<App />);

    // 1. Écran de connexion affiché car authenticated=false
    expect(await screen.findByTestId("remote-auth-gate")).toBeInTheDocument();

    // 2. Connexion par identifiant / mot de passe
    await user.type(screen.getByLabelText("Identifiant"), "louis");
    await user.type(screen.getByLabelText("Mot de passe"), "secret-mot-de-passe");
    await user.click(screen.getByTestId("remote-auth-submit"));

    // 3. Shell affiché avec indicateur d'acteur humain (sans préfixe technique) et bouton de déconnexion
    expect(await screen.findByTestId("remote-actor-badge")).toHaveTextContent("louis");
    expect(screen.getByTestId("remote-actor-badge")).not.toHaveTextContent("password:");
    expect(screen.getByTestId("remote-logout-button")).toBeInTheDocument();
    expect(screen.queryByTestId("remote-unauthenticated-banner")).not.toBeInTheDocument();

    // 4. Vérifie les 3 limites distantes dans le popover de connexion de TopBar
    const badge = screen.getByTestId("connection-status-badge");
    const summary = badge.closest("summary");
    expect(summary).not.toBeNull();
    if (!summary) {
      throw new Error("Summary du popover introuvable");
    }
    await user.click(summary);
    const limitsBox = screen.getByTestId("remote-mode-limits");
    expect(limitsBox).toHaveTextContent(/Clés API isolées côté hôte/i);
    expect(limitsBox).toHaveTextContent(/Google Drive \/ OneDrive/i);
    expect(limitsBox).toHaveTextContent(/Presse-papiers/i);

    // 5. Aucun jeton CSRF ni mot de passe dans localStorage / sessionStorage
    const dumpStorage = (storage: Storage): string =>
      Array.from({ length: storage.length }, (_, idx) => {
        const key = storage.key(idx);
        return key ? `${key}=${storage.getItem(key) ?? ""}` : "";
      }).join("\n");
    expect(dumpStorage(window.localStorage)).not.toContain(canaryCsrf);
    expect(dumpStorage(window.localStorage)).not.toContain("secret-mot-de-passe");
    expect(dumpStorage(window.sessionStorage)).not.toContain(canaryCsrf);
    expect(dumpStorage(window.sessionStorage)).not.toContain("secret-mot-de-passe");

    // 6. Déconnexion -> retour sur RemoteAuthGate + lien de fin de session OIDC HTTPS
    await user.click(screen.getByTestId("remote-logout-button"));
    expect(await screen.findByTestId("remote-auth-gate")).toBeInTheDocument();
    expect(screen.getByTestId("oidc-end-session-link")).toHaveAttribute(
      "href",
      "https://sso.example.com/logout",
    );

    // 7. Re-connexion puis expiration 401 sur requête API -> re-sonde et retour sur RemoteAuthGate
    await user.type(screen.getByLabelText("Identifiant"), "louis");
    await user.type(screen.getByLabelText("Mot de passe"), "secret-mot-de-passe");
    await user.click(screen.getByTestId("remote-auth-submit"));
    expect(await screen.findByTestId("remote-actor-badge")).toBeInTheDocument();

    expireNextQuery = true;
    await user.click(screen.getByRole("tab", { name: "Agents" }));
    expect(await screen.findByTestId("remote-auth-gate")).toBeInTheDocument();
  });

  it("affiche le bandeau permanent d'avertissement en mode none distant sans badge acteur ni bouton déconnexion", async () => {
    const fetchMock = vi.fn<typeof fetch>((input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url === "/api/v1/auth/status") {
        return Promise.resolve(
          jsonResponse(
            makeAuthStatus({
              auth_mode: "none",
              authenticated: true,
              actor_label: null,
              csrf_token: "csrf-none-mode",
              unauthenticated_remote_warning: true,
              remote_mode: true,
            }),
          ),
        );
      }
      if (url === "/api/v1/query/GetDaemonStatus") {
        return Promise.resolve(
          jsonResponse({
            request_id: "r-status",
            watermark: { stream_id: STREAM_ID, sequence: 1 },
            result: { mode: "ready" },
          }),
        );
      }
      return Promise.resolve(
        jsonResponse({
          request_id: "r-empty",
          watermark: { stream_id: STREAM_ID, sequence: 1 },
          result: [],
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App />);
    const banner = await screen.findByTestId("remote-unauthenticated-banner");
    expect(banner).toHaveAttribute("role", "alert");
    expect(banner).toHaveTextContent(/sans authentification/i);
    expect(screen.queryByTestId("remote-actor-badge")).not.toBeInTheDocument();
    expect(screen.queryByTestId("remote-logout-button")).not.toBeInTheDocument();
    expect(
      within(screen.getByRole("banner")).getByTestId("connection-status-badge"),
    ).toHaveTextContent(/Connexion distante/i);
  });

  it("n'émet jamais POST /api/v1/query/GetDaemonStatus avant le retour de GET /api/v1/auth/status et transmet systématiquement X-Unleash-CSRF", async () => {
    const authStatusDeferred: { resolve: ((res: Response) => void) | null } = { resolve: null };
    const callLog: Array<{ url: string; method: string; csrf: string | null }> = [];

    const fetchMock = vi.fn<typeof fetch>((input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      const method = init?.method ?? "GET";
      const csrf = new Headers(init?.headers).get("X-Unleash-CSRF");
      callLog.push({ url, method, csrf });

      if (url === "/api/v1/auth/status") {
        return new Promise<Response>((resolve) => {
          authStatusDeferred.resolve = resolve;
        });
      }
      if (url === "/api/v1/query/GetDaemonStatus") {
        return Promise.resolve(
          jsonResponse({
            request_id: "r-status",
            watermark: { stream_id: STREAM_ID, sequence: 1 },
            result: { mode: "ready" },
          }),
        );
      }
      return Promise.resolve(
        jsonResponse({
          request_id: "r-empty",
          watermark: { stream_id: STREAM_ID, sequence: 1 },
          result: [],
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App />);

    // Tant que /api/v1/auth/status est en attente, AUCUN POST métier n'est émis
    await waitFor(() => {
      expect(callLog).toHaveLength(1);
    });
    expect(callLog[0]).toEqual({ url: "/api/v1/auth/status", method: "GET", csrf: null });
    await Promise.resolve();
    expect(callLog.filter((entry) => entry.url.startsWith("/api/v1/query/"))).toHaveLength(0);

    // Résolution de /api/v1/auth/status -> GetDaemonStatus part ensuite avec X-Unleash-CSRF
    authStatusDeferred.resolve?.(
      jsonResponse(
        makeAuthStatus({
          auth_mode: "password",
          authenticated: true,
          actor_label: "password:louis",
          csrf_token: "csrf-ordered-token-42",
        }),
      ),
    );

    await waitFor(() => {
      expect(callLog.some((entry) => entry.url === "/api/v1/query/GetDaemonStatus")).toBe(true);
    });
    const daemonStatusCalls = callLog.filter(
      (entry) => entry.url === "/api/v1/query/GetDaemonStatus",
    );
    expect(daemonStatusCalls.length).toBeGreaterThanOrEqual(1);
    for (const call of daemonStatusCalls) {
      expect(call.method).toBe("POST");
      expect(call.csrf).toBe("csrf-ordered-token-42");
    }
  });

  it("récupère automatiquement après échec transitoire de /api/v1/auth/status (sur 403 coalescé et sur Réessayer la connexion)", async () => {
    let authStatusCalls = 0;
    let authAvailable = false;
    let return403OnMissingCsrf = true;

    const fetchMock = vi.fn<typeof fetch>((input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      const csrf = new Headers(init?.headers).get("X-Unleash-CSRF");

      if (url === "/api/v1/auth/status") {
        authStatusCalls += 1;
        if (!authAvailable) {
          return Promise.reject(new TypeError("ECONNREFUSED"));
        }
        return Promise.resolve(
          jsonResponse(
            makeAuthStatus({
              auth_mode: "password",
              authenticated: true,
              actor_label: "password:louis",
              csrf_token: "csrf-recovered-99",
            }),
          ),
        );
      }
      if (url === "/api/v1/query/GetDaemonStatus") {
        if (csrf !== "csrf-recovered-99") {
          if (return403OnMissingCsrf) {
            authAvailable = true;
            return Promise.resolve(
              jsonResponse(
                {
                  code: "CapabilityDenied",
                  reason_code: null,
                  retry_class: "never",
                  message: "Jeton CSRF manquant",
                },
                403,
              ),
            );
          }
          return Promise.reject(new TypeError("Service down"));
        }
        return Promise.resolve(
          jsonResponse({
            request_id: "r-status",
            watermark: { stream_id: STREAM_ID, sequence: 1 },
            result: { mode: "ready" },
          }),
        );
      }
      return Promise.resolve(
        jsonResponse({
          request_id: "r-empty",
          watermark: { stream_id: STREAM_ID, sequence: 1 },
          result: [],
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const { unmount } = render(<App />);

    // 1er cas : /api/v1/auth/status échoue au montage -> GetDaemonStatus reçoit 403 -> relance coalescée de /api/v1/auth/status -> connexion réussie
    expect(await screen.findByTestId("remote-actor-badge")).toHaveTextContent("louis");
    await waitFor(() => {
      expect(
        within(screen.getByRole("banner")).getByTestId("connection-status-badge"),
      ).toHaveTextContent("Connexion distante · connecté");
    });
    expect(authStatusCalls).toBe(2);
    unmount();

    // 2e cas : /api/v1/auth/status et GetDaemonStatus échouent réseau -> clic "Réessayer la connexion" relance /api/v1/auth/status
    authStatusCalls = 0;
    authAvailable = false;
    return403OnMissingCsrf = false;

    const user = userEvent.setup();
    render(<App />);
    const retryButton = await screen.findByRole("button", { name: /Réessayer la connexion/i });
    expect(authStatusCalls).toBe(1);

    authAvailable = true;
    await user.click(retryButton);
    expect(await screen.findByTestId("remote-actor-badge")).toHaveTextContent("louis");
    expect(authStatusCalls).toBe(2);
  });

  it("remplace Déconnexion en mode trusted_proxy, adapte le titre des limites locales et aligne aria-label du summary (WCAG 2.5.3)", async () => {
    const fetchMock = vi.fn<typeof fetch>((input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url === "/api/v1/auth/status") {
        return Promise.resolve(
          jsonResponse(
            makeAuthStatus({
              auth_mode: "trusted_proxy",
              authenticated: true,
              actor_label: "proxy:alice",
              csrf_token: "csrf-proxy-mode",
              remote_mode: false,
            }),
          ),
        );
      }
      if (url === "/api/v1/query/GetDaemonStatus") {
        return Promise.resolve(
          jsonResponse({
            request_id: "r-status",
            watermark: { stream_id: STREAM_ID, sequence: 1 },
            result: { mode: "ready" },
          }),
        );
      }
      return Promise.resolve(
        jsonResponse({
          request_id: "r-empty",
          watermark: { stream_id: STREAM_ID, sequence: 1 },
          result: [],
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const user = userEvent.setup();
    render(<App />);

    expect(await screen.findByTestId("remote-actor-badge")).toHaveTextContent("alice");
    expect(screen.getByTestId("remote-actor-badge")).not.toHaveTextContent("proxy:");
    expect(screen.queryByTestId("remote-logout-button")).not.toBeInTheDocument();
    expect(screen.getByTestId("remote-proxy-session-note")).toHaveTextContent(
      /Session gérée par le proxy frontal/i,
    );

    await waitFor(() => {
      expect(screen.getByTestId("connection-status-badge")).toHaveTextContent(
        "Connexion locale · connecté",
      );
    });

    const summary = screen.getByTestId("connection-status-badge").closest("summary");
    expect(summary).not.toBeNull();
    expect(summary).toHaveAttribute("aria-label", "Connexion locale · connecté");

    if (summary) {
      await user.click(summary);
    }
    const limitsBox = screen.getByTestId("remote-mode-limits");
    expect(limitsBox).toHaveTextContent("Limites de l'interface Web");
    expect(limitsBox).not.toHaveTextContent("Limites du mode distant");
  });

  it("annule proprement les requêtes et SSE en vol au clic sur Déconnexion sans requête post-logout 401", async () => {
    let authenticated = true;
    const postLogoutApiCalls: string[] = [];
    const abortedSignals: boolean[] = [];
    let projectsFetchStarted = false;

    const fetchMock = vi.fn<typeof fetch>((input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;

      if (url === "/api/v1/auth/status") {
        return Promise.resolve(
          jsonResponse(
            makeAuthStatus({
              auth_mode: "password",
              authenticated,
              actor_label: authenticated ? "password:louis" : null,
              csrf_token: authenticated ? "csrf-abort-test" : null,
            }),
          ),
        );
      }
      if (url === "/api/v1/auth/logout") {
        authenticated = false;
        return Promise.resolve(
          jsonResponse({
            logged_out: true,
            end_session_url: null,
          }),
        );
      }
      if (!authenticated) {
        postLogoutApiCalls.push(url);
        return Promise.resolve(
          jsonResponse(
            {
              code: "AuthenticationFailed",
              reason_code: null,
              retry_class: "never",
              message: "Authentification requise.",
            },
            401,
          ),
        );
      }
      if (url.startsWith("/api/v1/events")) {
        const sse = createControlledSseResponse();
        init?.signal?.addEventListener("abort", () => {
          abortedSignals.push(true);
        });
        return Promise.resolve(sse.response);
      }
      if (url === "/api/v1/query/GetDaemonStatus") {
        return Promise.resolve(
          jsonResponse({
            request_id: "r-status",
            watermark: { stream_id: STREAM_ID, sequence: 1 },
            result: { mode: "ready" },
          }),
        );
      }
      if (url === "/api/v1/query/ListProjects") {
        projectsFetchStarted = true;
        return new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => {
            abortedSignals.push(true);
            reject(new DOMException("Aborted", "AbortError"));
          });
        });
      }
      return Promise.resolve(
        jsonResponse({
          request_id: "r-empty",
          watermark: { stream_id: STREAM_ID, sequence: 1 },
          result: { items: [], next_cursor: null },
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const user = userEvent.setup();
    render(<App />);

    const logoutBtn = await screen.findByTestId("remote-logout-button");
    await waitFor(() => {
      expect(projectsFetchStarted).toBe(true);
    });

    await user.click(logoutBtn);
    expect(await screen.findByTestId("remote-auth-gate")).toBeInTheDocument();
    // ASTRA-144 : la réponse incomplète (sans revocation_propagation) signale explicitement une
    // confirmation non prouvée au lieu d'afficher une confirmation globale.
    const propagationNotice = screen.getByTestId("logout-propagation-notice");
    expect(propagationNotice).toHaveAttribute("data-propagation", "unconfirmed");
    expect(propagationNotice).toHaveAttribute("role", "alert");
    expect(abortedSignals.length).toBeGreaterThanOrEqual(1);
    expect(postLogoutApiCalls).toEqual([]);
  });

  it("ASTRA-144 affiche distinctement local_only, confirmed, pending_propagation et failed dans RemoteAuthGate", () => {
    const authStatus = makeAuthStatus({
      auth_mode: "password",
      authenticated: false,
      actor_label: null,
      csrf_token: "pre-csrf",
    });
    const cases = [
      {
        propagation: "local_only" as const,
        role: "status",
        snippet: /portée locale seule/i,
      },
      {
        propagation: "confirmed" as const,
        role: "status",
        snippet: /propagée au registre partagé/i,
      },
      {
        propagation: "pending_propagation" as const,
        role: "alert",
        snippet: /en attente de confirmation/i,
      },
      {
        propagation: "failed" as const,
        role: "alert",
        snippet: /reprise automatique non garantie/i,
      },
      {
        propagation: "unconfirmed" as const,
        role: "alert",
        snippet: /n’a pas pu être confirmé/i,
      },
    ];
    for (const c of cases) {
      const { unmount } = render(
        <RemoteAuthGate
          authStatus={authStatus}
          theme="light"
          onSubmitLogin={vi.fn()}
          onAuthenticated={vi.fn()}
          onRetryStatus={vi.fn()}
          postLogoutPropagation={c.propagation}
        />,
      );
      const notice = screen.getByTestId("logout-propagation-notice");
      expect(notice).toHaveAttribute("data-propagation", c.propagation);
      expect(notice).toHaveAttribute("role", c.role);
      expect(notice).toHaveTextContent(c.snippet);
      unmount();
    }
  });
});

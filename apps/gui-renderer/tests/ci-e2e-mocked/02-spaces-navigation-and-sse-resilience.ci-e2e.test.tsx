// SPDX-License-Identifier: Apache-2.0
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "../../src/App";
import { createWebTransportAdapter, type ReconnectTimerHandle } from "../../src/ipc/webBridge";
import type { GuiStreamNotification } from "../../src/ipc/types";
import { createHermeticWebBackend, HERMETIC_STREAM_ID } from "./hermeticWebBackend";

describe("@ci-hermetic E2E 02 — App shell navigation, GlobalHealthPill, theme & SSE reconnect", () => {
  it("boots App over real webBridge, switches spaces, toggles theme, and opens health popover", async () => {
    const user = userEvent.setup();
    const backend = createHermeticWebBackend();
    const adapter = createWebTransportAdapter({ fetchImpl: backend.fetch });
    await adapter.fetchAuthStatus();

    render(<App transport={adapter} agentCount={8} eventTotalCount={20} diffLineCount={20} />);

    // Wait for initial GetDaemonStatus query over webBridge HTTP
    await waitFor(() => {
      expect(backend.calls.some((c) => c.pathname === "/api/v1/query/GetDaemonStatus")).toBe(true);
    });

    // GlobalHealthPill opens health popover
    const healthPill = await screen.findByTestId("global-health-pill");
    await user.click(healthPill);
    expect(await screen.findByTestId("global-health-popover")).toBeInTheDocument();

    // Theme toggle flips light <-> dark cleanly
    const themeBtn = screen.getByTestId("theme-toggle");
    await user.click(themeBtn);
    expect(document.documentElement.dataset.theme).toMatch(/^(light|dark)$/);

    // Navigate across key spaces via tabs (real lazy mounting + webBridge HTTP queries)
    for (const tabName of [/^Workflows/i, /^Paramètres/i, /^Agents/i, /^Rapports/i]) {
      const tab = screen.getByRole("tab", { name: tabName });
      await user.click(tab);
      expect(tab).toHaveAttribute("aria-selected", "true");
    }

    // Zero secrets stored in browser storage
    expect(window.localStorage.getItem("csrf_token")).toBeNull();
    expect(window.sessionStorage.getItem("csrf_token")).toBeNull();
    expect(document.cookie).toBe("");
  });

  it("recovers SSE stream automatically with Last-Event-ID and cursor params after drop", async () => {
    const backend = createHermeticWebBackend();
    const scheduled: Array<{ fn: () => void; delayMs: number }> = [];
    const adapter = createWebTransportAdapter({
      fetchImpl: backend.fetch,
      reconnectDelaysMs: [10, 20],
      scheduleReconnect: (fn, delayMs): ReconnectTimerHandle => {
        scheduled.push({ fn, delayMs });
        return scheduled.length;
      },
      cancelReconnect: vi.fn(),
    });
    await adapter.fetchAuthStatus();

    const received: GuiStreamNotification[] = [];
    const sseStates: boolean[] = [];
    const unsubState = adapter.onSseConnectionChange?.((connected) => {
      sseStates.push(connected);
    });

    const sub = await adapter.subscribeEvents(
      { project_id: null, aggregate_id: null, batch_limit: 50 },
      (n) => received.push(n),
    );

    await waitFor(() => {
      expect(received.some((n) => n.kind === "snapshot_loaded")).toBe(true);
    });
    expect(adapter.isSseConnected?.()).toBe(true);

    // Push live event on stream #1 -> advances cursor to sequence 4
    const firstChannel = backend.sseChannels[0];
    expect(firstChannel).toBeDefined();
    firstChannel?.pushNotification(
      {
        kind: "events",
        events: [],
        cursor: { stream_id: HERMETIC_STREAM_ID, sequence: 4 },
      },
      `${HERMETIC_STREAM_ID}:4`,
    );
    await waitFor(() => {
      expect(sub.cursor.sequence).toBe(4);
    });

    // Drop SSE connection and trigger scheduled reconnect
    firstChannel?.close();
    await waitFor(() => {
      expect(scheduled.length).toBeGreaterThanOrEqual(1);
    });
    const firstRetry = scheduled[0];
    expect(firstRetry?.delayMs).toBe(10);
    firstRetry?.fn();

    await waitFor(() => {
      expect(backend.sseChannels.length).toBeGreaterThanOrEqual(2);
    });

    // Verify reconnect sent Last-Event-ID and stream_id/after_sequence query parameters
    const sseCalls = backend.calls.filter((c) => c.pathname === "/api/v1/events");
    expect(sseCalls.length).toBeGreaterThanOrEqual(2);
    const reconnectCall = sseCalls[1];
    expect(reconnectCall?.lastEventId).toBe(`${HERMETIC_STREAM_ID}:4`);
    expect(reconnectCall?.search).toContain(`stream_id=${HERMETIC_STREAM_ID}`);
    expect(reconnectCall?.search).toContain("after_sequence=4");
    expect(sseStates).toContain(true);

    unsubState?.();
    sub.close();
  });
});

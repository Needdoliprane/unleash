// SPDX-License-Identifier: Apache-2.0
import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { TimelinePanel } from "../components/TimelinePanel";
import type { EventEnvelope, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const project = id(101);
const stream = id(102);
const date = "2026-12-05T05:00:00Z";
function entry(sequence: number): EventEnvelope {
  return {
    event_id: id(sequence),
    stream_id: stream,
    sequence,
    event_type: "RunCreated",
    schema_version: 1,
    occurred_at: date,
    recorded_at: date,
    project_id: project,
    aggregate_id: project,
    aggregate_revision: sequence,
    actor_ref: "daemon",
    correlation_id: project,
    command_id: project,
    causation: { kind: "command", id: project },
    payload_hash: "sha256:" + "a".repeat(64),
    payload: { label: sequence % 2 === 0 ? "pair" : "autre" },
    sensitivity: "project",
  };
}

it.each([
  {
    name: "remplacement du flux à la deuxième page",
    nextStream: id(104),
    sequence: 1,
    reason: null,
    fallback: false,
    second: true,
  },
  {
    name: "recul du curseur",
    nextStream: stream,
    sequence: 1,
    reason: null,
    fallback: false,
    second: false,
  },
  {
    name: "resynchronisation explicite",
    nextStream: stream,
    sequence: 7,
    reason: "cursor_expired",
    fallback: false,
    second: true,
  },
  {
    name: "résumé de secours",
    nextStream: id(104),
    sequence: 1,
    reason: "stream_changed",
    fallback: true,
    second: false,
  },
])(
  "remplace les résultats de lecture après $name",
  async ({ nextStream, sequence, reason, fallback, second }) => {
    const user = userEvent.setup();
    let updated = false;
    const initial = { stream_id: stream, sequence: 6 };
    const current = { stream_id: nextStream, sequence };
    const event = { ...entry(sequence), stream_id: nextStream };
    const reply = (result: unknown): QueryResponse => ({
      request_id: project,
      watermark: updated ? current : initial,
      result,
    });
    const snapshot = () => ({
      ...(updated ? current : initial),
      recent_events: updated ? [event] : [entry(6), entry(5)],
    });
    const bus = new FixtureTransport({
      queries: {
        GetActivitySnapshot: () => reply(snapshot()),
        SearchEvents: ({ payload }) => {
          if (fallback) throw new Error("Recherche indisponible");
          if (payload.opaque_cursor) return reply({ items: updated ? [] : [entry(4), entry(3)] });
          return reply(
            updated ? { items: [event] } : { items: [entry(6), entry(5)], next_cursor: "offset:2" },
          );
        },
      },
      stream: { cursor: initial },
    });
    await act(async () => {
      render(
        <TimelinePanel
          transport={bus}
          projectId={project}
          pageSize={2}
          selectedEventId={null}
          onSelectEvent={vi.fn()}
        />,
      );
      await Promise.resolve();
    });
    expect(screen.getByTestId("event-row-6")).toBeVisible();
    expect(bus.queries("SearchEvents")).toHaveLength(1);
    if (second) {
      await user.click(screen.getByRole("button", { name: "Page suivante" }));
      expect(screen.getByTestId("event-row-4")).toBeVisible();
      expect(screen.getByRole("button", { name: "Page précédente" })).toBeEnabled();
    }
    updated = true;
    await act(async () => {
      bus.pushNotification({
        kind: "snapshot_loaded",
        watermark: current,
        snapshot: snapshot(),
        resync_reason: reason,
      });
      await Promise.resolve();
    });
    expect(screen.getByText(/Curseur : seq/)).toHaveTextContent("seq " + String(sequence));
    expect(
      screen.queryAllByTestId(/^event-row-/).map((b) => b.dataset.testid),
      "page alignée sur le nouveau curseur",
    ).toEqual(["event-row-" + String(sequence)]);
    expect(bus.subscriptions()).toHaveLength(1);
    expect(bus.queries("SearchEvents")).toHaveLength(second ? 3 : 2);
    expect(bus.queries("GetActivitySnapshot")).toHaveLength(2);
    expect(bus.queries("SearchEvents").at(-1)?.request.payload).toEqual({ page_size: 2 });
    expect(screen.getByRole("button", { name: "Page précédente" })).toBeDisabled();
  },
);

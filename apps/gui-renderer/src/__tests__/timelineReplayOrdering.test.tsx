// SPDX-License-Identifier: Apache-2.0
import { act, render, screen } from "@testing-library/react";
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

function rows() {
  return screen
    .getAllByTestId(/^event-row-/)
    .map((row) => Number(row.dataset.testid?.slice("event-row-".length)));
}

it.each(["recherche", "activité"])(
  "conserve les séquences récentes après la réponse tardive de %s",
  async (source) => {
    const reply = (result: unknown): QueryResponse => ({
      request_id: project,
      watermark: { stream_id: stream, sequence: 14 },
      result,
    });
    const recent = [entry(14), entry(12)];
    const transport = new FixtureTransport({
      queries: {
        GetActivitySnapshot: reply({ stream_id: stream, sequence: 14, recent_events: recent }),
        SearchEvents: () => {
          if (source === "activité") throw new Error("Recherche indisponible");
          return reply({ items: recent, next_cursor: "offset:2" });
        },
      },
      stream: { cursor: { stream_id: stream, sequence: 5 } },
    });
    transport.hold("SearchEvents");
    transport.hold("GetActivitySnapshot");
    await act(async () => {
      render(
        <TimelinePanel
          transport={transport}
          projectId={project}
          pageSize={2}
          selectedEventId={null}
          onSelectEvent={vi.fn()}
        />,
      );
      await Promise.resolve();
    });
    expect(screen.getByTestId("timeline-loading")).toBeInTheDocument();
    act(() => {
      transport.pushNotification({
        kind: "events",
        events: [entry(6)],
        cursor: { stream_id: stream, sequence: 6 },
      });
    });
    await act(async () => {
      await transport.release("SearchEvents");
      await transport.release("GetActivitySnapshot");
    });
    expect(rows()).toEqual([14, 12]);
    expect(transport.queries("SearchEvents")).toHaveLength(1);
    act(() => {
      transport.pushNotification({
        kind: "events",
        events: [entry(12), entry(14)],
        cursor: { stream_id: stream, sequence: 14 },
      });
    });
    expect(rows()).toEqual([14, 12]);
    act(() => {
      transport.pushNotification({
        kind: "events",
        events: [entry(15), entry(16)],
        cursor: { stream_id: stream, sequence: 16 },
      });
    });
    expect(rows()).toEqual([16, 15, 14, 12]);
  },
);

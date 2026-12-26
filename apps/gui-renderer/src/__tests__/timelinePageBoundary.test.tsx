// SPDX-License-Identifier: Apache-2.0
import { act, fireEvent, render, screen } from "@testing-library/react";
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

function rows() {
  return screen
    .getAllByTestId(/^event-row-/)
    .map((row) => Number(row.dataset.testid?.slice("event-row-".length)));
}

it.each([0, 1, 3])(
  "poursuit la page après %i insertion(s) en tête, puis revient au présent",
  async (added) => {
    const user = userEvent.setup();
    let head = 5;
    const reply = (result: unknown): QueryResponse => ({
      request_id: project,
      watermark: { stream_id: stream, sequence: head },
      result,
    });
    const transport = new FixtureTransport({
      queries: {
        GetActivitySnapshot: reply({ recent_events: [] }),
        SearchEvents: ({ payload }) => {
          // SearchEvents applies an inclusive upper sequence bound before its descending offset.
          const first =
            typeof payload.before_sequence === "number"
              ? Math.min(head, payload.before_sequence)
              : head;
          const offset =
            typeof payload.opaque_cursor === "string"
              ? Number(payload.opaque_cursor.slice("offset:".length))
              : 0;
          const all = Array.from({ length: first }, (_, i) => first - i).filter(
            (n) => payload.query !== "autre" || n % 2 === 1,
          );
          const end = offset + Number(payload.page_size);
          return reply({
            items: all.slice(offset, end).map(entry),
            ...(end < all.length ? { next_cursor: "offset:" + String(end) } : {}),
          });
        },
      },
      stream: { cursor: { stream_id: stream, sequence: head } },
    });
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
    const next = () => user.click(screen.getByRole("button", { name: "Page suivante" }));
    const previous = () => user.click(screen.getByRole("button", { name: "Page précédente" }));
    expect(rows()).toEqual([5, 4]);
    head += added;
    if (added === 1) {
      act(() => {
        transport.pushNotification({
          kind: "events",
          events: [entry(head)],
          cursor: { stream_id: stream, sequence: head },
        });
      });
      expect(screen.getByTestId("event-row-6")).toBeVisible();
    }
    await next();
    expect(rows()).toEqual([3, 2]);
    expect(transport.queries("SearchEvents").at(-1)?.request.payload.opaque_cursor).toBe(
      "offset:2",
    );
    head += added;
    await next();
    expect(rows()).toEqual([1]);
    expect(screen.getByRole("button", { name: "Page suivante" })).toBeDisabled();
    await previous();
    expect(rows()).toEqual([3, 2]);
    await previous();
    expect(rows()).toEqual([head, head - 1]);
    await next();
    expect(rows()).toEqual([head - 2, head - 3]);
    head = 14;
    await act(async () => {
      fireEvent.change(screen.getByTestId("timeline-filter-input"), { target: { value: "autre" } });
      await Promise.resolve();
    });
    expect(rows()).toEqual([13, 11]);
    head += added * 2;
    await next();
    expect(rows()).toEqual([9, 7]);
  },
);

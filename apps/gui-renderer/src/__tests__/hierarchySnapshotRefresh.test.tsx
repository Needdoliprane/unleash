// SPDX-License-Identifier: Apache-2.0
import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { HierarchyPanel } from "../components/HierarchyPanel";
import { FixtureTransport } from "../test/fixtureTransport";
import type { EventEnvelope, QueryResponse } from "../ipc/types";

const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const project = id(100);
const stream = id(201);
function event(n: number, source = stream): EventEnvelope {
  const date = "2026-12-05T05:00:00Z";
  return {
    event_id: id(n),
    stream_id: source,
    sequence: n,
    event_type: "TaskAssigned",
    schema_version: 1,
    occurred_at: date,
    recorded_at: date,
    project_id: project,
    aggregate_id: id(400),
    aggregate_revision: n,
    actor_ref: "daemon",
    correlation_id: project,
    command_id: project,
    causation: { kind: "command", id: project },
    payload_hash: "sha256:" + "a".repeat(64),
    payload: { summary: "Événement " + String(n) },
    sensitivity: "project",
  };
}
function visible() {
  return Array.from(document.querySelectorAll("button[data-event-id]")).map((b) =>
    b.getAttribute("data-event-id"),
  );
}

it.each([
  { name: "repère en recul", source: stream, sequence: 4, reason: null, reset: true },
  {
    name: "relecture explicite",
    source: stream,
    sequence: 8,
    reason: "cursor_expired",
    reset: true,
  },
  { name: "nouveau flux", source: id(202), sequence: 1, reason: "stream_changed", reset: true },
  { name: "continuité", source: stream, sequence: 6, reason: null, reset: false },
])(
  "conserve uniquement le détail applicable après $name",
  async ({ source, sequence, reason, reset }) => {
    let current = { stream_id: stream, sequence: 4 };
    let recent = [event(4), event(3)];
    const reply = (result: unknown): QueryResponse => ({
      request_id: project,
      watermark: current,
      result,
    });
    const bus = new FixtureTransport({
      queries: {
        ListAgents: reply({ items: [] }),
        ListInvocations: reply({ items: [] }),
        GetActivitySnapshot: () => reply({ ...current, recent_events: recent }),
      },
      stream: { cursor: current },
    });
    await act(async () => {
      render(
        <HierarchyPanel
          transport={bus}
          projectId={project}
          enabled
          attempt={0}
          onRefresh={vi.fn()}
        />,
      );
      await Promise.resolve();
    });
    expect(visible()).toEqual([id(4), id(3)]);
    act(() => {
      bus.pushNotification({
        kind: "events",
        events: [event(5), event(5)],
        cursor: { stream_id: stream, sequence: 5 },
      });
    });
    expect(visible()).toEqual([id(5), id(4), id(3)]);
    const first = screen.getAllByRole("button", { name: /Tâche affectée/i }).at(0);
    if (!first) throw new Error("Événement attendu");
    fireEvent.click(first);
    expect(screen.getByText("Détails techniques de l’événement")).toBeInTheDocument();
    bus.hold("GetActivitySnapshot");
    current = { stream_id: source, sequence };
    recent = reset ? [event(1, source)] : [event(6), event(5), event(4)];
    await act(async () => {
      bus.pushNotification({
        kind: "snapshot_loaded",
        watermark: current,
        snapshot: null,
        resync_reason: reason,
      });
      await Promise.resolve();
    });
    expect
      .soft(visible(), "activité pendant la relecture")
      .toEqual(reset ? [] : [id(5), id(4), id(3)]);
    expect
      .soft(
        Boolean(screen.queryByText("Détails techniques de l’événement")),
        "inspection après changement de repère",
      )
      .toBe(!reset);
    const fresh = { ...event(sequence + 1, source), event_id: id(90) };
    if (reset) {
      act(() => {
        bus.pushNotification({
          kind: "events",
          events: [fresh],
          cursor: { stream_id: source, sequence: sequence + 1 },
        });
      });
      expect.soft(visible(), "nouvel événement pendant le chargement").toEqual([id(90)]);
    }
    await act(async () => {
      await bus.release("GetActivitySnapshot");
    });
    expect(visible(), "activité après la relecture").toEqual(
      (reset ? [fresh, ...recent] : recent).map((item) => item.event_id),
    );
    expect(bus.subscriptions()).toHaveLength(1);
    expect(bus.queries("GetActivitySnapshot")).toHaveLength(3);
  },
);

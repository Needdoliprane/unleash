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
    aggregate_id: id(77),
    aggregate_revision: sequence,
    actor_ref: sequence === 2 ? "Robot-Cuivre" : "Robot-Fer",
    correlation_id: project,
    command_id: project,
    causation: { kind: "command", id: project },
    payload_hash: "sha256:" + "a".repeat(64),
    payload: { reference: { lot: "Fichier-" + String(sequence) } },
    sensitivity: "project",
  };
}

function visible() {
  return screen.queryAllByTestId(/^event-row-/).map((row) => row.dataset.testid);
}

// The SearchEvents text field spans the event type, actor and JSON payload, in that order.
it.each([
  { query: "ROBOT-cuivre", numbers: [2] },
  { query: "CREATED robot-fer", numbers: [1] },
  { query: "FICHIER-2", numbers: [2] },
  { query: "RunCreated", numbers: [2, 1] },
  { query: id(77), numbers: [] },
  { query: "Robot-Fer", numbers: [1] },
  { query: "CREATED robot", numbers: [2, 1] },
  { query: "Robot-Laiton", numbers: [] },
])("conserve le résultat du filtre $query après actualisation", async ({ query, numbers }) => {
  const user = userEvent.setup();
  let arrived = false;
  const reply = (result: unknown): QueryResponse => ({
    request_id: project,
    watermark: { stream_id: stream, sequence: arrived ? 2 : 0 },
    result,
  });
  const transport = new FixtureTransport({
    queries: {
      GetActivitySnapshot: reply({ recent_events: [] }),
      SearchEvents: () => reply({ items: arrived ? numbers.map(entry) : [] }),
    },
    stream: () => ({ cursor: { stream_id: stream, sequence: arrived ? 2 : 0 } }),
  });
  await act(async () => {
    render(
      <TimelinePanel
        transport={transport}
        projectId={project}
        selectedEventId={null}
        onSelectEvent={vi.fn()}
      />,
    );
    await Promise.resolve();
  });
  await act(async () => {
    fireEvent.change(screen.getByTestId("timeline-filter-input"), { target: { value: query } });
    await Promise.resolve();
  });
  expect(visible()).toEqual([]);
  arrived = true;
  act(() => {
    transport.pushNotification({
      kind: "events",
      events: [entry(1), entry(2)],
      cursor: { stream_id: stream, sequence: 2 },
    });
  });
  const live = visible();
  await user.click(screen.getByRole("button", { name: "Actualiser" }));
  expect(transport.queries("SearchEvents").at(-1)?.request.payload.query).toBe(query);
  const reread = visible();
  expect(reread).toEqual(numbers.map((n) => "event-row-" + String(n)));
  expect(live, "mêmes lignes avant et après relecture").toEqual(reread);
});

// SPDX-License-Identifier: Apache-2.0
// T-F014-008. L’inspection concerne l’événement demandé, même après un changement de page.
import { act, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { FixtureTransport } from "../test/fixtureTransport";
import { TimelinePanel } from "../components/TimelinePanel";
import type { EventEnvelope, TimelineEventItem } from "../ipc/types";
const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const cursor = { stream_id: id(100), sequence: 12 };
function event(n: number): EventEnvelope {
  return {
    event_type: "RunCompleted",
    event_id: id(n),
    stream_id: cursor.stream_id,
    sequence: n,
    schema_version: 1,
    project_id: id(200),
    aggregate_id: id(300 + n),
    aggregate_revision: 1,
    correlation_id: id(400 + n),
    command_id: id(400 + n),
    causation: { kind: "command", id: id(500 + n) },
    payload_hash: "sha256:" + "c".repeat(64),
    actor_ref: "fixture",
    occurred_at: "2026-12-01T10:00:00Z",
    recorded_at: "2026-12-01T10:00:00Z",
    sensitivity: "project",
    payload: { title: "Chapitre " + String(n) },
  };
}
async function setup(compact: boolean, selection: string | null) {
  const reply = (result: unknown) => ({ result, request_id: id(999), watermark: cursor });
  const bus = new FixtureTransport({
    stream: { cursor },
    queries: {
      GetActivitySnapshot: reply({ recent_events: [event(12), event(11)] }),
      SearchEvents: ({ payload }) =>
        reply(
          payload.opaque_cursor
            ? { items: [event(10)] }
            : { items: [event(12), event(11)], next_cursor: "next" },
        ),
    },
  });
  const onSelect = vi.fn<(v: TimelineEventItem) => void>();
  function Box() {
    const [selected, set] = useState(selection);
    return (
      <TimelinePanel
        compact={compact}
        transport={bus}
        projectId={id(200)}
        pageSize={2}
        selectedEventId={selected}
        onSelectEvent={(item) => {
          set(item.envelope.event_id);
          onSelect(item);
        }}
      />
    );
  }
  render(<Box />);
  await screen.findByTestId("event-row-12");
  return { onSelect, bus };
}
const open = () => fireEvent.click(screen.getByTestId("structured-detail-open-event"));
const close = () => fireEvent.click(screen.getByTestId("structured-detail-close"));
it.each([false, true])(
  "ne remplace pas sur une autre page l’événement 11 retenu, vue compacte %s",
  async (compact) => {
    const { onSelect } = await setup(compact, null);
    fireEvent.click(screen.getByTestId("event-row-11"));
    expect(screen.getByTestId("event-row-11")).toHaveAttribute("aria-pressed", "true");
    open();
    expect(await screen.findByTestId("structured-detail-modal")).toHaveTextContent("Chapitre 11");
    close();
    fireEvent.click(screen.getByRole("button", { name: "Page suivante" }));
    const row = await screen.findByTestId("event-row-10");
    expect(row).toHaveAttribute("aria-pressed", "false");
    const inspect = screen.queryByTestId("structured-detail-open-event");
    if (inspect) fireEvent.click(inspect);
    expect(
      screen.queryByTestId("structured-detail-modal")?.textContent ?? null,
      "aucune substitution au changement de page",
    ).toBeNull();
    expect(screen.getByText("Événement sélectionné hors de cette page.")).toBeVisible();
    fireEvent.click(row);
    open();
    expect(await screen.findByTestId("structured-detail-modal")).toHaveTextContent("Chapitre 10");
    expect(onSelect.mock.calls.map(([item]) => item.envelope.sequence)).toEqual([11, 10]);
  },
);
it("restitue l’événement sélectionné au retour et ignore une entrée plus récente", async () => {
  const { bus } = await setup(false, id(11));
  fireEvent.click(screen.getByRole("button", { name: "Page suivante" }));
  await screen.findByTestId("event-row-10");
  fireEvent.click(screen.getByRole("button", { name: "Page précédente" }));
  await screen.findByTestId("event-row-11");
  act(() => {
    bus.pushNotification({
      kind: "events",
      events: [event(13)],
      cursor: { ...cursor, sequence: 13 },
    });
  });
  open();
  expect(await screen.findByTestId("structured-detail-modal")).toHaveTextContent("Chapitre 11");
});
it("sans sélection préalable l’inspection initiale s’ouvre toujours sur la première ligne", async () => {
  await setup(true, null);
  open();
  expect(await screen.findByTestId("structured-detail-modal")).toHaveTextContent("Chapitre 12");
});

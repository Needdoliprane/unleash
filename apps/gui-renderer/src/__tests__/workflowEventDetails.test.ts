// SPDX-License-Identifier: Apache-2.0
// T-F014-008. Instantanés, notifications et pages de résultats sur les mêmes données.
import { expect, it } from "vitest";
import {
  decodeActivitySnapshot,
  decodeSearchEventsPage,
  eventEnvelopeToTimelineItem,
} from "../ipc/connectedProjections";
const stream = "00000000-0000-4000-8000-000000000101";
const event = (sequence: number, event_type: string, payload: Record<string, unknown> = {}) => ({
  stream_id: stream,
  event_id: "entry-" + String(sequence),
  sequence,
  event_type,
  payload,
  aggregate_id: "chapter-" + String(sequence),
});
it.each([
  ["RunFailed", "danger"],
  ["RunPaused", "attention"],
  ["RunCreated", "info"],
  ["StepRetryRequested", "attention"],
  ["TaskBlocked", "danger"],
  ["RunSucceeded", "info"],
])("%s garde son niveau dans une page et un instantané", (name, severity) => {
  const row = event(7, name, { summary: "Lecture", message: "Corps plus long" });
  const page = decodeSearchEventsPage({ items: [row], next_cursor: "suite" });
  expect(page.nextCursor).toBe("suite");
  expect(page.items).toMatchObject([
    {
      summary: "#7 " + name + " — Lecture",
      severity,
      envelope: { event_id: "entry-7", sequence: 7, stream_id: stream },
    },
  ]);
  const snapshot = decodeActivitySnapshot({
    stream_id: stream,
    sequence: 8,
    recent_events: [row],
    active_runs: 0,
    active_terminals: 3,
    unknown_outcome_actions: 2,
  });
  expect(snapshot).toEqual({
    streamId: stream,
    sequence: 8,
    activeRuns: 0,
    activeTerminals: 3,
    unknownOutcomeActions: 2,
    recentEvents: page.items,
  });
});
it("une ligne déjà projetée conserve son titre et sa gravité même quand ils diffèrent de l’inférence", () => {
  const envelope = event(12, "RunFailed", { detail: "Erreur initiale" });
  const projected = eventEnvelopeToTimelineItem({
    envelope,
    summary: "Bilan corrigé",
    severity: "attention",
  });
  expect(projected, "libellé explicitement fourni").toMatchObject({
    summary: "Bilan corrigé",
    severity: "attention",
    envelope: { sequence: 12 },
  });
  expect(eventEnvelopeToTimelineItem({ envelope, severity: "futur" })).toMatchObject({
    summary: "#12 RunFailed — Erreur initiale",
    severity: "danger",
  });
});
it("respecte la priorité des informations et replie une enveloppe sans texte sur sa référence", () => {
  const payload = {
    detail: "Détail",
    summary: "Résumé",
    message: "Message",
    reason: "Motif",
    title: "Titre",
  };
  const rows = [
    payload,
    { message: "Message", reason: "Motif", title: "Titre" },
    { reason: "Motif", title: "Titre" },
    { title: "Titre" },
    {},
  ];
  expect(rows.map((p) => eventEnvelopeToTimelineItem(event(9, "RunPaused", p))?.summary)).toEqual(
    ["Détail", "Message", "Motif", "Titre", "chapter-9"].map((t) => "#9 RunPaused — " + t),
  );
  expect(
    eventEnvelopeToTimelineItem({ envelope: event(3, "RunCreated"), severity: "info" })?.summary,
  ).toBe("#3 RunCreated — chapter-3");
});
it("ignore seulement les entrées illisibles, dans l’ordre exact fourni par la page", () => {
  const items = [
    null,
    event(5, "RunCreated"),
    { envelope: null },
    event(3, "RunPaused"),
    { event_type: "RunCreated" },
  ];
  const page = decodeSearchEventsPage({ items });
  expect(page.items.map((row) => row.envelope.sequence)).toEqual([5, 3]);
  expect(page.nextCursor).toBeNull();
  expect(decodeActivitySnapshot({ recent_events: items }).recentEvents).toEqual(page.items);
  expect(decodeSearchEventsPage({})).toEqual({ items: [], nextCursor: null });
  expect(decodeActivitySnapshot({})).toMatchObject({
    recentEvents: [],
    sequence: 0,
    activeRuns: 0,
  });
});

it("une donnée précédemment à jour mais désormais périmée requiert une attention", () => {
  const record = event(21, "SnapshotStale", { reason: "Nouvelle version disponible" });
  expect(eventEnvelopeToTimelineItem(record)).toMatchObject({
    severity: "attention",
    summary: "#21 SnapshotStale — Nouvelle version disponible",
  });
});
it("une gravité de danger fournie par la projection reste telle quelle pour un événement de création", () => {
  const envelope = event(8, "RunCreated");
  expect(eventEnvelopeToTimelineItem({ envelope, severity: "danger" })).toMatchObject({
    severity: "danger",
    summary: "#8 RunCreated — chapter-8",
  });
});

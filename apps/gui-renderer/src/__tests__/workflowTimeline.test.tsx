// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { TimelinePanel } from "../components/TimelinePanel";
import type { EventEnvelope, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

it.each([
  ["SkillDraftCreated", "Brouillon de compétence créé"],
  ["BundleExported", "Paquet exporté"],
  ["SourceSnapshotCaptured", "Instantané de source créé"],
  ["IndexGenerationPublished", "Index de recherche publié"],
  ["RunCreated", "Exécution préparée"],
  ["UnknownFutureEvent", "Événement du projet"],
])("présente %s en français dans le journal workflow", async (eventType, label) => {
  const project = "00000000-0000-4000-8000-000000000010";
  const stream = "00000000-0000-4000-8000-000000000020";
  const event: EventEnvelope = {
    event_id: "00000000-0000-4000-8000-000000000011",
    stream_id: stream,
    sequence: 1,
    event_type: eventType,
    schema_version: 1,
    occurred_at: "2026-12-05T05:00:00Z",
    recorded_at: "2026-12-05T05:00:00Z",
    project_id: project,
    aggregate_id: project,
    aggregate_revision: 1,
    actor_ref: "daemon",
    correlation_id: project,
    command_id: project,
    causation: { kind: "command", id: project },
    payload_hash: `sha256:${"a".repeat(64)}`,
    payload: {},
    sensitivity: "project",
  };
  const query = (result: unknown): QueryResponse => ({
    request_id: project,
    watermark: { stream_id: stream, sequence: 1 },
    result,
  });
  const transport = new FixtureTransport({
    queries: {
      GetActivitySnapshot: query({ recent_events: [event] }),
      SearchEvents: query({ items: [event] }),
    },
    stream: { cursor: { stream_id: stream, sequence: 1 } },
  });
  const selected = vi.fn();
  render(
    <TimelinePanel
      compact
      transport={transport}
      enabled
      connectionStatus="connected"
      projectId={project}
      selectedEventId={null}
      onSelectEvent={selected}
    />,
  );
  expect(await screen.findByRole("button", { name: new RegExp(label) })).toBeVisible();
  expect(screen.queryByText(eventType, { exact: true })).not.toBeInTheDocument();
});

// SPDX-License-Identifier: Apache-2.0
// Mandate M222 (Astra 185-R4) — French pluralization & compact timeline/diff labels (FIAB-997, FIAB-998).
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { TimelinePanel } from "../components/TimelinePanel";
import type { DiffDocument, EventEnvelope, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_A = "00000000-0000-4000-8000-000000000001";
const STREAM_S = "00000000-0000-4000-8000-000000000005";
const TARGET_T = "00000000-0000-4000-8000-000000000007";
const DIGEST = `sha256:${"a".repeat(64)}`;

function reply(result: unknown): QueryResponse {
  return { request_id: "00000000-0000-4000-8000-000000000050", watermark: null, result };
}

function makeEvent(sequence: number): EventEnvelope {
  return {
    event_id: `00000000-0000-4000-8000-${String(100 + sequence).padStart(12, "0")}`,
    stream_id: STREAM_S,
    sequence,
    event_type: "RunCreated",
    schema_version: 1,
    occurred_at: "2026-12-05T05:00:00Z",
    recorded_at: "2026-12-05T05:00:00Z",
    project_id: PROJECT_A,
    aggregate_id: TARGET_T,
    aggregate_revision: 1,
    actor_ref: "daemon",
    correlation_id: PROJECT_A,
    command_id: PROJECT_A,
    causation: { kind: "command", id: PROJECT_A },
    payload_hash: DIGEST,
    payload: {},
    sensitivity: "project",
  };
}

function normalizeSpaces(value: string): string {
  return value.replace(/\s+/gu, " ").trim();
}

afterEach(() => {
  cleanup();
});

describe("Mandat M222 (Astra 185-R4) — Libellés singulier/pluriel journal compact & diff", () => {
  it("FIAB-997: TimelinePanel accorde le résumé compact pour 1 événement et sépare la mention suite disponible", async () => {
    const cases: ReadonlyArray<{
      count: number;
      nextCursor: string | null;
      expected: string;
    }> = [
      { count: 1, nextCursor: null, expected: "1 événement" },
      { count: 1, nextCursor: "c1", expected: "1 événement affiché · suite disponible" },
      { count: 20, nextCursor: "c2", expected: "20 événements affichés · suite disponible" },
      { count: 2, nextCursor: null, expected: "2 événements" },
    ];

    for (const { count, nextCursor, expected } of cases) {
      cleanup();
      const events = Array.from({ length: count }, (_, idx) => makeEvent(count - idx));
      const bus = new FixtureTransport({
        queries: {
          GetActivitySnapshot: reply({ recent_events: events }),
          SearchEvents: reply({ items: events, next_cursor: nextCursor }),
        },
        stream: { cursor: { stream_id: STREAM_S, sequence: count } },
      });

      await act(async () => {
        render(
          <TimelinePanel
            compact
            transport={bus}
            projectId={PROJECT_A}
            onSelectEvent={() => {}}
            selectedEventId={null}
          />,
        );
        await Promise.resolve();
      });

      const badge = document.querySelector(".workflow-timeline-details > .badge");
      expect(badge).not.toBeNull();
      expect(normalizeSpaces(badge?.textContent ?? "")).toBe(expected);
      expect(badge?.textContent ?? "").not.toContain("+ affichés événements");
    }
  });

  it("FIAB-998: DiffAndReportPanel accorde le titre et aria-label au singulier pour 1 ligne en fr-FR", () => {
    const makeDiff = (totalLines: number): DiffDocument => ({
      title: "Patch",
      path: "src/main.rs",
      baseRevision: "HEAD",
      targetRevision: "WORKTREE",
      originalText: "",
      modifiedText: "+Bonjour",
      totalLines,
    });

    const cases: ReadonlyArray<readonly [number, string, string]> = [
      [0, "Patch (0 ligne)", "Diff CodeMirror de 0 ligne"],
      [1, "Patch (1 ligne)", "Diff CodeMirror de 1 ligne"],
      [2, "Patch (2 lignes)", "Diff CodeMirror de 2 lignes"],
      [1000, "Patch (1 000 lignes)", "Diff CodeMirror de 1 000 lignes"],
    ];

    for (const [totalLines, expectedTitle, expectedAria] of cases) {
      cleanup();
      render(<DiffAndReportPanel mode="diff" diff={makeDiff(totalLines)} reportAst={null} />);
      expect(normalizeSpaces(screen.getByRole("heading", { level: 2 }).textContent)).toBe(
        expectedTitle,
      );
      expect(
        normalizeSpaces(
          screen.getByTestId("codemirror-diff-host").getAttribute("aria-label") ?? "",
        ),
      ).toBe(expectedAria);
    }
  });
});

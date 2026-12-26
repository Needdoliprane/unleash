// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / T-F006-009. Le lien du journal conserve la version publiée.
import { act, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { eventEnvelopeToTimelineItem } from "../ipc/connectedProjections";
import {
  NavigationTargetContext,
  navigationTargetFromEvent,
  type NavigationTarget,
} from "../ipc/navigationTarget";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { FixtureTransport } from "../test/fixtureTransport";
import type { EventEnvelope } from "../ipc/types";
const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const project = id(100);
const logical = "wf.recueil";
const revision = (v: number) => ({
  workflow_id: logical,
  workflow_version_id: id(v),
  status: "published",
  version: v,
  digest: "sha256:" + String(v).repeat(64),
});
function publication(version: number): EventEnvelope {
  const row = revision(version);
  return {
    event_type: "WorkflowVersionPublished",
    event_id: id(200 + version),
    stream_id: id(300),
    sequence: version,
    schema_version: 1,
    project_id: project,
    aggregate_id: row.workflow_version_id,
    aggregate_revision: 1,
    correlation_id: id(400 + version),
    command_id: id(400 + version),
    causation: { kind: "command", id: id(500 + version) },
    payload_hash: "sha256:" + "c".repeat(64),
    actor_ref: "fixture",
    occurred_at: "2026-12-01T10:00:00Z",
    recorded_at: "2026-12-01T10:00:00Z",
    sensitivity: "project",
    payload: {
      workflow_id: logical,
      version,
      normalized_digest: row.digest,
      validation_report_id: id(600 + version),
    },
  };
}
function fromEvent(envelope: EventEnvelope, nonce: number) {
  const item = eventEnvelopeToTimelineItem(envelope);
  if (!item) throw Error("Événement illisible");
  return navigationTargetFromEvent(item, nonce);
}
async function open(target: NavigationTarget, items = [revision(7), revision(1)]) {
  const reply = (result: unknown) => ({ result, request_id: project, watermark: null });
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: ({ payload }) => reply({ items: payload.visibility === "draft" ? [] : items }),
      ListRuns: reply({ items: [] }),
      SearchRoles: reply({ items: [] }),
      GetWorkflowVersion: ({ payload }) =>
        reply({ workflow_version_id: payload.workflow_version_id }),
    },
  });
  const view = (current: NavigationTarget) => (
    <NavigationTargetContext.Provider value={current}>
      <WorkflowDraftsSection
        projectId={project}
        transport={transport}
        onNavigateRuns={() => {}}
        initialIntent="Relire le chapitre"
        intentRequest={1}
      />
    </NavigationTargetContext.Provider>
  );
  const ui = render(view(target));
  await act(async () => {
    await Promise.resolve();
  });
  return {
    queries: () =>
      transport.queries("GetWorkflowVersion").map((q) => q.request.payload.workflow_version_id),
    async next(other: NavigationTarget) {
      ui.rerender(view(other));
      await act(async () => {
        await Promise.resolve();
      });
    },
  };
}
it.each([1, 7])(
  "retrouve le graphe de la seule v%i présente quand l’événement la vise",
  async (v) => {
    const page = await open(fromEvent(publication(v), 100 + v), [revision(v)]);
    expect(page.queries()).toEqual([id(v)]);
    expect(screen.getByRole("button", { name: "Masquer le graphe" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  },
);
it("une ancienne publication absente n’ouvre pas le graphe du même nom actuellement présent", async () => {
  const page = await open(fromEvent(publication(1), 15), [revision(7)]);
  expect(page.queries(), "aucune substitution de version").toEqual([]);
  expect(screen.getByText("La version demandée ne figure pas dans le catalogue.")).toBeVisible();
  expect(screen.getByRole("button", { name: "Voir le graphe" })).toHaveAttribute(
    "aria-pressed",
    "false",
  );
});
it("un événement plus ancien ne laisse pas la dernière version en surbrillance", async () => {
  const page = await open(fromEvent(publication(7), 20), [revision(7)]);
  expect(page.queries()).toEqual([id(7)]);
  await page.next(fromEvent(publication(1), 21));
  expect(page.queries()).toEqual([id(7)]);
  expect(screen.queryByRole("button", { name: "Masquer le graphe" })).toBeNull();
  expect(screen.getByRole("textbox", { name: "Que voulez-vous automatiser ?" })).toHaveValue(
    "Relire le chapitre",
  );
});
it("la demande générique par nom continue à ouvrir sa seule version connue", async () => {
  const page = await open({ kind: "workflow", id: logical, projectId: project, nonce: 16 }, [
    revision(7),
  ]);
  expect(page.queries()).toEqual([id(7)]);
});
it("les autres événements conservent leur propre cible même si l’agrégat est distinct", () => {
  const event = publication(1);
  expect(
    fromEvent(
      {
        ...event,
        event_type: "ReportExported",
        payload: { report_id: id(31), export_id: event.aggregate_id },
      },
      17,
    ),
  ).toEqual({ kind: "report", id: id(31), projectId: project, nonce: 17 });
  expect(
    fromEvent(
      {
        ...event,
        event_type: "RunCreated",
        payload: { run_id: id(32), workflow_version_id: event.aggregate_id, mission_id: id(33) },
      },
      18,
    ),
  ).toEqual({ kind: "run", id: id(32), projectId: project, nonce: 18 });
});

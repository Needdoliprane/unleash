// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / T-F006-009. Le lien du journal conserve la version publiée.
import { act, fireEvent, render, screen, within } from "@testing-library/react";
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
async function open(target: NavigationTarget, items: ReturnType<typeof revision>[]) {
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

const press = () => fireEvent.click(screen.getByRole("button", { name: "Voir le graphe" }));
const reload = async () => {
  fireEvent.click(screen.getByRole("button", { name: "Actualiser workflows" }));
  await act(async () => {
    await Promise.resolve();
  });
};
function active() {
  return within(screen.getByRole("region", { name: "Versions publiées" }))
    .getAllByRole("listitem")
    .flatMap((row) => {
      const button = within(row).getByRole("button");
      return button.getAttribute("aria-pressed") === "true"
        ? [row.querySelector("strong")?.textContent]
        : [];
    });
}
const seventh = { ...revision(7), workflow_id: "wf.almanach" };
it.each([false, true])(
  "le choix explicite de la septième survit à la relecture, retour de la première %s",
  async (returns) => {
    const rows = [seventh];
    const page = await open(fromEvent(publication(1), 11), rows);
    expect(page.queries()).toEqual([]);
    press();
    await act(async () => {
      await Promise.resolve();
    });
    expect(page.queries()).toEqual([id(7)]);
    const selected = active();
    expect(selected).toHaveLength(1);
    if (returns) rows.push(revision(1));
    await reload();
    expect(active(), "le choix manuel survit à la relecture").toEqual(selected);
    expect(page.queries()).toEqual([id(7)]);
    expect(screen.queryByText("La version demandée ne figure pas dans le catalogue.")).toBeNull();
    await reload();
    expect(active()).toEqual(selected);
    expect(page.queries()).toEqual([id(7)]);
    if (returns) {
      await page.next(fromEvent(publication(1), 12));
      expect(page.queries()).toEqual([id(7), id(1)]);
      expect(active()[0]).toContain("v1");
    }
  },
);
it("un lien non résolu reste utile si aucune sélection manuelle n’a eu lieu", async () => {
  const rows = [seventh];
  const page = await open(fromEvent(publication(1), 21), rows);
  expect(page.queries()).toEqual([]);
  rows.push(revision(1));
  await reload();
  expect(page.queries()).toEqual([id(1)]);
  expect(active()[0]).toContain("v1");
});
it("la fermeture manuelle est conservée au retour du document demandé précédemment", async () => {
  const rows = [seventh];
  const page = await open(fromEvent(publication(1), 31), rows);
  press();
  await act(async () => {
    await Promise.resolve();
  });
  fireEvent.click(screen.getByRole("button", { name: "Masquer le graphe" }));
  expect(active()).toEqual([]);
  rows.push(revision(1));
  await reload();
  expect(active()).toEqual([]);
  expect(page.queries()).toEqual([id(7)]);
  expect(screen.getByLabelText("Que voulez-vous automatiser ?")).toHaveValue("Relire le chapitre");
});

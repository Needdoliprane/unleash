// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / T-F006-009. Distinguer une première page d’un catalogue complet.
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { FixtureTransport } from "../test/fixtureTransport";
import type { QueryResponse } from "../ipc/types";

const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const project = id(1000);
const first = "wf.palier1.debutant";
const reply = (result: unknown): QueryResponse => ({
  request_id: project,
  result,
  watermark: null,
});
function row(n: number, draft = false, version = 1) {
  return {
    workflow_id: n === 51 ? first : n === 52 ? "wf.livre.final" : "wf.section." + String(n),
    workflow_version_id: id(n + (draft ? 200 : 0)),
    version,
    status: draft ? "draft" : "published",
    digest: "sha256:" + "a".repeat(64),
  };
}
type More = (drafts: boolean) => QueryResponse | Promise<QueryResponse>;
async function page(more: More, mode: "single" | "paged" = "paged") {
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: ({ payload }) => {
        const drafts = payload.visibility === "draft";
        if (payload.opaque_cursor) return more(drafts);
        if (mode === "single") return reply({ items: [row(51, drafts, 4)] });
        return reply({
          items: Array.from({ length: 50 }, (_, i) => row(i + 1, drafts)),
          next_cursor: "off:50",
        });
      },
      ListRuns: reply({ items: [] }),
      SearchRoles: reply({ items: [] }),
    },
    commands: {
      CreateWorkflowDraft: (q) => ({
        receipt_id: id(999),
        aggregate_id: q.aggregate_id,
        command_id: q.command_id,
        operation_id: null,
        state: "completed",
        new_revision: 1,
        accepted_at: "2026-12-01T10:00:00Z",
        event_cursor: { stream_id: project, sequence: 1 },
      }),
    },
  });
  const root = render(
    <WorkflowDraftsSection transport={transport} projectId={project} onNavigateRuns={() => {}} />,
  );
  await act(async () => {
    await Promise.resolve();
  });
  const load = () => screen.getByTestId("tier-preset-load-tier-1-debutant");
  const create = async () => {
    fireEvent.click(load());
    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);
    });
    const src = transport.commands("CreateWorkflowDraft")[0]?.request.payload.source as {
      text: string;
    };
    return JSON.parse(src.text) as { workflow_id: string; version: number };
  };
  return { transport, load, create, root };
}
const more = (drafts: boolean) =>
  reply({ items: [row(50, drafts), row(51, drafts, 7), row(52, drafts)] });
it("prend la dernière version de la procédure même si elle est en deuxième page", async () => {
  const p = await page(more);
  const doc = await p.create();
  expect(doc.version, "version publiée hors première page").toBe(8);
  expect(doc.workflow_id).toBe(first);
  expect(screen.getByLabelText("Version précédente attendue")).toHaveValue(7);
});
it("recherche aussi les brouillons de la seconde page et n’énumère pas deux fois un recouvrement", async () => {
  const p = await page(more);
  const requests = p.transport.queries("ListWorkflows").map((q) => q.request.payload);
  expect(requests).toContainEqual({ visibility: "draft", page_size: 50, opaque_cursor: "off:50" });
  expect(requests).toContainEqual({ opaque_cursor: "off:50" });
  expect(screen.getAllByTitle("wf.section.50")).toHaveLength(1);
  expect(screen.getByTitle("wf.livre.final")).toHaveTextContent("v1");
  const user = userEvent.setup();
  const entries = screen.getByRole("combobox", { name: "Ouvrir un brouillon enregistré" });
  await user.type(entries, "livre");
  expect(await screen.findByRole("option", { name: /livre final/i })).toBeVisible();
});
it("le chargement incomplet ne suffit pas pour produire une version arbitraire", async () => {
  let finish!: (page: QueryResponse) => void;
  const delayed = new Promise<QueryResponse>((ok) => {
    finish = ok;
  });
  const p = await page((drafts) => (drafts ? more(true) : delayed));
  expect(p.load()).toBeDisabled();
  expect(p.transport.commands("CreateWorkflowDraft")).toHaveLength(0);
  await act(async () => {
    finish(more(false));
    await delayed;
  });
  expect(p.load()).toBeEnabled();
  expect((await p.create()).version).toBe(8);
});
it.each(["error", "cycle"])(
  "interrompt la lecture %s puis permet une actualisation complète",
  async (failure) => {
    let broken = true;
    const p = await page((drafts) => {
      if (drafts || !broken) return more(drafts);
      if (failure === "cycle") return reply({ items: [], next_cursor: "off:50" });
      return Promise.reject(new Error("lecture annulée"));
    });
    expect(p.load()).toBeDisabled();
    expect(p.transport.queries("ListWorkflows")).toHaveLength(4);
    expect(p.transport.commands("CreateWorkflowDraft")).toHaveLength(0);
    broken = false;
    fireEvent.click(screen.getByRole("button", { name: "Actualiser workflows" }));
    await waitFor(() => {
      expect(p.load()).toBeEnabled();
    });
    expect((await p.create()).version).toBe(8);
  },
);
it("ne refait pas une lecture lorsque la première réponse est complète", async () => {
  const p = await page(() => {
    throw Error("Deuxième page absente");
  }, "single");
  expect(p.transport.queries("ListWorkflows")).toHaveLength(2);
  expect((await p.create()).version).toBe(5);
});
it("arrête la pagination d’un volet fermé", async () => {
  let finish!: (page: QueryResponse) => void;
  const delayed = new Promise<QueryResponse>((ok) => {
    finish = ok;
  });
  const p = await page((drafts) => (drafts ? more(true) : delayed));
  p.root.unmount();
  await act(async () => {
    finish(reply({ items: [row(51)], next_cursor: "off:100" }));
    await delayed;
  });
  expect(
    p.transport.queries("ListWorkflows").some((q) => q.request.payload.opaque_cursor === "off:100"),
  ).toBe(false);
});

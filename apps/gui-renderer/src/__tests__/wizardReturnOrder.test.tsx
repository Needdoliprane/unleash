// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / T-F014-008. Deux ouvertures successives peuvent recevoir leurs réponses dans le désordre.
import { act, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { WorkflowCreationWizard } from "../components/wizards/WorkflowCreationWizard";
import { FixtureTransport } from "../test/fixtureTransport";
import type { CommandReceipt, GuiCommandInput } from "../ipc/types";
const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const project = id(100);
type Outcome = CommandReceipt["state"] | "error";
type Operation = "CreateWorkflowDraft" | "ValidateWorkflowDraft";
function replies() {
  const pending = new Map<string, (result: Outcome) => void>();
  let event = 0;
  function hold(req: GuiCommandInput) {
    return new Promise<CommandReceipt>((yes, no) => {
      pending.set(req.command_id, (state) => {
        if (state === "error") {
          no(new Error("Vérification différée"));
          return;
        }
        const sequence = ++event;
        yes({
          command_id: req.command_id,
          receipt_id: id(400 + sequence),
          accepted_at: "2026-12-01T10:00:00Z",
          aggregate_id: req.aggregate_id,
          new_revision: 1,
          operation_id: null,
          state,
          event_cursor: { stream_id: project, sequence },
          result_ref: null,
        });
      });
    });
  }
  const reply = (result: unknown) => ({ result, request_id: project, watermark: null });
  const bus = new FixtureTransport({
    queries: {
      ListProjects: reply({ items: [{ project_id: project, name: "Bibliothèque", revision: 1 }] }),
      ListWorkflows: reply({ items: [] }),
      ListRuns: reply({ items: [] }),
      SearchRoles: reply({ items: [] }),
    },
    commands: { CreateWorkflowDraft: hold, ValidateWorkflowDraft: hold },
  });
  const finish = async (operation: Operation, n: number, result: Outcome = "completed") => {
    const request = bus.commands(operation)[n]?.request;
    if (!request) throw new Error("Commande attendue");
    const release = pending.get(request.command_id);
    if (!release) throw new Error("Réponse manquante ou déjà livrée");
    pending.delete(request.command_id);
    await act(async () => {
      release(result);
      await Promise.resolve();
    });
  };
  return { bus, finish };
}
function writeDraft(title: string) {
  fireEvent.click(screen.getByTestId("workflow-template-report-synthesis"));
  fireEvent.click(screen.getByTestId("workflow-wizard-next"));
  fireEvent.change(screen.getByLabelText("Nom du workflow"), { target: { value: title } });
  fireEvent.change(screen.getByLabelText("Objectif"), {
    target: { value: "Objectif de " + title },
  });
}
function dismiss() {
  fireEvent.click(screen.getByRole("button", { name: "Fermer l’assistant workflow" }));
}
function save() {
  fireEvent.click(screen.getByTestId("workflow-wizard-save"));
}
const create = "CreateWorkflowDraft";
const verify = "ValidateWorkflowDraft";
function prepare() {
  const { bus, finish } = replies();
  const created = vi.fn<(draftId: string, source: string, projectId: string) => void>();
  const closed = vi.fn<() => void>();
  function Parent() {
    const [open, setOpen] = useState(true);
    const [shown, setShown] = useState("");
    return (
      <>
        <button
          type="button"
          onClick={() => {
            setOpen(true);
          }}
        >
          Revenir à la création
        </button>
        <output data-testid="visible-draft">{shown}</output>
        <WorkflowCreationWizard
          transport={bus}
          initialProjectId={project}
          isOpen={open}
          onClose={() => {
            closed();
            setOpen(false);
          }}
          onCreated={(draftId, source, p) => {
            created(draftId, source, p);
            setShown(draftId);
          }}
        />
      </>
    );
  }
  render(<Parent />);
  writeDraft("Premier");
  save();
  const next = () => {
    dismiss();
    fireEvent.click(screen.getByRole("button", { name: "Revenir à la création" }));
    writeDraft("Second");
  };
  const current = () => ({
    title: screen.queryByLabelText<HTMLInputElement>("Nom du workflow")?.value,
    goal: screen.queryByLabelText<HTMLTextAreaElement>("Objectif")?.value,
    alert: screen.queryByRole("alert")?.textContent ?? null,
    closed: closed.mock.calls.length,
  });
  const assertSecond = () => {
    expect(current(), "le second formulaire reste intact").toEqual({
      title: "Second",
      goal: "Objectif de Second",
      alert: null,
      closed: 1,
    });
  };
  const assertCalls = (delivered: number[]) => {
    const expected = delivered.map((i) => {
      const draft = bus.commands(create)[i]?.request;
      if (!draft) throw Error("Création manquante");
      const { text } = draft.payload.source as { text: string };
      const name = i === 0 ? "Premier" : "Second";
      expect(JSON.parse(text) as unknown).toMatchObject({
        name,
        description: "Objectif de " + name,
      });
      return [draft.aggregate_id, text, project];
    });
    expect(created.mock.calls).toEqual(expected);
    const creates = bus.commands(create);
    expect(new Set(creates.map((c) => c.request.aggregate_id)).size).toBe(creates.length);
    expect(bus.commands(verify).map((q) => q.request.payload.draft_id)).toEqual(
      expected.map(([draftId]) => draftId),
    );
  };
  return { bus, finish, next, assertSecond, assertCalls, closed };
}
const outcomes = ["completed", "accepted", "blocked", "rejected", "error"] as const;
it.each(outcomes)(
  "la vérification tardive %s ne prend pas la place de la deuxième saisie",
  async (result) => {
    const p = prepare();
    await p.finish(create, 0);
    expect(p.bus.commands(verify)).toHaveLength(1);
    p.next();
    await p.finish(verify, 0, result);
    p.assertSecond();
    expect(screen.getByTestId("workflow-wizard-save")).toBeEnabled();
    p.assertCalls([0]);
    expect(p.bus.commands(create)).toHaveLength(1);
  },
);
it.each(["error", "completed"] as const)(
  "une vérification %s de la première création ne libère pas la seconde",
  async (result) => {
    const p = prepare();
    await p.finish(create, 0);
    p.next();
    save();
    await p.finish(create, 1);
    expect(p.bus.commands(verify)).toHaveLength(2);
    await p.finish(verify, 0, result);
    p.assertSecond();
    expect(
      screen.getByTestId("workflow-wizard-save"),
      "attente de la seconde vérification",
    ).toBeDisabled();
    p.assertCalls([0, 1]);
    await p.finish(verify, 1);
    expect(p.closed).toHaveBeenCalledTimes(2);
    expect(screen.getByTestId("visible-draft")).toHaveTextContent(
      p.bus.commands(create)[1]?.request.aggregate_id ?? "ABSENT",
    );
    p.assertCalls([0, 1]);
  },
);
it.each(outcomes)(
  "après le retour du second, la première vérification %s ne remplace jamais le brouillon ouvert",
  async (result) => {
    const p = prepare();
    await p.finish(create, 0);
    p.next();
    save();
    await p.finish(create, 1);
    await p.finish(verify, 1);
    const latest = p.bus.commands(create)[1]?.request.aggregate_id ?? "ABSENT";
    expect(screen.getByTestId("visible-draft")).toHaveTextContent(latest);
    await p.finish(verify, 0, result);
    expect(
      screen.getByTestId("visible-draft").textContent,
      "le premier retour ne remplace pas le dernier brouillon",
    ).toBe(latest);
    expect(p.closed).toHaveBeenCalledTimes(2);
    expect(p.bus.commands(create)).toHaveLength(2);
    p.assertCalls([0, 1]);
  },
);
it.each(["completed", "rejected", "blocked", "error"] as const)(
  "une création %s arrivée après fermeture n’agit pas sur l’ouverture suivante",
  async (result) => {
    const p = prepare();
    p.next();
    save();
    await p.finish(create, 0, result);
    p.assertSecond();
    expect(screen.getByTestId("workflow-wizard-save")).toBeDisabled();
    expect(p.bus.commands(verify)).toHaveLength(0);
    await p.finish(create, 1);
    await p.finish(verify, 0);
    p.assertCalls([1]);
    expect(p.closed).toHaveBeenCalledTimes(2);
  },
);
it("une erreur avant fermeture laisse le premier brouillon acquis et accessible une fois", async () => {
  const p = prepare();
  await p.finish(create, 0);
  await p.finish(verify, 0, "error");
  p.assertCalls([0]);
  expect(screen.getByRole("alert")).toHaveTextContent("Vérification différée");
  expect(screen.queryByTestId("workflow-wizard-save")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Ouvrir le brouillon enregistré" }));
  expect(p.closed).toHaveBeenCalledOnce();
  expect(p.bus.commands(create)).toHaveLength(1);
  p.assertCalls([0]);
});

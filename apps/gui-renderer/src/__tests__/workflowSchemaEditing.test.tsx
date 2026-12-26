// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / T-F006-002. L’éditeur conserve la forme de la version ouverte.
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { VisualWorkflowEditor } from "../components/workflows/VisualWorkflowEditor";
import { FixtureTransport } from "../test/fixtureTransport";

const v1 = "unleash.workflow.v1";
const step = {
  id: "read",
  kind: "task",
  binding: "reader",
  task_type: "execute_skill",
  scope_key: "book",
  inputs: {},
  timeout_seconds: 10,
  max_attempts: 1,
};
function draft(schema: string, limit: number) {
  return {
    schema_version: schema,
    workflow_id: "wf.read",
    version: 1,
    name: "Lire un recueil",
    description: "Lecture puis synthèse.",
    bindings: { reader: { mode: "fixed", role: { id: "role.reader", version: 1 } } },
    ...(schema === v1 ? {} : { model_policy: "allowed_bounded" }),
    budget: {
      max_duration_seconds: 100,
      max_step_activations: limit,
      max_llm_calls: 3,
      max_output_tokens: 500,
      max_cost_microusd: 300,
      max_agent_executions: 2,
      ...(schema === v1 ? {} : { max_concurrent_action_executions: 1 }),
    },
    body: step,
    completion: { success_when: { op: "exists", path: "/results/read/status" } },
  };
}
async function picker(schema: string, limit: number) {
  const user = userEvent.setup();
  const write = vi.fn<(text: string) => void>();
  const before = draft(schema, limit);
  render(
    <VisualWorkflowEditor
      source={JSON.stringify(before)}
      onSourceChange={write}
      projectId={null}
      transport={new FixtureTransport({})}
    />,
  );
  const start = screen.getByRole("button", { name: "Ajouter une étape" });
  act(() => {
    start.focus();
  });
  await user.keyboard("{Enter}");
  const dialog = screen.getByRole("region", { name: "Choisir une étape" });
  expect(dialog).toHaveFocus();
  const category = (name: RegExp) => within(dialog).getByRole("button", { name });
  function written() {
    expect(write).toHaveBeenCalledOnce();
    return JSON.parse(write.mock.calls[0]?.[0] ?? "{}") as {
      schema_version: string;
      budget: Record<string, number>;
      body: { steps: unknown[] };
    };
  }
  return { category, write, user, written, before, start };
}
it.each([
  ["Branches parallèles", 100, 100, "parallel"],
  ["Branches parallèles", 4, 13, "parallel"],
  ["Condition Choisir", 4, 12, "choice"],
  ["Répétition", 4, 21, "repeat"],
  ["Arrêt explicite", 4, 11, "fail"],
] as const)(
  "v1 · %s avec plafond de %i conserve les six champs du budget",
  async (label, limit, next, kind) => {
    const { category, before, user, written } = await picker(v1, limit);
    await user.click(category(new RegExp("^" + label)));
    const doc = written();
    expect(doc.schema_version).toBe(v1);
    expect(doc.body.steps).toHaveLength(2);
    expect(doc.body.steps[0]).toEqual(step);
    expect(doc.body.steps[1]).toMatchObject({ kind });
    expect(doc.budget, "budget du profil v1").toStrictEqual({
      ...before.budget,
      max_step_activations: next,
    });
  },
);
it.each([/^Action Utiliser/, /^Pour chaque élément/])(
  "v1 · écarte le type étranger %s sans modifier le brouillon",
  async (label) => {
    const { category, write, user, start } = await picker(v1, 100);
    const button = category(label);
    expect(button, "catégorie hors v1").toBeDisabled();
    await user.click(button);
    expect(write).not.toHaveBeenCalled();
    await user.keyboard("{Escape}");
    expect(start).toHaveFocus();
  },
);
it.each(["unleash.workflow.v1.1", "unleash.workflow.v1.2"])(
  "%s conserve le plafond des actions et le propose à quatre pour un groupe",
  async (schema) => {
    const { category, user, written, before } = await picker(schema, 100);
    expect(category(/^Action Utiliser/)).toBeEnabled();
    await user.click(category(/^Branches parallèles/));
    const doc = written();
    expect(doc.schema_version).toBe(schema);
    expect(doc.budget).toStrictEqual({ ...before.budget, max_concurrent_action_executions: 4 });
  },
);
it.each(["unleash.workflow.v1.1", "unleash.workflow.v1.2"])(
  "%s accepte les collections avec leur version",
  async (schema) => {
    const { category, user, written, before } = await picker(schema, 100);
    await user.click(category(/^Pour chaque élément/));
    const doc = written();
    expect(doc.schema_version).toBe("unleash.workflow.v1.2");
    expect(doc.budget).toStrictEqual({ ...before.budget, max_step_activations: 111 });
    expect(doc.body.steps[1]).toMatchObject({ kind: "for_each", items: { path: "/input/items" } });
  },
);

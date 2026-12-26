// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / T-F014-010. Le JSON peut remplacer une étape sans changer sa position.
import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { FixtureTransport } from "../test/fixtureTransport";
const project = "00000000-0000-4000-8000-000000000101";
const draft = "00000000-0000-4000-8000-000000000102";
const action = (id: string) => ({
  id,
  kind: "action",
  operation: { id: "demo.data.observe", version: 1 },
  contract_profile: { id: "demo.contract.v1", version: 1 },
  scope_key: "book",
  inputs: {
    pages: { source: "literal", value: 5 },
    chapter: { source: "path", path: "/input/chapter" },
  },
  timeout_seconds: 30,
  max_attempts: 1,
  retry_policy: "never",
});
const task = (id: string) => ({
  id,
  kind: "task",
  task_type: "execute_skill",
  binding: "reader",
  scope_key: "chapter",
  inputs: { pages: 3 },
  timeout_seconds: 60,
  max_attempts: 1,
});
function edition(node: ReturnType<typeof action> | ReturnType<typeof task>) {
  return {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf.catalog",
    version: 1,
    name: "Lire un recueil",
    description: "Lecture par section",
    model_policy: "allowed_bounded",
    bindings: { reader: { mode: "fixed", role: { id: "role.reader", version: 1 } } },
    budget: {
      max_duration_seconds: 300,
      max_step_activations: 100,
      max_llm_calls: 2,
      max_output_tokens: 500,
      max_cost_microusd: 1000,
      max_agent_executions: 1,
      max_concurrent_action_executions: 2,
    },
    body: { kind: "sequence", id: "book", steps: [node, action("south")] },
    completion: { success_when: { op: "exists", path: "/results/south/status" } },
  };
}
async function inspect() {
  const empty = { request_id: project, watermark: null, result: { items: [] } };
  const bus = new FixtureTransport({
    queries: { ListWorkflows: empty, ListRuns: empty, SearchRoles: empty, GetRoleVersion: empty },
  });
  const source = JSON.stringify(edition(action("north")));
  render(
    <WorkflowDraftsSection
      transport={bus}
      projectId={project}
      onNavigateRuns={() => {}}
      createdDraft={{ id: draft, source, nonce: 1 }}
    />,
  );
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: /^North · Action/ }));
  const key = () => screen.getByLabelText("Nom de la nouvelle entrée");
  const add = () => screen.getByRole("button", { name: "Ajouter l’entrée" });
  const input = () => screen.getByLabelText<HTMLTextAreaElement>(/^Définition du workflow/);
  await user.type(key(), "notes");
  await user.click(screen.getByText("Édition avancée et contrôle des exécutions"));
  const replace = async (value: unknown) => {
    await user.click(input());
    fireEvent.change(input(), { target: { value: JSON.stringify(value, null, 2) } });
    await act(async () => {
      await Promise.resolve();
    });
  };
  return { bus, user, key, add, replace, read: () => JSON.parse(input().value) as unknown };
}
it.each([action("west"), task("north")])(
  "une nouvelle identité $id ou une autre forme $kind oublie le nom provisoire",
  async (node) => {
    const page = await inspect();
    const west = edition(node);
    await page.replace(west);
    expect(screen.getByLabelText("Identifiant de l’étape")).toHaveValue(node.id);
    const retained = (page.key() as HTMLInputElement).value;
    fireEvent.click(page.add());
    expect(page.read(), "aucune entrée étrangère ajoutée").toEqual(west);
    expect(retained).toBe("");
    expect(page.add()).toBeDisabled();
    expect(page.bus.commands("SaveWorkflowDraft")).toHaveLength(0);
  },
);
it("une entrée posée sur west n’emprunte ni le nom ni les choix de north", async () => {
  const p = await inspect();
  const west = action("west");
  west.inputs.chapter.path = "/input/second";
  west.inputs.pages.value = 12;
  await p.replace(edition(west));
  expect(p.key()).toHaveValue("");
  await p.user.type(p.key(), "volume");
  await p.user.click(p.add());
  expect(p.read()).toEqual(
    edition({
      ...west,
      inputs: { ...west.inputs, ...{ volume: { source: "literal", value: "" } } },
    }),
  );
});
it("l’édition d’autres propriétés de north garde le nom, les liaisons et les valeurs choisies", async () => {
  const p = await inspect();
  fireEvent.change(screen.getByLabelText("Délai maximal en secondes"), { target: { value: "42" } });
  fireEvent.change(screen.getByLabelText("Valeur de pages"), { target: { value: "9" } });
  fireEvent.change(screen.getByLabelText("Version du contrat"), { target: { value: "2" } });
  expect(p.key()).toHaveValue("notes");
  const changed = action("north");
  changed.timeout_seconds = 42;
  changed.inputs.pages.value = 9;
  changed.contract_profile.version = 2;
  expect(p.read()).toEqual(edition(changed));
  const next = { ...edition(changed), name: "Deuxième lecture" };
  await p.replace(next);
  expect(p.key()).toHaveValue("notes");
  expect(p.add()).toBeEnabled();
  await p.user.click(p.add());
  expect(p.read()).toEqual({
    ...next,
    body: {
      ...next.body,
      steps: [
        { ...changed, inputs: { ...changed.inputs, notes: { source: "literal", value: "" } } },
        action("south"),
      ],
    },
  });
  expect(p.key()).toHaveValue("");
});
it("le passage north vers west puis north ne ressuscite pas le nom non validé", async () => {
  const p = await inspect();
  await p.replace(edition(action("west")));
  await p.replace(edition(action("north")));
  expect(p.key()).toHaveValue("");
  expect(p.read()).toEqual(edition(action("north")));
});

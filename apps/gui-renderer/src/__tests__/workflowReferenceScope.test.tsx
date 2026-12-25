// SPDX-License-Identifier: Apache-2.0
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { VisualWorkflowEditor } from "../components/workflows/VisualWorkflowEditor";
import { workflowNodeAt } from "../components/workflows/visualWorkflowEditorModel";
import { FixtureTransport } from "../test/fixtureTransport";

function action(id: string) {
  return {
    id,
    kind: "action",
    operation: { id: "fixture.observe-row", version: 1 },
    contract_profile: { id: "fixture.observation", version: 1 },
    scope_key: "fixture-records",
    inputs: { document: { source: "path", path: "/input/file" } },
    timeout_seconds: 30,
    max_attempts: 1,
    retry_policy: "never",
  };
}
const source = {
  schema_version: "unleash.workflow.v1.2",
  workflow_id: "wf.champs",
  version: 1,
  name: "Brouillon",
  description: "Lecture locale",
  bindings: {},
  model_policy: "forbidden",
  budget: {
    max_duration_seconds: 60,
    max_step_activations: 100,
    max_llm_calls: 0,
    max_output_tokens: 0,
    max_cost_microusd: 0,
    max_agent_executions: 0,
    max_concurrent_action_executions: 3,
  },
  body: {
    id: "suite",
    kind: "sequence",
    steps: [
      action("base"),
      {
        id: "duo",
        kind: "parallel",
        join: "all",
        branches: [
          { id: "ouest", kind: "sequence", steps: [action("titre"), action("texte")] },
          action("est"),
        ],
      },
      {
        id: "choix",
        kind: "choice",
        cases: [{ when: { op: "exists", path: "/input/file" }, then: action("bleu") }],
        otherwise: action("vert"),
      },
      {
        id: "lignes",
        kind: "for_each",
        items: { source: "path", path: "/input/rows" },
        max_items: 3,
        batch_size: 1,
        body: action("ligne"),
        after_batch: action("lot"),
      },
      action("bilan"),
    ],
  },
  completion: { success_when: { op: "exists", path: "/results/suite/status" } },
};
const paths = [
  ["/body/steps/0", []],
  ["/body/steps/1/branches/0/steps/1", ["Base", "Titre"]],
  ["/body/steps/1/branches/1", ["Base"]],
  ["/body/steps/2/otherwise", ["Base", "Duo"]],
  ["/body/steps/3/after_batch", ["Base", "Duo", "Choix"]],
  ["/body/steps/4", ["Base", "Duo", "Choix", "Lignes"]],
] as const;
const loop = "/body/steps/3";
async function open(path: string) {
  const user = userEvent.setup();
  const write = vi.fn<(text: string) => void>();
  render(
    <VisualWorkflowEditor
      source={JSON.stringify(source)}
      projectId={null}
      transport={new FixtureTransport({})}
      selectedPath={path}
      onSourceChange={write}
    />,
  );
  const field = screen.getByRole("combobox", {
    name: path === loop ? "Liste à parcourir" : "Donnée pour document",
  });
  const group = field.closest<HTMLElement>(".smart-field");
  if (!group) throw new Error("Champ absent");
  await user.click(within(group).getByRole("button", { name: /^Afficher les choix/ }));
  return { user, field, write };
}
function options() {
  return within(screen.getByRole("listbox"))
    .queryAllByRole("option")
    .map((el) => el.textContent);
}
it.each(paths)(
  "ne propose à %s que des producteurs terminés dans sa portée",
  async (path, visible) => {
    const { write } = await open(path);
    expect(options(), "les sources proposées respectent la portée").toEqual(
      visible.length ? visible.map((name) => "Sortie de " + name) : ["Aucun choix disponible."],
    );
    expect(write).not.toHaveBeenCalled();
  },
);
it("n’expose aucune sortie dynamique pour la collection d’une boucle", async () => {
  const { write, user } = await open(loop);
  expect(options(), "les sources proposées respectent la portée").toEqual([
    "Liste fournie au lancement",
  ]);
  await user.click(screen.getByRole("option", { name: "Liste fournie au lancement" }));
  const changed: unknown = JSON.parse(write.mock.lastCall?.[0] ?? "null");
  expect(workflowNodeAt(changed, loop)).toMatchObject({
    items: { source: "path", path: "/input/items" },
  });
});
it("conserve le chemin personnalisé d’une collection fourni par le lecteur", async () => {
  const { write, field, user } = await open(loop);
  await user.keyboard("{Escape}");
  fireEvent.change(field, { target: { value: "/input/groupes" } });
  const changed: unknown = JSON.parse(write.mock.lastCall?.[0] ?? "null");
  expect(workflowNodeAt(changed, loop)).toMatchObject({
    items: { source: "path", path: "/input/groupes" },
  });
});
it("relie le consommateur au résultat sélectionné et garde le chemin de sa branche sœur", async () => {
  const target = "/body/steps/1/branches/0/steps/1";
  const { write, user } = await open(target);
  await user.click(screen.getByRole("option", { name: "Sortie de Titre" }));
  const changed: unknown = JSON.parse(write.mock.lastCall?.[0] ?? "null");
  expect(workflowNodeAt(changed, target)).toMatchObject({
    inputs: { document: { source: "path", path: "/results/titre/outputs" } },
  });
  expect(workflowNodeAt(changed, "/body/steps/1/branches/1")).toEqual(action("est"));
});

// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / T-F014-010. Le brouillon local est attribué au nœud sélectionné.
import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { FixtureTransport } from "../test/fixtureTransport";
import { VisualWorkflowEditor } from "../components/workflows/VisualWorkflowEditor";

function mount() {
  const action = (id: string) => ({
    id,
    kind: "action",
    operation: { id: "demo.data.observe", version: 1 },
    contract_profile: { id: "demo.contract.v1", version: 1 },
    scope_key: "book",
    inputs: {},
    timeout_seconds: 30,
    max_attempts: 1,
    retry_policy: "never",
  });
  const source = {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf.catalog",
    version: 1,
    name: "Lire un recueil",
    description: "Lecture par section",
    model_policy: "forbidden",
    bindings: {},
    budget: {
      max_duration_seconds: 300,
      max_step_activations: 100,
      max_llm_calls: 0,
      max_output_tokens: 0,
      max_cost_microusd: 0,
      max_agent_executions: 0,
      max_concurrent_action_executions: 2,
    },
    body: { kind: "sequence", id: "book", steps: [action("north"), action("south")] },
    completion: { success_when: { op: "exists", path: "/results/south/status" } },
  };
  const write = vi.fn<(source: string) => void>();
  const transport = new FixtureTransport({});
  function Wrapper() {
    const [text, setText] = useState(JSON.stringify(source));
    return (
      <VisualWorkflowEditor
        source={text}
        transport={transport}
        projectId={null}
        onSourceChange={(next) => {
          write(next);
          setText(next);
        }}
      />
    );
  }
  render(<Wrapper />);
  return {
    write,
    user: userEvent.setup(),
    source,
    north: () => screen.getByRole("button", { name: /^North · Action/ }),
    south: () => screen.getByRole("button", { name: /^South · Action/ }),
    id: () => screen.getByLabelText("Identifiant de l’étape"),
    input: () => screen.getByLabelText("Nom de la nouvelle entrée"),
  };
}
it.each(["", "incomplet.", "mauvais titre"])(
  "ne réutilise pas la saisie %s en sortant du champ intact d’une autre étape",
  async (value) => {
    const { write, user, id, north, south } = mount();
    await user.click(north());
    await user.clear(id());
    if (value) await user.type(id(), value);
    expect(id()).toBeInvalid();
    await user.click(south());
    expect(write).not.toHaveBeenCalled();
    expect(id()).toHaveValue("south");
    await user.click(id());
    await user.tab();
    expect(write, "aucune écriture sur la deuxième étape").not.toHaveBeenCalled();
    expect(id()).toHaveValue("south");
  },
);
it("n’attribue pas le nom d’entrée provisoire au nœud atteint par le clavier", async () => {
  const { write, user, input, north, south } = mount();
  await user.click(north());
  await user.type(input(), "pages");
  act(() => {
    south().focus();
  });
  await user.keyboard("{Enter}");
  expect(screen.getByLabelText("Identifiant de l’étape")).toHaveValue("south");
  expect(input(), "champ propre au deuxième nœud").toHaveValue("");
  expect(screen.getByRole("button", { name: "Ajouter l’entrée" })).toBeDisabled();
  expect(write).not.toHaveBeenCalled();
});
it("valide une saisie corrigée sur le nœud actif et suit sa référence", async () => {
  const { write, user, id, source, south } = mount();
  await user.click(south());
  await user.clear(id());
  await user.type(id(), "chapter.");
  await user.tab();
  expect(write).not.toHaveBeenCalled();
  await user.type(id(), "two");
  await user.tab();
  expect(write).toHaveBeenCalledOnce();
  expect(JSON.parse(write.mock.calls[0]?.[0] ?? "{}") as unknown).toEqual({
    ...source,
    body: {
      ...source.body,
      steps: [source.body.steps[0], { ...source.body.steps[1], id: "chapter.two" }],
    },
    completion: { success_when: { op: "exists", path: "/results/chapter.two/status" } },
  });
});
it("une nouvelle entrée du même nœud reste éditable puis se vide après son ajout", async () => {
  const { user, write, north, input } = mount();
  await user.click(north());
  await user.type(input(), "pages");
  await user.click(screen.getByRole("button", { name: "Ajouter l’entrée" }));
  expect(input()).toHaveValue("");
  expect(screen.getByLabelText("Valeur de pages")).toHaveValue("");
  expect(write).toHaveBeenCalledOnce();
});
it("une modification du JSON avancé au même chemin annule la saisie devenue étrangère", async () => {
  const user = userEvent.setup();
  const write = vi.fn<(text: string) => void>();
  const transport = new FixtureTransport({});
  const view = (id: string) => (
    <VisualWorkflowEditor
      source={JSON.stringify({
        name: "Lecture",
        body: { id, kind: "fail", code: "STOP", message: "Fin" },
      })}
      projectId={null}
      selectedPath="/body"
      onSourceChange={write}
      transport={transport}
    />
  );
  const { rerender } = render(view("north"));
  const id = () => screen.getByLabelText("Identifiant de l’étape");
  await user.clear(id());
  await user.type(id(), "incomplet.");
  await user.tab();
  expect(write).not.toHaveBeenCalled();
  rerender(view("west"));
  expect(id()).toHaveValue("west");
  await user.click(id());
  await user.tab();
  expect(write, "aucune écriture sur la valeur relue").not.toHaveBeenCalled();
});

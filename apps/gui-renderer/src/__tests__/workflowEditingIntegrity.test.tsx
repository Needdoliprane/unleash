// SPDX-License-Identifier: Apache-2.0
// T-F014-007 / AC-F014-007 / REQ-UI-007 — round trips through the workflow editor.
import { useState } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import {
  WorkflowGuardFields,
  WorkflowInputFields,
} from "../components/workflows/WorkflowNodeFields";
import {
  editWorkflowNode,
  estimateStaticStepActivations,
} from "../components/workflows/visualWorkflowEditorModel";
import {
  duplicateWorkflowStepAtPath,
  parseImportedWorkflowJson,
  summarizeWorkflowScale,
} from "../components/workflows/workflowTierPresets";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { FixtureTransport } from "../test/fixtureTransport";

function action(id: string, inputs: Record<string, unknown> = {}) {
  return {
    id,
    kind: "action",
    operation: { id: "demo.data.observe", version: 1 },
    contract_profile: { id: "demo.contract.v1", version: 1 },
    scope_key: "default",
    inputs,
    timeout_seconds: 30,
    max_attempts: 1,
    retry_policy: "never",
  };
}

function workflow(body: Record<string, unknown>) {
  return {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf.edit",
    version: 1,
    name: "Factures",
    description: "Calcul par facture",
    model_policy: "forbidden",
    bindings: {},
    budget: {
      max_duration_seconds: 60,
      max_step_activations: 48,
      max_llm_calls: 0,
      max_output_tokens: 0,
      max_cost_microusd: 0,
      max_agent_executions: 0,
      max_concurrent_action_executions: 2,
    },
    body,
    completion: { success_when: { op: "exists", path: "/results/root" } },
  };
}

function duplicate(doc: ReturnType<typeof workflow>, path: string) {
  const copy = duplicateWorkflowStepAtPath(doc, path);
  if (!copy) throw new Error("Missing duplicated step");
  const imported = parseImportedWorkflowJson(JSON.stringify(copy.document));
  if (!imported.ok) throw new Error(imported.error);
  return imported.document;
}

it("FIAB-601: preserves literal records and nested IDs when duplicating a workflow step", () => {
  const value = {
    kind: "invoice",
    id: "facture.0042",
    inputs: { label: "Acier" },
    lines: [{ kind: "line", id: "ligne.7" }],
  };
  const step = action("collect", { invoice: { source: "literal", value } });
  const group = { kind: "sequence", id: "group", steps: [step] };
  const doc = workflow({ kind: "sequence", id: "root", steps: [group] });
  const result = duplicate(doc, "/body/steps/0");
  expect(result.body).toMatchObject({
    steps: [group, { id: "group_copie", steps: [{ ...step, id: "collect_copie" }] }],
  });
  const second = duplicateWorkflowStepAtPath(result, "/body/steps/0");
  if (!second) throw new Error("Missing second copy");
  const third = duplicateWorkflowStepAtPath(second.document, "/body/steps/0");
  if (!third) throw new Error("Missing third copy");
  const body = JSON.parse(JSON.stringify(third.document.body)) as {
    steps: Array<typeof group>;
  };
  const ids = body.steps.flatMap((item) => [item.id, ...item.steps.map((child) => child.id)]);
  expect(ids).toHaveLength(8);
  expect(new Set(ids).size, "FIAB-1293: unique nested step IDs after repeated copies").toBe(8);
});

it("FIAB-602: renames references but leaves host paths in user literals intact", () => {
  const path = "/results/collect/outputs/total";
  const record = { path, nested: { path: "/items/collect/index" } };
  const doc = workflow({
    kind: "sequence",
    id: "root",
    steps: [
      action("collect"),
      action("sum", {
        total: { source: "path", path },
        invoice: { source: "literal", value: record },
      }),
    ],
  });
  const edited = editWorkflowNode(doc, "/body/steps/0", { id: "read" });
  expect(edited.body).toMatchObject({
    steps: [
      { id: "read" },
      {
        inputs: {
          total: { source: "path", path: "/results/read/outputs/total" },
          invoice: { source: "literal", value: record },
        },
      },
    ],
  });
});

it("FIAB-602 (parallel): renames a branch key only in its owning parallel result", () => {
  const doc = workflow({
    kind: "parallel",
    id: "root",
    join: "all",
    branches: [action("collect"), action("sum")],
  });
  doc.completion.success_when.path = "/results/root/outputs/branches/collect/status";
  const edited = editWorkflowNode(doc, "/body/branches/0", { id: "read" });
  expect(edited.completion).toEqual({
    success_when: { op: "exists", path: "/results/root/outputs/branches/read/status" },
  });
  expect(doc.completion.success_when.path).toBe("/results/root/outputs/branches/collect/status");
});

it("FIAB-604: rewires copied data links inside the group without retargeting the external producer", () => {
  const path = "/results/collect/outputs/total";
  const inputs = {
    internal: { source: "path", path },
    external: { source: "path", path: "/results/outside/outputs/tax" },
    archive: { source: "literal", value: { path } },
  };
  const group = {
    kind: "sequence",
    id: "group",
    steps: [action("collect"), action("sum", inputs)],
  };
  const doc = workflow({ kind: "sequence", id: "root", steps: [action("outside"), group] });
  const result = duplicate(doc, "/body/steps/1");
  expect(result.body).toMatchObject({
    steps: [
      action("outside"),
      group,
      {
        id: "group_copie",
        steps: [
          { id: "collect_copie" },
          {
            id: "sum_copie",
            inputs: {
              ...inputs,
              internal: { source: "path", path: "/results/collect_copie/outputs/total" },
            },
          },
        ],
      },
    ],
  });
});

it("FIAB-604 (parallel): rewires copied references to a parallel branch within its owning projection", () => {
  const block = {
    kind: "parallel",
    id: "stores",
    join: "all",
    branches: [action("collect"), action("sum")],
  };
  const read = action("verify", {
    status: { source: "path", path: "/results/stores/outputs/branches/collect/status" },
  });
  const group = { id: "bundle", kind: "sequence", steps: [block, read] };
  const doc = workflow({ kind: "sequence", id: "root", steps: [group] });
  expect(duplicate(doc, "/body/steps/0").body).toMatchObject({
    steps: [
      group,
      {
        steps: [
          { id: "stores_copie" },
          {
            inputs: {
              status: { path: "/results/stores_copie/outputs/branches/collect_copie/status" },
            },
          },
        ],
      },
    ],
  });
});

function loop(body: Record<string, unknown>, count: number) {
  return {
    kind: "for_each",
    id: "rows",
    items: { source: "path", path: "/input/rows" },
    max_items: count,
    batch_size: 2,
    body,
  };
}

it("FIAB-605: charges after_batch once per batch including a partial final batch", () => {
  const doc = workflow({ ...loop(action("work"), 31), id: "root", after_batch: action("close") });
  const result = duplicate(doc, "/body/after_batch");
  // 1 loop + 31 bodies + 16 batches, each with a sequence and two leaves.
  expect(estimateStaticStepActivations(result.body)).toBe(80);
  expect(result.budget).toMatchObject({ max_step_activations: 88 });
  const exact = workflow({ ...loop(action("work"), 30), id: "root", after_batch: action("close") });
  const copied = duplicate(exact, "/body/after_batch");
  // 1 + 30 + 15 × (1 + 2), sans seizième clôture.
  expect(estimateStaticStepActivations(copied.body), "FIAB-1283: no partial batch").toBe(76);
  expect(copied.budget).toMatchObject({ max_step_activations: 84 });
});

it("FIAB-605 (attempts): includes every allowed attempt in the draft activation suggestion", () => {
  const retry = (id: string) => ({ ...action(id), max_attempts: 10, retry_policy: "read_only" });
  const doc = workflow({ kind: "sequence", id: "root", steps: [retry("one"), retry("two")] });
  doc.budget.max_step_activations = 21;
  const result = duplicate(doc, "/body/steps/0");
  expect(estimateStaticStepActivations(result.body)).toBe(31);
  expect(result.budget).toMatchObject({ max_step_activations: 39 });
  doc.budget.max_step_activations = 70;
  const preserved = duplicate(doc, "/body/steps/0");
  expect(preserved.budget, "FIAB-1284: keep the larger configured allowance").toMatchObject({
    max_step_activations: 70,
  });
});

function repeat(id: string, max_iterations: number) {
  return {
    id,
    kind: "repeat",
    max_iterations,
    until: { op: "exists", path: "/input/done" },
    body: action(`${id}.work`),
  };
}

it("FIAB-605 (choice): charges only the costliest alternative on each of ten thousand rows", () => {
  const choice = {
    kind: "choice",
    id: "select",
    cases: [{ when: { op: "exists", path: "/input/ok" }, then: repeat("first", 5) }],
    otherwise: repeat("second", 5),
  };
  const doc = workflow({
    kind: "sequence",
    id: "root",
    steps: [loop(choice, 10000), action("done")],
  });
  doc.budget.max_step_activations = 70003;
  const result = duplicate(doc, "/body/steps/1");
  expect(estimateStaticStepActivations(result.body)).toBe(70004);
  expect(result.budget).toMatchObject({ max_step_activations: 70012 });

  // Une branche plus courte ne réduit pas le coût de la branche par défaut.
  const firstCase = choice.cases[0];
  if (!firstCase) throw new Error("Missing first choice case");
  firstCase.then = repeat("first", 2);
  const asymmetric = duplicate(doc, "/body/steps/1");
  expect(
    estimateStaticStepActivations(asymmetric.body),
    "FIAB-1282: maximum including otherwise",
  ).toBe(70004);
  expect(asymmetric.budget).toMatchObject({ max_step_activations: 70012 });
});

it("FIAB-605 (ceiling): does not invalidate a legal bound with the editor's eight-step margin", () => {
  const doc = workflow({
    kind: "sequence",
    id: "root",
    steps: [loop(repeat("inner", 9), 9999), action("done")],
  });
  doc.budget.max_step_activations = 99993;
  const result = duplicate(doc, "/body/steps/1");
  expect(estimateStaticStepActivations(result.body)).toBe(99994);
  expect(result.budget).toMatchObject({ max_step_activations: 100000 });
});

function Inputs({ initial }: { initial: number | boolean }) {
  const [source, setSource] = useState(
    JSON.stringify({ amount: { source: "literal", value: initial } }),
  );
  return (
    <>
      <WorkflowInputFields
        value={JSON.parse(source) as unknown}
        action
        suggestions={[]}
        onChange={(next) => {
          setSource(JSON.stringify(next));
        }}
      />
      <output data-testid="serialized-input">{source}</output>
    </>
  );
}

it("FIAB-615: keeps a negative number through the intermediate minus sign and JSON round trip", async () => {
  const user = userEvent.setup();
  render(<Inputs initial={12} />);
  const field = screen.getByLabelText("Valeur de amount");
  await user.click(field);
  await user.keyboard("{Control>}a{/Control}-7");
  await user.tab();
  expect(screen.getByTestId("serialized-input").textContent).toBe(
    JSON.stringify({ amount: { source: "literal", value: -7 } }),
  );
  expect(field).toBeEnabled();
  await user.click(field);
  await user.keyboard("{Control>}a{/Control}-7.25");
  await user.tab();
  expect(
    screen.getByTestId("serialized-input").textContent,
    "FIAB-1285: negative decimal after a second edit",
  ).toBe(JSON.stringify({ amount: { source: "literal", value: -7.25 } }));
});

it("FIAB-615 (boolean): persists both boolean choices without resetting intermediate keystrokes to false", async () => {
  const user = userEvent.setup();
  render(<Inputs initial={false} />);
  const field = screen.getByLabelText("Valeur de amount");
  if (field instanceof HTMLSelectElement) await user.selectOptions(field, "true");
  else {
    await user.click(field);
    await user.keyboard("{Control>}a{/Control}true");
  }
  expect(screen.getByTestId("serialized-input").textContent).toBe(
    JSON.stringify({ amount: { source: "literal", value: true } }),
  );
  await user.selectOptions(field, "false");
  expect(screen.getByTestId("serialized-input").textContent).toBe(
    JSON.stringify({ amount: { source: "literal", value: false } }),
  );
});

function Guard() {
  const [guard, setGuard] = useState<Record<string, unknown>>({
    op: "exists",
    path: "/input/montant",
  });
  return (
    <>
      <WorkflowGuardFields value={guard} onChange={setGuard} />
      <output data-testid="serialized-guard">{JSON.stringify(guard)}</output>
    </>
  );
}

it.each(["gte", "gt", "lt", "lte"])(
  "FIAB-617: keeps the threshold numeric after choosing %s",
  (op) => {
    render(<Guard />);
    fireEvent.change(screen.getByLabelText("Comparaison"), { target: { value: op } });
    const threshold = screen.getByLabelText("Valeur attendue");
    fireEvent.change(threshold, { target: { value: "42" } });
    expect(screen.getByTestId("serialized-guard").textContent).toBe(
      JSON.stringify({ op, path: "/input/montant", value: 42 }),
    );
  },
);

it("FIAB-603: counts only workflow branches and ignores literal arrays in the inputs", () => {
  const value = { kind: "parallel", branches: ["nord", "sud", "est", "ouest"] };
  const first = action("first", { regions: { source: "literal", value } });
  const group = { kind: "parallel", join: "all", id: "group", branches: [first, action("second")] };
  const nested = { kind: "parallel", join: "all", id: "root", branches: [group, action("third")] };
  expect(
    [first, group, nested].map((body) => summarizeWorkflowScale(workflow(body)).parallelBranches),
  ).toEqual([0, 2, 4]);
  // Trois actions et deux groupes parallèles, sans les données littérales.
  expect(estimateStaticStepActivations(nested), "FIAB-1287: nested parallel activations").toBe(5);
});

it("FIAB-611: edits the selected step after moving it from the list", async () => {
  const user = userEvent.setup();
  const projectId = "00000000-0000-4000-8000-000000000101";
  const id = "00000000-0000-4000-8000-000000000102";
  const empty = { request_id: projectId, watermark: null, result: { items: [] } };
  const transport = new FixtureTransport({
    queries: { ListWorkflows: empty, ListRuns: empty, SearchRoles: empty },
  });
  const source = JSON.stringify(
    workflow({ id: "root", kind: "sequence", steps: [action("collect"), action("sum")] }),
  );
  render(
    <WorkflowDraftsSection
      transport={transport}
      projectId={projectId}
      onNavigateRuns={() => {}}
      createdDraft={{ id, source, nonce: 1 }}
    />,
  );
  await user.click(await screen.findByRole("button", { name: /^Collect ·/u }));
  expect(screen.getByLabelText("Identifiant de l’étape")).toHaveValue("collect");
  await user.click(screen.getByTestId("step-move-down-collect"));
  fireEvent.change(screen.getByLabelText("Délai maximal en secondes"), { target: { value: "42" } });
  const editor = screen.getByLabelText(/^Définition du workflow/u);
  if (!(editor instanceof HTMLTextAreaElement)) throw new Error("Missing source");
  expect(JSON.parse(editor.value) as unknown).toMatchObject({
    body: {
      steps: [
        { id: "sum", timeout_seconds: 30 },
        { id: "collect", timeout_seconds: 42 },
      ],
    },
  });
  await user.click(screen.getByTestId("step-move-up-collect"));
  fireEvent.change(screen.getByLabelText("Délai maximal en secondes"), { target: { value: "53" } });
  expect(
    JSON.parse(editor.value) as unknown,
    "FIAB-1286: restore order and edit the same step",
  ).toMatchObject({
    body: {
      steps: [
        { id: "collect", timeout_seconds: 53 },
        { id: "sum", timeout_seconds: 30 },
      ],
    },
  });
});

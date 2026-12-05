// SPDX-License-Identifier: Apache-2.0
import { describe, expect, it, vi } from "vitest";
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import { useState } from "react";
import { WorkflowInputFields } from "../components/workflows/WorkflowNodeFields";
import { VisualWorkflowEditor } from "../components/workflows/VisualWorkflowEditor";
import {
  appendWorkflowNode,
  editWorkflowNode,
  moveWorkflowNode,
  removeWorkflowNode,
  workflowNodeAt,
} from "../components/workflows/visualWorkflowEditorModel";
import { FixtureTransport } from "../test/fixtureTransport";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { buildWorkflowGraph } from "../components/workflows/workflowGraphModel";

const source = {
  schema_version: "unleash.workflow.v1.2",
  workflow_id: "wf.receipts",
  name: "Factures",
  version: 3,
  model_policy: "forbidden",
  bindings: { reader: { mode: "fixed", role: { id: "role.reader", version: 2 } } },
  body: {
    id: "pipeline",
    kind: "sequence",
    steps: [
      {
        id: "read",
        kind: "action",
        operation: { id: "read", version: 4 },
        inputs: { file: { source: "path", path: "/input/file" } },
      },
      {
        id: "check",
        kind: "choice",
        cases: [
          {
            when: { op: "exists", path: "/results/read/outputs" },
            then: { id: "ok", kind: "fail", code: "OK", message: "Données reçues" },
          },
        ],
        otherwise: { id: "bad", kind: "fail", code: "MISSING", message: "Données manquantes" },
      },
    ],
  },
  completion: { success_when: { op: "exists", path: "/results/read/status" } },
  extension: { future: [1, 2] },
};

describe("REQ-UI-007 éditeur visuel de workflow", () => {
  it("renomme une étape avec ses références sans perdre les versions, branches et champs inconnus", () => {
    const updated = editWorkflowNode(source, "/body/steps/0", { id: "load" });
    expect(workflowNodeAt(updated, "/body/steps/0")).toMatchObject({
      id: "load",
      operation: { id: "read", version: 4 },
    });
    expect(updated).toMatchObject({
      extension: source.extension,
      bindings: source.bindings,
      completion: { success_when: { path: "/results/load/status" } },
    });
    expect(workflowNodeAt(updated, "/body/steps/1/cases/0/then")).toMatchObject({ id: "ok" });
    expect(JSON.stringify(updated)).toContain("/results/load/outputs");
    expect(source.body.steps[0]?.id).toBe("read");
  });

  it("ajoute après la sélection puis réordonne et supprime uniquement les frères concernés", () => {
    const added = appendWorkflowNode(source, "/body/steps/0", {
      id: "extra",
      kind: "fail",
      code: "STOP",
      message: "Arrêt",
    });
    expect(workflowNodeAt(added, "/body/steps/1")).toMatchObject({ id: "extra" });
    const moved = moveWorkflowNode(added, "/body/steps/1", 1);
    expect(workflowNodeAt(moved, "/body/steps/2")).toMatchObject({ id: "extra" });
    expect(removeWorkflowNode(moved, "/body/steps/2")).toEqual(source);
  });

  it("ajoute dans une branche par séquence, préserve sa garde et refuse la suppression de sa dernière étape", () => {
    const path = "/body/steps/1/cases/0/then";
    const added = appendWorkflowNode(source, path, {
      id: "extra",
      kind: "fail",
      code: "STOP",
      message: "Arrêt",
    });
    expect(workflowNodeAt(added, path)).toMatchObject({
      kind: "sequence",
      steps: [{ id: "ok" }, { id: "extra" }],
    });
    expect(workflowNodeAt(added, "/body/steps/1")).toMatchObject({
      cases: [{ when: { path: "/results/read/outputs" } }],
    });
    expect(removeWorkflowNode(source, path)).toEqual(source);
  });

  it("permet l’ajout au clavier puis l’édition de l’étape sans ouvrir JSON", async () => {
    const onChange = vi.fn();
    const user = userEvent.setup();
    render(
      <VisualWorkflowEditor
        source={JSON.stringify(source)}
        onSourceChange={onChange}
        projectId={null}
        transport={new FixtureTransport({})}
      />,
    );
    const add = screen.getByRole("button", { name: "Ajouter une étape" });
    act(() => {
      add.focus();
    });
    await user.keyboard("{Enter}");
    await user.click(screen.getByRole("button", { name: /^Arrêt explicite/ }));
    expect(onChange).toHaveBeenCalledOnce();
    const parsed: unknown = JSON.parse(String(onChange.mock.calls[0]?.[0]));
    expect(workflowNodeAt(parsed, "/body/steps/2")).toMatchObject({ kind: "fail" });
  });

  it("édite une condition et les entrées dans le tiroir puis relie la nouvelle étape", async () => {
    const user = userEvent.setup();
    let current = source;
    function Editor() {
      const [text, setText] = useState(JSON.stringify(source));
      return (
        <VisualWorkflowEditor
          source={text}
          onSourceChange={(next) => {
            current = JSON.parse(next) as typeof source;
            setText(next);
          }}
          projectId={null}
          transport={new FixtureTransport({})}
        />
      );
    }
    render(<Editor />);
    await user.click(screen.getByRole("button", { name: /Read · Action/ }));
    await user.clear(screen.getByRole("textbox", { name: "Identifiant de l’étape" }));
    await user.type(screen.getByRole("textbox", { name: "Identifiant de l’étape" }), "load");
    await user.tab();
    expect(workflowNodeAt(current, "/body/steps/0")).toMatchObject({
      id: "load",
      operation: { version: 4 },
    });
    await user.click(screen.getByRole("button", { name: "Insérer une étape après" }));
    await user.click(screen.getByRole("button", { name: /^Condition Choisir/ }));
    const graph = buildWorkflowGraph(current);
    expect(
      graph?.nodes.every(
        (node) => node.id === "input" || graph.edges.some((edge) => edge.to === node.id),
      ),
    ).toBe(true);
    await user.click(screen.getByRole("button", { name: /Step 1 · Condition/ }));
    const condition = within(screen.getByRole("dialog", { name: "Configurer l’étape" })).getByRole(
      "textbox",
      { name: "Chemin de la donnée" },
    );
    await user.clear(condition);
    await user.type(condition, "/input/invoice");
    expect(workflowNodeAt(current, "/body/steps/1")).toMatchObject({
      cases: [{ when: { op: "exists", path: "/input/invoice" } }],
    });
    await user.click(screen.getByRole("button", { name: "Déplacer avant" }));
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", { name: "Configurer l’étape" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Step 1 · Condition/ })).toHaveFocus();
  });

  it("conserve les modifications après conflit et exige une relecture explicite avant une nouvelle sauvegarde", async () => {
    const user = userEvent.setup();
    const project = "00000000-0000-4000-8000-000000000101";
    const requestId = "00000000-0000-4000-8000-000000000102";
    let draft = "";
    let revision = 1;
    const response = (result: unknown) => ({ request_id: requestId, result, watermark: null });
    const transport = new FixtureTransport({
      queries: {
        ListWorkflows: response({ items: [] }),
        ListRuns: response({ items: [] }),
        SearchRoles: response({ items: [] }),
        GetWorkflowDraft: () =>
          response({
            project_id: project,
            draft_id: draft,
            revision,
            text: JSON.stringify(source),
          }),
      },
      commands: {
        DraftWorkflowFromIntent: ({ aggregate_id, command_id }) => {
          draft = aggregate_id;
          return {
            receipt_id: requestId,
            command_id,
            aggregate_id,
            accepted_at: "2026-12-05T05:30:00Z",
            new_revision: 1,
            operation_id: null,
            state: "completed",
            event_cursor: { stream_id: project, sequence: 1 },
            result_ref: `workflow-draft:${draft}`,
          };
        },
        SaveWorkflowDraft: () => {
          throw Object.assign(new Error("Version modifiée"), {
            code: "RevisionConflict",
            retry_class: "after_refresh",
          });
        },
      },
    });
    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={project}
        onNavigateRuns={() => undefined}
      />,
    );
    await user.click(screen.getByRole("button", { name: "Classer des factures par date" }));
    await user.click(screen.getByRole("button", { name: "Créer le brouillon" }));
    const title = await screen.findByRole("textbox", { name: "Titre du workflow" });
    await user.clear(title);
    await user.type(title, "Mes factures locales");
    revision = 2;
    await user.click(screen.getByRole("button", { name: "Continuer vers la vérification" }));
    expect(await screen.findByText(/Le brouillon a changé depuis votre ouverture/)).toBeVisible();
    expect(transport.queries("GetWorkflowDraft")).toHaveLength(1);
    expect(screen.getByRole("button", { name: "Continuer vers la vérification" })).toBeDisabled();
    expect(transport.commands("SaveWorkflowDraft")[0]?.request.expected_revision).toBe(1);
    await user.click(screen.getByRole("button", { name: "Relire la version enregistrée" }));
    expect(await screen.findByRole("textbox", { name: "Titre du workflow" })).toHaveValue(
      "Factures",
    );
    await user.click(screen.getByText("Mes modifications avant le conflit"));
    expect(screen.getByText(/Mes factures locales/, { selector: "pre" })).toBeVisible();
    expect(transport.commands("SaveWorkflowDraft")).toHaveLength(1);
  });
});

it("ouvre la référence exacte depuis le journal sans perdre l’intention du brouillon", async () => {
  const project = "00000000-0000-4000-8000-000000000101";
  const version = "00000000-0000-4000-8000-000000000105";
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: ({ payload }) => ({
        request_id: version,
        watermark: null,
        result: {
          items:
            payload.visibility === "draft"
              ? []
              : [
                  {
                    workflow_id: "wf.intent.first-11111111",
                    workflow_version_id: version,
                    version: 1,
                    status: "published",
                    digest: `sha256:${"a".repeat(64)}`,
                  },
                  {
                    workflow_id: "wf.intent.second-22222222",
                    workflow_version_id: "other-version",
                    version: 1,
                    status: "published",
                    digest: `sha256:${"b".repeat(64)}`,
                  },
                ],
        },
      }),
    },
  });
  render(
    <NavigationTargetContext.Provider
      value={{ kind: "workflow", projectId: project, id: version, nonce: 1 }}
    >
      <WorkflowDraftsSection
        transport={transport}
        projectId={project}
        onNavigateRuns={vi.fn()}
        initialIntent="Ranger cette réponse"
        intentRequest={1}
        sourceRef="message-reference"
      />
    </NavigationTargetContext.Provider>,
  );
  const search = await screen.findByRole("searchbox", { name: "Rechercher une version publiée" });
  expect(search).toHaveValue("wf.intent.first-11111111");
  expect(screen.getByText("Référence 11111111")).toBeVisible();
  expect(screen.queryByText("Référence 22222222")).toBeNull();
  expect(screen.getByRole("textbox", { name: "Que voulez-vous automatiser ?" })).toHaveValue(
    "Ranger cette réponse",
  );
  expect(transport.commands("DraftWorkflowFromIntent")).toHaveLength(0);
  expect(screen.getByRole("button", { name: "Masquer le graphe" })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
});

it("préserve les sources d’entrée inconnues et demande un choix explicite pour les remplacer", async () => {
  const user = userEvent.setup();
  const changed = vi.fn();
  const future = { source: "future_projection", version: 4, parameters: { path: "/input/rows" } };
  render(
    <WorkflowInputFields
      action
      value={{ future, quantity: { source: "literal", value: 1 } }}
      onChange={changed}
      suggestions={[]}
    />,
  );
  expect(screen.queryByLabelText("Valeur de future")).toBeNull();
  expect(screen.getByLabelText("Source de future")).toHaveValue("future_projection");
  await user.selectOptions(screen.getByLabelText("Source de quantity"), "path");
  expect(changed).toHaveBeenLastCalledWith({
    future,
    quantity: { source: "path", path: "/input/" },
  });
  await user.selectOptions(screen.getByLabelText("Source de future"), "literal");
  expect(changed).toHaveBeenLastCalledWith({
    future: { source: "literal", value: "" },
    quantity: { source: "literal", value: 1 },
  });
});

it.each([
  ["unleash.workflow.v1.1", "unleash.workflow.v1.2"],
  ["unleash.workflow.v1.2", "unleash.workflow.v1.2"],
  ["unleash.workflow.future", "unleash.workflow.future"],
])(
  "ajoute une itération depuis %s sans abaisser la version du document",
  async (schema, expected) => {
    const user = userEvent.setup();
    const changed = vi.fn();
    render(
      <VisualWorkflowEditor
        source={JSON.stringify({ ...source, schema_version: schema })}
        onSourceChange={changed}
        transport={new FixtureTransport({})}
        projectId={null}
      />,
    );
    await user.click(screen.getByRole("button", { name: "Ajouter une étape" }));
    await user.click(screen.getByRole("button", { name: /^Pour chaque élément/ }));
    const updated = JSON.parse(String(changed.mock.calls[0]?.[0])) as Record<string, unknown>;
    expect(updated.schema_version).toBe(expected);
    expect(updated.version).toBe(source.version);
  },
);

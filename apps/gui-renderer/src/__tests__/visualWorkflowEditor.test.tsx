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
  nextWorkflowNodeId,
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

const provisionalStop = {
  id: "pending",
  kind: "fail",
  code: "REVIEW_REQUIRED",
  message: "Définissez la suite de ce chemin.",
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

  it("insère avant un arrêt explicite dans une branche et préserve le motif et la garde", () => {
    const path = "/body/steps/1/cases/0/then";
    const added = appendWorkflowNode(source, path, {
      id: "extra",
      kind: "action",
      operation: { id: "read", version: 4 },
    });
    expect(workflowNodeAt(added, path)).toMatchObject({
      kind: "sequence",
      steps: [{ id: "extra" }, { id: "ok", kind: "fail", code: "OK", message: "Données reçues" }],
    });
    expect(workflowNodeAt(added, "/body/steps/1")).toMatchObject({
      cases: [{ when: { path: "/results/read/outputs" } }],
    });
    expect(removeWorkflowNode(source, path)).toEqual(source);
  });

  it.each([
    {
      label: "une branche conditionnelle",
      path: "/body/cases/0/then",
      body: {
        kind: "choice",
        cases: [{ when: { op: "exists", path: "/input/ready" }, then: provisionalStop }],
        otherwise: { id: "otherwise", kind: "fail", code: "STOP" },
      },
    },
    {
      label: "une branche parallèle",
      path: "/body/branches/0",
      body: {
        kind: "parallel",
        branches: [provisionalStop, { id: "other", kind: "action" }],
        join: "all",
      },
    },
    {
      label: "la boucle de répétition",
      path: "/body/body",
      body: { kind: "repeat", body: provisionalStop },
    },
    {
      label: "chaque élément",
      path: "/body/body",
      body: { kind: "for_each", body: provisionalStop },
    },
    {
      label: "la fin d’un lot",
      path: "/body/after_batch",
      body: {
        kind: "for_each",
        body: { id: "item", kind: "action" },
        after_batch: provisionalStop,
      },
    },
  ])(
    "définit $label à la place de l’arrêt provisoire et garde le chemin atteignable",
    ({ path, body }) => {
      const draft = { ...source, body: { ...body, id: "split" } };
      const added = appendWorkflowNode(draft, path, {
        id: "extra",
        kind: "action",
        operation: { id: "read", version: 4 },
      });
      expect(workflowNodeAt(added, path)).toEqual({
        id: "pending",
        kind: "action",
        operation: { id: "read", version: 4 },
      });
      const graph = buildWorkflowGraph(added);
      expect(graph?.nodes.find((node) => node.id === path)).toMatchObject({ kind: "action" });
      expect(graph?.edges.some(({ to }) => to === path)).toBe(true);
      if (body.kind === "parallel") {
        expect(workflowNodeAt(added, "/body")).toMatchObject({
          branches: [{ id: "pending" }, { id: "other" }],
        });
        expect(workflowNodeAt(added, "/body/branches/2")).toBeNull();
      }
    },
  );

  it("insère après une action dans sa branche parallèle sans créer une autre branche", () => {
    const draft = {
      ...source,
      body: {
        id: "split",
        kind: "parallel",
        branches: [
          { id: "primary", kind: "action" },
          { id: "other", kind: "action" },
        ],
        join: "all",
      },
    };
    const added = appendWorkflowNode(draft, "/body/branches/0", { id: "extra", kind: "action" });
    expect(workflowNodeAt(added, "/body/branches/0")).toMatchObject({
      kind: "sequence",
      steps: [{ id: "primary" }, { id: "extra" }],
    });
    expect(workflowNodeAt(added, "/body/branches/1")).toEqual(draft.body.branches[1]);
    expect(workflowNodeAt(added, "/body/branches/2")).toBeNull();
  });

  it("réserve le préfixe d’une condition imbriquée même si sa feuille a gardé son identifiant", () => {
    const draft = {
      ...source,
      body: {
        id: "step.1",
        kind: "choice",
        cases: [
          {
            when: { op: "exists", path: "/input/ready" },
            then: {
              id: "step.1.then",
              kind: "choice",
              cases: [
                {
                  when: { op: "exists", path: "/input/item" },
                  then: { ...provisionalStop, id: "step.2.then" },
                },
              ],
              otherwise: { ...provisionalStop, id: "step.2.otherwise" },
            },
          },
        ],
        otherwise: { ...provisionalStop, id: "step.1.otherwise" },
      },
    };
    expect(nextWorkflowNodeId(draft)).toBe("step.3");
  });

  it("rend une nouvelle étape visible si une ancienne séquence contient déjà un arrêt explicite", () => {
    const draft = {
      ...source,
      body: {
        id: "sequence",
        kind: "sequence",
        steps: [
          { id: "finish", kind: "fail", code: "STOP", message: "Fin" },
          { id: "imported", kind: "action" },
        ],
      },
    };
    const appended = appendWorkflowNode(draft, null, { id: "added", kind: "action" });
    expect(workflowNodeAt(appended, "/body/steps/0")).toMatchObject({ id: "added" });
    expect(workflowNodeAt(appended, "/body/steps/1")).toEqual(draft.body.steps[0]);
    expect(workflowNodeAt(appended, "/body/steps/2")).toEqual(draft.body.steps[1]);
    expect(
      buildWorkflowGraph(appended)?.nodes.find((entry) => entry.technical?.id === "added"),
    ).toBeDefined();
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

  it("définit le chemin provisoire depuis le graphe et configure l’action au même emplacement", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({});
    const changed = vi.fn<(text: string) => void>();
    function Editor() {
      const [text, setText] = useState(JSON.stringify(source));
      return (
        <VisualWorkflowEditor
          source={text}
          onSourceChange={(next) => {
            changed(next);
            setText(next);
          }}
          projectId={null}
          transport={transport}
        />
      );
    }
    render(<Editor />);
    await user.click(screen.getByRole("button", { name: /Read · Action/ }));
    await user.click(screen.getByRole("button", { name: "Insérer une étape après" }));
    await user.click(screen.getByRole("button", { name: /^Condition Choisir/ }));
    await user.click(screen.getByRole("button", { name: /^Step 1 then · Arrêt déclaré/ }));
    const define = screen.getByRole("button", { name: "Définir cette étape" });
    await user.click(define);
    expect(screen.getByRole("region", { name: "Choisir une étape" })).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(define).toHaveFocus();
    await user.keyboard("{Enter}");
    await user.click(screen.getByRole("button", { name: /^Action Utiliser/ }));
    expect(screen.getByRole("button", { name: /^Step 1 then · Action/ })).toBeVisible();
    const inspector = within(screen.getByRole("dialog", { name: "Configurer l’étape" }));
    expect(inspector.getByRole("combobox", { name: "Opération de l’action" })).toBeVisible();
    const document: unknown = JSON.parse(changed.mock.lastCall?.[0] ?? "{}");
    expect(workflowNodeAt(document, "/body/steps/1/cases/0/then")).toMatchObject({
      kind: "action",
    });
    expect(workflowNodeAt(document, "/body/steps/1/otherwise")).toMatchObject({ kind: "fail" });
  });

  it("lit la politique du rôle et les entrées/sorties de sa compétence exacte sur demande", async () => {
    const user = userEvent.setup();
    const project = "00000000-0000-4000-8000-000000000101";
    const roleVersion = "00000000-0000-4000-8000-000000000201";
    const skillVersion = "00000000-0000-4000-8000-000000000202";
    const versionDigest = `sha256:${"a".repeat(64)}`;
    const response = (result: unknown) => ({
      request_id: "registry-view",
      result,
      watermark: null,
    });
    async function bundle(
      kind: "role" | "skill",
      versionId: string,
      exactKey: string,
      exportId: string,
      document: Record<string, unknown>,
      artifactProject: string | null,
    ) {
      const text = JSON.stringify({
        schema_version: 1,
        export_id: exportId,
        kind: "bundle_export",
        secrets_redacted: true,
        target_ref: { kind: `${kind}_version`, id: versionId, digest: versionDigest },
        artifact: {
          kind,
          registry_version_id: exactKey,
          content_hash: versionDigest,
          document,
        },
      });
      const digest = new Uint8Array(
        await globalThis.crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)),
      );
      const hash = `sha256:${Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
      return {
        id: exportId,
        ref: `export:${exportId}:${hash}`,
        data: {
          project_id: artifactProject,
          artifact_ref: {
            kind: "artifact_export",
            export_id: exportId,
            digest: hash,
            media_type: "application/json",
            size_bytes: text.length,
          },
          offset_bytes: 0,
          data_base64: btoa(text),
          next_offset_bytes: null,
        },
      };
    }
    const [roleBundle, skillBundle] = await Promise.all([
      bundle(
        "role",
        roleVersion,
        `role:project:${project}:role.reader@2`,
        "00000000-0000-4000-8000-000000000211",
        {
          schema_version: "unleash.role.v1",
          id: "role.reader",
          version: 2,
          entry_skill: {
            id: "skill.invoice",
            version: 4,
            scope: { kind: "global", owner_id: null },
          },
        },
        project,
      ),
      bundle(
        "skill",
        skillVersion,
        "skill:global:global:skill.invoice@4",
        "00000000-0000-4000-8000-000000000212",
        {
          schema_version: "unleash.skill.v2",
          skill_id: "skill.invoice",
          version: 4,
          input_schema: {
            properties: { invoice_date: { type: "string" } },
            required: ["invoice_date"],
          },
          output_schema: { properties: { sorted_invoices: { type: "array" } } },
        },
        null,
      ),
    ]);
    const transport = new FixtureTransport({
      queries: {
        SearchRoles: response({ items: [{ id: "role.reader", version: 2, status: "published" }] }),
        GetRoleVersion: ({ payload }) => {
          expect(payload).toEqual({ role_id: "role.reader", version: 2 });
          return response({
            id: "role.reader",
            version: 2,
            version_id: roleVersion,
            entry_kind: "role",
            namespace: project,
            scope_kind: "project",
            status: "published",
            content_hash: versionDigest,
            model_policy: {
              policy_ref: { id: "model.local.review", version: 3 },
              required_capabilities: [],
              fallback_allowed: false,
            },
          });
        },
        SearchSkills: ({ payload }) => {
          expect(payload).toMatchObject({ query: "skill.invoice", scope_kind: "global" });
          return response({
            items: [
              { id: "skill.invoice", version: 4, namespace: project, version_id: roleVersion },
              { id: "skill.invoice", version: 4, namespace: "global", version_id: skillVersion },
            ],
          });
        },
        GetSkillVersion: ({ payload }) => {
          expect(payload).toEqual({ registry_version_id: skillVersion });
          return response({
            id: "skill.invoice",
            version: 4,
            version_id: skillVersion,
            entry_kind: "skill",
            namespace: "global",
            scope_kind: "global",
            status: "published",
            content_hash: versionDigest,
          });
        },
        ReadArtifact: ({ payload }) => {
          if (payload.artifact_ref === roleBundle.ref) return response(roleBundle.data);
          expect(payload.artifact_ref).toBe(skillBundle.ref);
          return response(skillBundle.data);
        },
      },
      commands: {
        ExportBundle: ({ command_id, payload }) => {
          const target = payload.target_ref as Record<string, unknown>;
          const isRole = target.kind === "role_version";
          expect(target).toMatchObject({
            id: isRole ? roleVersion : skillVersion,
            digest: versionDigest,
          });
          const exported = isRole ? roleBundle : skillBundle;
          return {
            receipt_id: exported.id,
            command_id,
            aggregate_id: exported.id,
            new_revision: 1,
            state: "completed",
            result_ref: exported.ref,
            event_cursor: { stream_id: project, sequence: 1 },
            accepted_at: "2026-12-05T05:00:00Z",
            operation_id: null,
          };
        },
      },
    });
    const changed = vi.fn();
    render(
      <VisualWorkflowEditor
        source={JSON.stringify({
          ...source,
          body: {
            id: "review",
            kind: "task",
            binding: "reader",
            task_type: "execute_skill",
            inputs: {},
          },
        })}
        onSourceChange={changed}
        projectId={project}
        transport={transport}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Review ·/ }));
    expect(await screen.findByText(/model\.local\.review · version 3/)).toBeVisible();
    expect(transport.commands("ExportBundle")).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Voir la compétence du rôle" }));
    expect(await screen.findByText(/skill\.invoice · version 4/)).toBeVisible();
    await user.click(await screen.findByRole("button", { name: "Voir les entrées et sorties" }));
    expect(await screen.findByText("invoice_date")).toBeVisible();
    expect(screen.getByText("sorted_invoices")).toBeVisible();
    expect(transport.commands("ExportBundle")).toHaveLength(2);
    expect(changed).not.toHaveBeenCalled();
  });

  it("propose les actions du daemon quand le brouillon ne contient aucune action", async () => {
    const user = userEvent.setup();
    const project = "00000000-0000-4000-8000-000000000101";
    const receipt = "00000000-0000-4000-8000-000000000102";
    const response = (result: unknown) => ({ request_id: receipt, result, watermark: null });
    let draft = "";
    const transport = new FixtureTransport({
      queries: {
        ListWorkflows: ({ payload }) =>
          response(
            payload.visibility === "draft"
              ? {
                  items: [],
                  action_catalogue: [
                    {
                      operation_id: "demo.data.observe",
                      operation_version: 2,
                      execution_support: "qualified_local_replay",
                    },
                    {
                      operation_id: "demo.data.render",
                      operation_version: 1,
                      execution_support: "unavailable",
                      unavailable_reason: "Aucun producteur de rendu local disponible.",
                    },
                  ],
                }
              : { items: [] },
          ),
        ListRuns: response({ items: [] }),
        SearchRoles: response({ items: [] }),
        GetWorkflowDraft: () =>
          response({
            project_id: project,
            draft_id: draft,
            revision: 1,
            text: JSON.stringify({
              ...source,
              body: { id: "finish", kind: "fail", code: "STOP", message: "Fin déclarée" },
            }),
          }),
      },
      commands: {
        DraftWorkflowFromIntent: ({ aggregate_id, command_id }) => {
          draft = aggregate_id;
          return {
            receipt_id: receipt,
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
      },
    });
    render(
      <WorkflowDraftsSection transport={transport} projectId={project} onNavigateRuns={vi.fn()} />,
    );
    await user.click(screen.getByRole("button", { name: "Classer des factures par date" }));
    await user.click(screen.getByRole("button", { name: "Créer le brouillon" }));
    await user.click(await screen.findByRole("button", { name: "Ajouter une étape" }));
    await user.click(screen.getByRole("button", { name: /^Action Utiliser/ }));
    await user.click(screen.getByRole("button", { name: /^Step 1 · Action/ }));
    const inspector = within(screen.getByRole("dialog", { name: "Configurer l’étape" }));
    await user.click(inspector.getByRole("button", { name: /^Afficher les choix/ }));
    const unavailable = await screen.findByRole("option", { name: "Demo data render" });
    expect(within(unavailable).getByText(/Exécution indisponible/)).toBeVisible();
    await user.click(unavailable);
    expect(inspector.getByText("Aucun producteur de rendu local disponible.")).toBeVisible();
    await user.click(inspector.getByRole("button", { name: /^Afficher les choix/ }));
    const available = screen.getByRole("option", { name: "Demo data observe" });
    expect(within(available).getByText(/Exécution locale qualifiée/)).toBeVisible();
    await user.click(available);
    expect(inspector.getByRole("spinbutton", { name: "Version de l’opération" })).toHaveValue(2);
    expect(inspector.getByRole("textbox", { name: "Contrat de l’action" })).toHaveValue("");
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

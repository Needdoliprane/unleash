// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { PublishedWorkflowGraph } from "../components/workflows/PublishedWorkflowGraph";
import { WorkflowGraph } from "../components/workflows/WorkflowGraph";
import {
  buildWorkflowGraph,
  buildRunObservationGraph,
  overlayRunObservations,
} from "../components/workflows/workflowGraphModel";
import type { CommandReceipt, QueryResponse } from "../ipc/types";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { WorkflowsSpace } from "../spaces/WorkflowsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const projectId = "00000000-0000-4000-8000-000000000101";
const reportId = "00000000-0000-4000-8000-000000000102";
const draftId = "00000000-0000-4000-8000-000000000103";
const digest = `sha256:${"a".repeat(64)}`;
const draftDigest = `sha256:${"b".repeat(64)}`;
const projection = {
  schema_version: "unleash.workflow.v1.2",
  workflow_id: "wf.receipts",
  version: 1,
  name: "Factures",
  body: {
    id: "route",
    kind: "sequence",
    steps: [
      {
        id: "read",
        kind: "action",
        inputs: { source: "factures.csv" },
        operation: { id: "read_csv", version: 1 },
      },
      {
        id: "classify",
        kind: "choice",
        cases: [
          {
            when: { op: "exists", path: "/results/read/date" },
            then: {
              id: "dates",
              kind: "for_each",
              items_path: "/results/read/rows",
              body: { id: "date", kind: "task", task_type: "execute_skill" },
            },
          },
        ],
        otherwise: { id: "undated", kind: "fail", message: "Trier sans date" },
      },
      { id: "output", kind: "action", operation: { id: "write_report", version: 1 } },
    ],
  },
};

function response(result: unknown): QueryResponse {
  return { request_id: reportId, watermark: null, result };
}

const versionId = "00000000-0000-4000-8000-000000000104";
const exportId = "00000000-0000-4000-8000-000000000105";
const exportQueries = {
  GetWorkflowVersion: response({
    workflow_version_id: versionId,
    publication_project_id: projectId,
    content_hash: digest,
    visibility: "published",
  }),
};
const firstBlockSize = 256 * 1024;
const exportBytes = new TextEncoder().encode(
  JSON.stringify({
    schema_version: 1,
    kind: "bundle_export",
    export_id: exportId,
    target_ref: { kind: "workflow_version", id: versionId, digest },
    secrets_redacted: true,
    bundle_content: " ".repeat(firstBlockSize),
    artifact: {
      kind: "workflow_version",
      workflow_version_id: versionId,
      content_hash: digest,
      document: projection,
    },
  }),
);
const exportDigest = "sha256:2ba0273da2c177b1624542c5a1caf8686f6b8fc70f89e331d3acdcf059e6e891";
const exportRef = `export:${exportId}:${exportDigest}`;

function exportReceipt(commandId: string): CommandReceipt {
  return {
    receipt_id: reportId,
    command_id: commandId,
    aggregate_id: exportId,
    accepted_at: "2026-12-04T12:00:00Z",
    new_revision: 1,
    operation_id: null,
    state: "completed",
    event_cursor: { stream_id: projectId, sequence: 10 },
    result_ref: exportRef,
  };
}

function exportBlock(offset: number, scopeProject = projectId) {
  const end = offset === 0 ? firstBlockSize : exportBytes.length;
  return response({
    project_id: scopeProject,
    artifact_ref: {
      kind: "artifact_export",
      export_id: exportId,
      digest: exportDigest,
      size_bytes: exportBytes.length,
      media_type: "application/json",
    },
    offset_bytes: offset,
    data_base64: btoa(
      Array.from(exportBytes.subarray(offset, end), (byte) => String.fromCharCode(byte)).join(""),
    ),
    next_offset_bytes: end !== exportBytes.length ? end : null,
  });
}

describe("T-F014-004 — graphe de workflow et inspecteur", () => {
  it("traduit ended sur la carte de traitement et dans son inspecteur", async () => {
    const graph = buildRunObservationGraph({
      state: "running",
      replay_workers: [{ replay_worker_id: "worker-1", state: "ended" }],
    });
    render(<WorkflowGraph graph={graph} title="Run observé" />);
    const worker = screen.getByRole("button", { name: /^Traitement 1 ·/ });
    expect(worker).toHaveAttribute("data-state", "ended");
    expect(within(worker).getByText("Terminé")).toBeVisible();
    await userEvent.setup().click(worker);
    expect(
      within(screen.getByTestId("workflow-graph-inspector")).getByText("Terminé"),
    ).toBeVisible();
    expect(screen.queryByText("Ended", { exact: true })).not.toBeInTheDocument();
  });

  it("peint un support couvrant le texte mesuré des liaisons", () => {
    const previous = Object.getOwnPropertyDescriptor(SVGElement.prototype, "getBBox");
    Object.defineProperty(SVGElement.prototype, "getBBox", {
      configurable: true,
      value: () => ({ x: 10, y: 20, width: 40, height: 12 }),
    });
    try {
      const graph = buildWorkflowGraph({ body: { id: "one", kind: "action" } });
      if (!graph) throw new Error("Graphe attendu");
      const { container } = render(<WorkflowGraph graph={graph} title="Libellés" />);
      const backgrounds = container.querySelectorAll(".workflow-graph-link-label-background");
      expect(backgrounds).toHaveLength(2);
      expect(backgrounds[0]).toHaveAttribute("x", "7");
      expect(backgrounds[0]).toHaveAttribute("y", "17");
      expect(backgrounds[0]).toHaveAttribute("width", "46");
      expect(backgrounds[0]).toHaveAttribute("height", "18");
    } finally {
      if (previous) Object.defineProperty(SVGElement.prototype, "getBBox", previous);
      else Reflect.deleteProperty(SVGElement.prototype, "getBBox");
    }
  });

  it.each([16, 18, 32])(
    "garde les libellés lisibles selon la taille de texte réelle %s",
    async (size) => {
      const bounds = document.createElement("span").getBoundingClientRect();
      const spy = vi
        .spyOn(HTMLElement.prototype, "getBoundingClientRect")
        .mockImplementation(function (this: HTMLElement) {
          return this.classList.contains("workflow-graph-text-meter")
            ? new DOMRect(0, 0, size, size)
            : bounds;
        });
      try {
        const graph = buildWorkflowGraph({ body: { id: "one", kind: "action" } });
        if (!graph) throw new Error("Graphe attendu");
        const { container } = render(<WorkflowGraph graph={graph} title="Libellés" />);
        const user = userEvent.setup();
        await user.click(screen.getByRole("button", { name: "Réduire le graphe" }));
        const label = container.querySelector(".workflow-graph-link-label");
        expect(label).not.toBeNull();
        if (size >= 18) expect(label).toBeVisible();
        else {
          expect(label).not.toBeVisible();
          expect(screen.getByText(/libellés des liaisons.*survol/i)).toBeVisible();
          const edge = screen.getByRole("button", { name: "Entrées du workflow → One · Début" });
          edge.focus();
          expect(await screen.findByRole("tooltip")).toHaveTextContent("Début");
          await user.keyboard("{Enter}");
          expect(
            within(screen.getByTestId("workflow-graph-inspector")).getByRole("heading", {
              name: "Début",
            }),
          ).toBeVisible();
        }
      } finally {
        spy.mockRestore();
      }
    },
  );

  it("accepte une définition absente ou en cours de rédaction", () => {
    expect(buildWorkflowGraph(null)).toBeNull();
    expect(buildWorkflowGraph({ name: "Factures" })).toBeNull();
    expect(buildWorkflowGraph({ body: { kind: "choice", cases: [null] } })).not.toBeNull();
  });

  it("F-03 relie un arrêt au résultat sans dessiner une suite impossible", () => {
    const graph = buildWorkflowGraph({
      body: {
        id: "route",
        kind: "sequence",
        steps: [
          { id: "stop", kind: "fail", message: "Fichier absent" },
          { id: "send", kind: "action" },
        ],
      },
    });
    expect(graph?.nodes.map((node) => node.id)).not.toContain("/body/steps/1");
    expect(graph?.edges).toContainEqual({
      from: "/body/steps/0",
      to: "output",
      label: "Arrêt déclaré",
    });
  });

  it.each([
    { id: "one", kind: "action" },
    { id: "stop", kind: "fail" },
    { id: "decision", kind: "task", task_type: "leader_decision" },
    {
      id: "route",
      kind: "choice",
      cases: [{ when: { op: "literal", value: true }, then: { id: "yes", kind: "action" } }],
      otherwise: { id: "no", kind: "fail" },
    },
    {
      id: "batch",
      kind: "for_each",
      body: { id: "item", kind: "action" },
      after_batch: { id: "review", kind: "task", task_type: "leader_decision" },
    },
    {
      id: "all",
      kind: "parallel",
      branches: [
        { id: "a", kind: "action" },
        { id: "b", kind: "fail" },
      ],
    },
  ])("F-03 garantit la connexité du parcours $kind", (body) => {
    const graph = buildWorkflowGraph({ body });
    expect(graph).not.toBeNull();
    if (!graph) throw new Error("Graphe attendu");
    const reached = new Set(["input"]);
    for (let pass = 0; pass < graph.nodes.length; pass += 1) {
      for (const edge of graph.edges) if (reached.has(edge.from)) reached.add(edge.to);
    }
    expect(graph.nodes.every((node) => reached.has(node.id))).toBe(true);
    expect(graph.edges.some((edge) => edge.to === "output")).toBe(true);
    expect(
      graph.edges.every(
        (edge) =>
          graph.nodes.some((node) => node.id === edge.from) &&
          graph.nodes.some((node) => node.id === edge.to),
      ),
    ).toBe(true);
  });

  it("superpose les observations exactes sur les étapes sans attribuer un état aux autres", () => {
    const definition = {
      body: {
        kind: "sequence",
        id: "root",
        steps: [
          { id: "approve", kind: "task", task_type: "leader_decision" },
          { id: "send", kind: "action" },
        ],
      },
    };
    const graph = buildWorkflowGraph(definition);
    if (!graph) throw new Error("Graphe attendu");
    const overlaid = overlayRunObservations(graph, {
      state: "running",
      steps: [
        {
          step_id: "s1",
          definition_node_id: "approve",
          state: "awaiting_approval",
          step_attempt: 2,
        },
      ],
      replay_workers: [
        { replay_worker_id: "w1", step_id: "s1", state: "checkpointed", attempt_ordinal: 3 },
      ],
      replay_actions: [
        { action_id: "a1", step_id: "s1", state: "outcome_unknown", action_type: "check" },
      ],
    });
    expect(overlaid.nodes.find((node) => node.id === "/body/steps/0")).toMatchObject({
      state: "awaiting_approval",
      observation: { attempts: 2, workers: 1, actions: 1 },
    });
    expect(overlaid.nodes.find((node) => node.id === "/body/steps/1")?.state).toBeUndefined();
    expect(overlaid.nodes.find((node) => node.id === "input")?.state).toBe("running");
    expect(overlaid.edges).toEqual(graph.edges);
  });

  it("M37 rattache chaque action identifiée à sa feuille, une seule fois", () => {
    const graph = buildWorkflowGraph({
      body: { id: "root", kind: "sequence", steps: [{ id: "row", kind: "action" }] },
    });
    if (!graph) throw new Error("Graphe attendu");
    const observed = overlayRunObservations(graph, {
      state: "succeeded",
      steps: [{ step_id: "s", definition_node_id: "root", state: "succeeded" }],
      replay_workers: [{ replay_worker_id: "w", step_id: "s", state: "ended" }],
      replay_actions: ["one", "two"].map((action_id) => ({
        action_id,
        step_id: "s",
        replay_worker_id: "w",
        definition_node_id: "row",
        state: "observed_success",
      })),
    });
    const root = observed.nodes.find((node) => node.id === "/body");
    const leaf = observed.nodes.find((node) => node.id === "/body/steps/0");
    expect(root?.observation).toMatchObject({ instances: 1, workers: 1, actions: 0 });
    expect(leaf?.observation).toMatchObject({ instances: 0, workers: 1, actions: 2 });
    expect(leaf?.state).toBe("observed_success");
  });

  it("raccorde une action réelle à son identifiant AST sans analyser une clé fournisseur", () => {
    const graph = buildWorkflowGraph({ body: { id: "observe", kind: "action" } });
    if (!graph) throw new Error("Graphe attendu");
    const observed = overlayRunObservations(graph, {
      state: "running",
      steps: [],
      replay_workers: [{ replay_worker_id: "worker", step_id: "root-step", attempt_ordinal: 3 }],
      replay_actions: [
        {
          action_id: "action",
          definition_node_id: "observe",
          step_id: "root-step",
          replay_worker_id: "worker",
          state: "outcome_unknown",
        },
      ],
    });
    expect(observed.nodes.find((node) => node.id === "/body")).toMatchObject({
      state: "outcome_unknown",
      observation: { instances: 0, workers: 1, actions: 1 },
    });
    expect(
      observed.nodes.find((node) => node.id === "/body")?.observation?.attempts,
    ).toBeUndefined();
  });

  it("offre ajustement, navigation spatiale et sélection contrôlée depuis le canevas", async () => {
    const user = userEvent.setup();
    const graph = buildWorkflowGraph({ body: { id: "send", kind: "action" } });
    if (!graph) throw new Error("Graphe attendu");
    render(<WorkflowGraph graph={graph} title="Flux simple" />);
    const source = screen.getByRole("button", { name: /Entrées du workflow · Entrée/ });
    const action = screen.getByRole("button", { name: /Send · Action/ });
    const reveal = vi.fn();
    Object.defineProperty(action, "scrollIntoView", { value: reveal });
    source.focus();
    await user.keyboard("{ArrowRight}");
    expect(action).toHaveFocus();
    expect(reveal).toHaveBeenCalledWith({ block: "nearest", inline: "nearest" });
    await user.click(screen.getByRole("button", { name: "Ajuster à la vue" }));
    expect(
      screen.getByRole("group", { name: "Surface du graphe, défilement horizontal et vertical" }),
    ).toHaveAttribute("tabindex", "0");
  });

  it.each(["long", "active", "sparse"])(
    "borne le cadrage %s sans rendre les étapes subpixel",
    async (kind) => {
      const user = userEvent.setup();
      const graph = buildWorkflowGraph({
        body: {
          id: "chain",
          kind: "sequence",
          steps: Array.from({ length: 200 }, (_, index) => ({
            id: `step_${String(index)}`,
            kind: "action",
          })),
        },
      });
      if (!graph) throw new Error("Graphe attendu");
      if (kind === "active")
        graph.nodes = graph.nodes.map((node) =>
          node.id === "/body/steps/100" ? { ...node, state: "running" } : node,
        );
      if (kind === "sparse")
        graph.nodes = graph.nodes.map((node) =>
          node.id === "/body/steps/180" ? { ...node, column: 2000, row: 400 } : node,
        );
      render(
        <WorkflowGraph
          graph={graph}
          title="Grand flux"
          selectedNodeId={kind === "sparse" ? "/body/steps/180" : null}
        />,
      );
      const canvas = screen.getByRole("group", {
        name: "Surface du graphe, défilement horizontal et vertical",
      });
      Object.defineProperty(canvas, "clientWidth", { value: 320 });
      Object.defineProperty(canvas, "clientHeight", { value: 180 });
      const reset = screen.getByRole("button", { name: "Réinitialiser la vue du graphe" });
      expect(reset).toHaveTextContent(/100\s*%/);
      await user.click(screen.getByRole("button", { name: "Ajuster à la vue" }));
      expect(reset).toHaveTextContent(/20\s*%/);
      expect(screen.getByRole("status")).toHaveTextContent("Vue partielle");
      expect(canvas.scrollLeft).toBeGreaterThanOrEqual(0);
      if (kind !== "long") expect(canvas.scrollLeft).toBeGreaterThan(3000);
      if (kind === "sparse") expect(canvas.scrollTop).toBeGreaterThan(1000);
    },
  );

  it("cadre un petit graphe et ses arêtes en entier sans signaler de vue partielle", async () => {
    const graph = buildWorkflowGraph({ body: { id: "one", kind: "action" } });
    if (!graph) throw new Error("Graphe attendu");
    render(<WorkflowGraph graph={graph} title="Petit flux" />);
    const canvas = screen.getByRole("group", {
      name: "Surface du graphe, défilement horizontal et vertical",
    });
    Object.defineProperty(canvas, "clientWidth", { value: 1200 });
    Object.defineProperty(canvas, "clientHeight", { value: 400 });
    await userEvent.setup().click(screen.getByRole("button", { name: "Ajuster à la vue" }));
    expect(
      screen.getByRole("button", { name: "Réinitialiser la vue du graphe" }),
    ).toHaveTextContent(/100\s*%/);
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    expect(canvas.querySelectorAll("[data-workflow-node]")).toHaveLength(3);
    expect(canvas.querySelectorAll(".workflow-graph-link-line")).toHaveLength(2);
  });

  it("relie exactement les branches et la boucle sans faire poursuivre un arrêt", () => {
    const graph = buildWorkflowGraph({
      body: {
        id: "route",
        kind: "choice",
        cases: [
          {
            when: { op: "exists", path: "/input/items" },
            then: {
              id: "batch",
              kind: "for_each",
              body: { id: "work", kind: "action" },
            },
          },
        ],
        otherwise: { id: "stop", kind: "fail" },
      },
    });
    expect(graph?.edges).toEqual([
      { from: "input", to: "/body", label: "Début" },
      { from: "/body", to: "/body/cases/0/then", label: "Condition 1" },
      { from: "/body/cases/0/then", to: "/body/cases/0/then/body", label: "Par élément" },
      {
        from: "/body/cases/0/then/body",
        to: "/body/cases/0/then",
        label: "Itération suivante",
        loop: true,
      },
      { from: "/body", to: "/body/otherwise", label: "Sinon" },
      { from: "/body/cases/0/then", to: "output", label: "Fin de parcours" },
      { from: "/body/otherwise", to: "output", label: "Arrêt déclaré" },
    ]);
  });

  it("ne contourne pas l’approbation après un lot dans la liaison de répétition", () => {
    const graph = buildWorkflowGraph({
      body: {
        id: "batch",
        kind: "for_each",
        body: { id: "work", kind: "action" },
        after_batch: { id: "approve", kind: "task", task_type: "leader_decision" },
      },
    });
    expect(graph?.edges).toContainEqual({
      from: "/body/body",
      to: "/body/after_batch",
      label: "Après le lot",
    });
    expect(graph?.edges).toContainEqual({
      from: "/body/after_batch",
      to: "/body",
      label: "Lot suivant",
      loop: true,
    });
    expect(graph?.edges.some((edge) => edge.from === "/body/body" && edge.to === "/body")).toBe(
      false,
    );
  });

  it("représente une boucle vide par sa sortie, et un arrêt durable sans inventer d’instance", () => {
    const graph = buildWorkflowGraph({ body: { id: "stop", kind: "fail" } });
    if (!graph) throw new Error("Graphe attendu");
    const observed = overlayRunObservations(graph, {
      state: "failed",
      steps: [],
      terminal_observation: {
        definition_node_id: "stop",
        state: "failed",
        code: "SOURCE_MISSING",
        message: "Fichier absent",
      },
    });
    expect(observed.nodes.find((node) => node.id === "/body")).toMatchObject({
      state: "failed",
      technical: { terminal_observation: { code: "SOURCE_MISSING" } },
    });
    expect(observed.nodes.find((node) => node.id === "/body")?.observation).toBeUndefined();
  });

  it("présente les séquences, choix et itérations avec leurs entrées et liaisons", async () => {
    const user = userEvent.setup();
    const graph = buildWorkflowGraph(projection);
    expect(graph).not.toBeNull();
    if (graph === null) throw new Error("Graphe attendu");
    render(<WorkflowGraph graph={graph} title="Flux des factures" />);
    const action = screen.getByRole("button", { name: /Read · Action/ });
    action.focus();
    await user.keyboard("{Enter}");
    const inspector = screen.getByTestId("workflow-graph-inspector");
    expect(within(inspector).getByText("Entrées déclarées", { exact: true })).toBeVisible();
    expect(within(inspector).getByText("factures.csv")).toBeVisible();
    await user.keyboard("{Escape}");
    expect(screen.queryByTestId("workflow-graph-inspector")).not.toBeInTheDocument();
    expect(action).toHaveFocus();
    expect(screen.getByRole("button", { name: /Classify.*Undated/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Dates · Boucle/ })).toBeInTheDocument();
  });

  it("représente une version publiée à partir de la révision exacte validée", async () => {
    const transport = new FixtureTransport({
      queries: {
        GetWorkflowVersion: response({
          workflow_version_id: "wf.receipts@1",
          publication_project_id: projectId,
          content_hash: digest,
          validation_report_id: reportId,
        }),
        GetWorkflowValidation: response({
          project_id: projectId,
          validation_report_id: reportId,
          draft_id: draftId,
          draft_revision: 3,
          draft_digest: draftDigest,
          normalized_digest: digest,
          status: "valid",
        }),
        GetWorkflowDraft: response({
          project_id: projectId,
          draft_id: draftId,
          revision: 3,
          text_hash: draftDigest,
          text: JSON.stringify(projection),
        }),
      },
    });
    const view = render(
      <PublishedWorkflowGraph
        transport={transport}
        projectId={projectId}
        versionId="wf.receipts@1"
        digest={digest}
        runSnapshot={{
          state: "running",
          steps: [
            {
              step_id: "step-date",
              definition_node_id: "dates",
              state: "waiting_evidence",
              step_attempt: 1,
            },
          ],
        }}
      />,
    );
    expect(await screen.findByRole("button", { name: /Dates · Boucle/ })).toBeVisible();

    expect(
      screen.getAllByRole("group", {
        name: "Surface du graphe, défilement horizontal et vertical",
      }),
    ).toHaveLength(1);
    expect(
      screen.getByRole("button", { name: /Dates · Boucle · Preuve attendue/ }),
    ).toHaveAttribute("data-state", "waiting_evidence");
    expect(screen.getByRole("button", { name: /Read · Action$/ })).not.toHaveAttribute(
      "data-state",
    );
    const withoutDraft = new FixtureTransport({
      queries: {
        GetWorkflowVersion: response({
          workflow_version_id: "wf.receipts@1",
          publication_project_id: projectId,
          content_hash: digest,
          validation_report_id: reportId,
        }),
        GetWorkflowValidation: response({
          project_id: projectId,
          validation_report_id: reportId,
          draft_id: draftId,
          draft_revision: 3,
          draft_digest: draftDigest,
          normalized_digest: digest,
          status: "valid",
        }),
        GetWorkflowDraft: response({
          project_id: projectId,
          draft_id: draftId,
          revision: 4,
          text_hash: digest,
          text: JSON.stringify(projection),
        }),
      },
    });
    view.rerender(
      <PublishedWorkflowGraph
        transport={withoutDraft}
        projectId={projectId}
        versionId="wf.receipts@1"
        digest={digest}
      />,
    );
    expect(await screen.findByText(/révision validée.*indisponible/i)).toBeVisible();
    expect(screen.queryByRole("button", { name: /Dates · Boucle/ })).not.toBeInTheDocument();
  });

  it("affiche l’export expurgé par blocs après un geste explicite", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ...exportQueries,
        ListWorkflows: response({
          items: [
            {
              workflow_version_id: versionId,
              workflow_id: projection.workflow_id,
              version: 1,
              status: "published",
              digest,
            },
          ],
        }),
        ListRuns: response({ items: [] }),
        ReadArtifact: ({ payload }) => {
          expect(payload.artifact_ref).toBe(exportRef);
          return exportBlock(Number(payload.offset_bytes));
        },
      },
      commands: {
        ExportBundle: ({ command_id }) => exportReceipt(command_id),
      },
    });
    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={projectId}
        onNavigateRuns={() => undefined}
      />,
    );
    await user.click(await screen.findByRole("button", { name: "Voir le graphe" }));
    const exportButton = await screen.findByRole("button", {
      name: "Créer un export local et afficher les étapes",
    });
    expect(transport.commands("ExportBundle")).toHaveLength(0);
    expect(transport.queries("ReadArtifact")).toHaveLength(0);
    await user.click(exportButton);
    expect(await screen.findByRole("button", { name: /Dates · Boucle/ })).toBeVisible();
    expect(screen.getByText(/issu de l’export expurgé/i)).toBeVisible();
    expect(transport.commands("ExportBundle")).toHaveLength(1);
    expect(transport.commands("ExportBundle")[0]?.request).toMatchObject({
      project_id: projectId,
      expected_revision: 0,
      payload: {
        target_ref: { kind: "workflow_version", id: versionId, digest },
        format: "json",
        include_dependencies: false,
      },
    });
    expect(
      transport.queries("ReadArtifact").map((call) => call.request.payload.offset_bytes),
    ).toEqual([0, firstBlockSize]);
    await user.click(screen.getByRole("button", { name: "Masquer le graphe" }));
    expect(screen.queryByRole("button", { name: /Dates · Boucle/ })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Voir le graphe" }));
    expect(screen.getByRole("button", { name: /Dates · Boucle/ })).toBeVisible();
    expect(transport.commands("ExportBundle")).toHaveLength(1);
    expect(transport.queries("ReadArtifact")).toHaveLength(2);
  });

  it("affiche le refus d’export et ne tente aucune lecture d’artefact", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: exportQueries,
      commands: {
        ExportBundle: () => {
          throw Object.assign(new Error("Version inaccessible."), {
            code: "ScopeDenied",
            retry_class: "never",
          });
        },
      },
    });
    render(
      <PublishedWorkflowGraph transport={transport} projectId={projectId} versionId={versionId} />,
    );
    await user.click(
      await screen.findByRole("button", { name: "Créer un export local et afficher les étapes" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent("Version inaccessible.");
    expect(transport.commands("ExportBundle")).toHaveLength(1);
    expect(transport.queries("ReadArtifact")).toHaveLength(0);
  });

  it("écarte un bloc hors projet et relit le même reçu sans créer un autre export", async () => {
    const user = userEvent.setup();
    let activeScope = reportId;
    const transport = new FixtureTransport({
      queries: {
        ...exportQueries,
        ReadArtifact: ({ payload }) => exportBlock(Number(payload.offset_bytes), activeScope),
      },
      commands: { ExportBundle: ({ command_id }) => exportReceipt(command_id) },
    });
    render(
      <PublishedWorkflowGraph transport={transport} projectId={projectId} versionId={versionId} />,
    );
    await user.click(
      await screen.findByRole("button", { name: "Créer un export local et afficher les étapes" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "L’artefact relu ne correspond pas au reçu d’export.",
    );
    expect(screen.queryByRole("button", { name: /Dates · Boucle/ })).not.toBeInTheDocument();
    activeScope = projectId;
    await user.click(screen.getByRole("button", { name: "Relire l’export" }));
    expect(await screen.findByRole("button", { name: /Dates · Boucle/ })).toBeVisible();
    expect(transport.commands("ExportBundle")).toHaveLength(1);
    expect(
      transport.queries("ReadArtifact").map((call) => call.request.payload.artifact_ref),
    ).toEqual([exportRef, exportRef, exportRef]);
  });

  it("réconcilie l’export au moyen du reçu même si l’agrégat a été attribué par le daemon", async () => {
    const user = userEvent.setup();
    let committed: CommandReceipt | null = null;
    const transport = new FixtureTransport({
      queries: {
        ...exportQueries,
        GetCommandReceipt: ({ payload }) => {
          expect(payload.command_id).toBe(committed?.command_id);
          return response({ lineage_status: "current", receipt: committed });
        },
        ReadArtifact: ({ payload }) => exportBlock(Number(payload.offset_bytes)),
      },
      commands: {
        ExportBundle: ({ command_id, aggregate_id }) => {
          expect(aggregate_id).not.toBe(exportId);
          committed = exportReceipt(command_id);
          throw new Error("Connexion perdue.");
        },
      },
    });
    render(
      <PublishedWorkflowGraph transport={transport} projectId={projectId} versionId={versionId} />,
    );
    const exportButton = await screen.findByRole("button", {
      name: "Créer un export local et afficher les étapes",
    });
    await user.click(exportButton);
    expect(await screen.findByRole("alert")).toHaveTextContent("Issue inconnue");
    expect(transport.queries("ReadArtifact")).toHaveLength(0);
    expect(
      screen.queryByRole("button", { name: "Créer un export local et afficher les étapes" }),
    ).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Inspecter le reçu" }));
    expect(await screen.findByRole("button", { name: /Dates · Boucle/ })).toBeVisible();
    expect(transport.commands("ExportBundle")).toHaveLength(1);
    expect(transport.queries("GetCommandReceipt")).toHaveLength(1);
  });

  it("crée un brouillon depuis une intention, relit la bonne source et vérifie sur demande", async () => {
    const user = userEvent.setup();
    let createdId = "";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: response([{ project_id: projectId, name: "Atlas" }]),
        ListRuns: response({ items: [], project_id: projectId, coverage: { status: "complete" } }),
        ListWorkflows: response({ items: [] }),
        GetWorkflowDraft: () =>
          Promise.resolve(
            response({
              project_id: projectId,
              draft_id: createdId,
              revision: 1,
              text: JSON.stringify(projection),
            }),
          ),
        GetWorkflowValidation: () =>
          Promise.resolve(
            response({
              project_id: projectId,
              validation_report_id: reportId,
              draft_id: createdId,
              draft_revision: 1,
              normalized_digest: digest,
              status: "valid",
            }),
          ),
      },
      commands: {
        DraftWorkflowFromIntent: ({ aggregate_id, command_id }) => {
          createdId = aggregate_id;
          return {
            receipt_id: reportId,
            command_id,
            aggregate_id,
            accepted_at: "2026-12-04T12:00:00Z",
            new_revision: 1,
            operation_id: null,
            state: "completed",
            event_cursor: { stream_id: projectId, sequence: 10 },
            result_ref: `workflow-draft:${aggregate_id}`,
          };
        },
        ValidateWorkflowDraft: ({ aggregate_id, command_id }) => ({
          receipt_id: reportId,
          command_id,
          aggregate_id,
          accepted_at: "2026-12-04T12:00:00Z",
          new_revision: 1,
          operation_id: null,
          state: "completed",
          event_cursor: { stream_id: projectId, sequence: 11 },
          result_ref: `workflow-validation:${reportId}`,
        }),
      },
    });
    render(<WorkflowsSpace transport={transport} />);
    await user.click(
      await screen.findByRole("button", { name: /Décrire ce que je veux automatiser/ }),
    );
    await user.click(screen.getByRole("button", { name: "Classer des factures par date" }));
    expect(screen.getByRole("textbox", { name: "Que voulez-vous automatiser ?" })).toHaveValue(
      "Classer des factures par date",
    );
    await user.click(screen.getByRole("button", { name: "Créer le brouillon" }));
    expect(await screen.findByRole("button", { name: /Dates · Boucle/ })).toBeVisible();
    expect(
      transport.commands("DraftWorkflowFromIntent").map((entry) => entry.request.payload),
    ).toEqual([
      {
        intent_text: "Classer des factures par date",
        target_workflow_id: `wf.intent.${createdId}`,
      },
    ]);
    expect(transport.commands("ValidateWorkflowDraft")).toHaveLength(0);
    expect(transport.commands("StartRun")).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Continuer vers la vérification" }));
    await user.click(screen.getByRole("button", { name: "Valider brouillon" }));
    expect(await screen.findByTestId("workflow-validation-report")).toHaveTextContent("Valide");
    expect(transport.commands("ValidateWorkflowDraft")[0]?.request.payload).toMatchObject({
      draft_id: createdId,
      draft_revision: 1,
    });
  });

  it("retrouve le brouillon après perte du reçu sans relancer la compilation", async () => {
    const user = userEvent.setup();
    let commandId = "";
    let submittedDraftId = "";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: response([{ project_id: projectId, name: "Atlas" }]),
        ListRuns: response({ items: [], project_id: projectId, coverage: { status: "complete" } }),
        ListWorkflows: response({ items: [] }),
        GetCommandReceipt: ({ payload }) => {
          expect(payload.command_id).toBe(commandId);
          return Promise.resolve(
            response({
              lineage_status: "current",
              receipt: {
                receipt_id: reportId,
                command_id: commandId,
                aggregate_id: submittedDraftId,
                accepted_at: "2026-12-04T12:00:00Z",
                new_revision: 1,
                operation_id: null,
                state: "completed",
                event_cursor: { stream_id: projectId, sequence: 10 },
                result_ref: `workflow-draft:${submittedDraftId}`,
              },
            }),
          );
        },
        GetWorkflowDraft: () =>
          Promise.resolve(
            response({
              project_id: projectId,
              draft_id: submittedDraftId,
              revision: 1,
              text: JSON.stringify(projection),
            }),
          ),
      },
      commands: {
        DraftWorkflowFromIntent: ({ aggregate_id, command_id }) => {
          submittedDraftId = aggregate_id;
          commandId = command_id;
          return Promise.reject(
            Object.assign(new Error("Reçu non reçu"), {
              code: "OutcomeUnknown",
              retry_class: "after_reconciliation",
            }),
          );
        },
      },
    });
    render(<WorkflowsSpace transport={transport} />);
    await user.click(
      await screen.findByRole("button", { name: /Décrire ce que je veux automatiser/ }),
    );
    await user.click(screen.getByRole("button", { name: "Classer des factures par date" }));
    const create = screen.getByRole("button", { name: "Créer le brouillon" });
    await user.click(create);
    expect(create).toBeDisabled();
    expect(transport.queries("GetWorkflowDraft")).toHaveLength(0);
    await user.click(await screen.findByRole("button", { name: /Inspecter le reçu/i }));
    expect(await screen.findByRole("button", { name: /Dates · Boucle/ })).toBeVisible();
    expect(transport.commands("DraftWorkflowFromIntent")).toHaveLength(1);
    expect(transport.queries("GetWorkflowDraft")[0]?.request).toMatchObject({
      project_id: projectId,
      payload: { draft_id: submittedDraftId },
    });
  });

  it("refuse de présenter une révision ultérieure comme résultat du reçu de création", async () => {
    const user = userEvent.setup();
    let commandId = "";
    let submittedDraftId = "";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: response([{ project_id: projectId, name: "Atlas" }]),
        ListRuns: response({ items: [], project_id: projectId, coverage: { status: "complete" } }),
        ListWorkflows: response({ items: [] }),
        GetCommandReceipt: ({ payload }) => {
          expect(payload.command_id).toBe(commandId);
          return Promise.resolve(
            response({
              lineage_status: "current",
              receipt: {
                receipt_id: reportId,
                command_id: commandId,
                aggregate_id: submittedDraftId,
                accepted_at: "2026-12-04T12:00:00Z",
                new_revision: 1,
                operation_id: null,
                state: "completed",
                event_cursor: { stream_id: projectId, sequence: 10 },
                result_ref: `workflow-draft:${submittedDraftId}`,
              },
            }),
          );
        },
        GetWorkflowDraft: () =>
          Promise.resolve(
            response({
              project_id: projectId,
              draft_id: submittedDraftId,
              revision: 3,
              text: JSON.stringify({ ...projection, name: "Factures modifiées v3" }),
            }),
          ),
      },
      commands: {
        DraftWorkflowFromIntent: ({ aggregate_id, command_id }) => {
          submittedDraftId = aggregate_id;
          commandId = command_id;
          return Promise.reject(
            Object.assign(new Error("Reçu non reçu"), {
              code: "OutcomeUnknown",
              retry_class: "after_reconciliation",
            }),
          );
        },
      },
    });
    render(<WorkflowsSpace transport={transport} />);
    await user.click(
      await screen.findByRole("button", { name: /Décrire ce que je veux automatiser/ }),
    );
    await user.click(screen.getByRole("button", { name: "Classer des factures par date" }));
    await user.click(screen.getByRole("button", { name: "Créer le brouillon" }));
    await user.click(await screen.findByRole("button", { name: /Inspecter le reçu/i }));
    const alerts = await screen.findAllByRole("alert");
    expect(
      alerts.some((el) =>
        el.textContent.includes("Le brouillon relu ne correspond pas à la révision demandée."),
      ),
    ).toBe(true);
    expect(screen.queryByRole("button", { name: "Continuer vers la vérification" })).toBeNull();
    expect(transport.commands("DraftWorkflowFromIntent")).toHaveLength(1);
  });
});

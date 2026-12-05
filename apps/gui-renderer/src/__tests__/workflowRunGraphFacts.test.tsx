// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { PublishedWorkflowGraph } from "../components/workflows/PublishedWorkflowGraph";
import type { QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const projectId = "00000000-0000-4000-8000-000000000101";
const reportId = "00000000-0000-4000-8000-000000000102";
const draftId = "00000000-0000-4000-8000-000000000103";
const versionId = "wf.rapport@1";
const digest = `sha256:${"a".repeat(64)}`;
const draftDigest = `sha256:${"b".repeat(64)}`;

const definition = {
  schema_version: "unleash.workflow.v1.2",
  workflow_id: "wf.rapport",
  version: 1,
  name: "Rapport",
  body: {
    id: "traitement",
    kind: "sequence",
    steps: [
      { id: "lire_source", kind: "task", task_type: "execute_skill" },
      { id: "choix_responsable", kind: "task", task_type: "leader_decision" },
      { id: "valider_rapport", kind: "task", task_type: "execute_skill" },
      {
        id: "publier_rapport",
        kind: "action",
        operation: { id: "write_report", version: 1 },
        inputs: { format: { source: "literal", value: "PDF" } },
      },
      {
        id: "lots",
        kind: "for_each",
        items_path: "/input/lots",
        body: { id: "archiver_lot", kind: "task", task_type: "execute_skill" },
      },
    ],
  },
};

const recordedAction = {
  action_id: "report",
  definition_node_id: "publier_rapport",
  step_id: "replay",
  replay_worker_id: "worker",
  action_type: "write_report",
  state: "observed_success",
};

function response(result: unknown): QueryResponse {
  return { request_id: reportId, watermark: null, result };
}

function renderRunGraph(runSnapshot: Record<string, unknown>) {
  const transport = new FixtureTransport({
    queries: {
      GetWorkflowVersion: response({
        workflow_version_id: versionId,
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
        text: JSON.stringify(definition),
      }),
    },
  });
  render(
    <PublishedWorkflowGraph
      transport={transport}
      projectId={projectId}
      versionId={versionId}
      digest={digest}
      runSnapshot={runSnapshot}
    />,
  );
}

describe("Graphe de l’exécution engagée", () => {
  it("distingue l’approbation humaine enregistrée d’une décision de workflow", async () => {
    const user = userEvent.setup();
    renderRunGraph({
      state: "running",
      steps: [
        {
          step_id: "source",
          definition_node_id: "lire_source",
          step_attempt: 1,
          state: "running",
          approval_required: true,
        },
        {
          step_id: "decision",
          definition_node_id: "choix_responsable",
          step_attempt: 1,
          state: "awaiting_decision",
        },
      ],
    });

    const approvalNode = await screen.findByRole("button", { name: /Lire source · Étape agent/ });
    expect(approvalNode).toHaveAttribute("data-state", "running");
    expect(within(approvalNode).getByText("Approbation requise")).toBeVisible();
    expect(approvalNode).toHaveAccessibleDescription(/Approbation requise/);
    const decisionNode = screen.getByRole("button", {
      name: "Choix responsable · Décision · Décision requise",
    });
    expect(within(decisionNode).queryByText("Approbation requise")).not.toBeInTheDocument();

    await user.click(approvalNode);
    const inspector = screen.getByRole("complementary", { name: "Détail du graphe" });
    expect(within(inspector).getByText("Approbation requise")).toBeVisible();
  });

  it("présente la durée et l’erreur par tentative sur le nœud observé", async () => {
    const user = userEvent.setup();
    renderRunGraph({
      state: "running",
      steps: [
        {
          step_id: "source-1",
          definition_node_id: "lire_source",
          iteration_vector: [2, 1],
          step_attempt: 1,
          state: "failed",
          duration_ms: 245,
          failure_code: "SOURCE_INCOMPLETE",
        },
        {
          step_id: "source-2",
          definition_node_id: "lire_source",
          iteration_vector: [2, 1],
          step_attempt: 2,
          state: "running",
        },
        {
          step_id: "validate",
          definition_node_id: "valider_rapport",
          step_attempt: 1,
          state: "succeeded",
          duration_ms: 0,
        },
      ],
    });

    const source = await screen.findByRole("button", {
      name: "Lire source · Étape agent · États multiples",
    });
    await user.click(source);
    const inspector = screen.getByRole("complementary", { name: "Détail du graphe" });
    const attempts = within(inspector).getByRole("list", { name: "Tentatives observées" });
    const [first, second] = within(attempts).getAllByRole("listitem");
    if (!first || !second) throw new Error("Deux tentatives sont attendues");
    expect(first).toHaveTextContent("Tentative 1 · Itération 2.1");
    expect(first).toHaveTextContent("245 ms");
    expect(first).toHaveTextContent("SOURCE_INCOMPLETE");
    expect(second).toHaveTextContent("Tentative 2 · Itération 2.1");
    expect(second).toHaveTextContent("Durée non observée");
    expect(second).not.toHaveTextContent("SOURCE_INCOMPLETE");
    expect(source).not.toHaveAccessibleDescription(/245 ms/);

    const validated = screen.getByRole("button", {
      name: "Valider rapport · Étape agent · Terminé",
    });
    expect(validated).toHaveAccessibleDescription(/0 ms/);
    await user.click(validated);
    expect(within(inspector).queryByText("SOURCE_INCOMPLETE")).not.toBeInTheDocument();
  });

  it("affiche la durée retenue pour une feuille d’action corrélée directement à la définition", async () => {
    const user = userEvent.setup();
    renderRunGraph({
      state: "succeeded",
      steps: [],
      replay_actions: [
        {
          ...recordedAction,
          duration_ms: 513,
        },
      ],
    });

    const action = await screen.findByRole("button", {
      name: "Publier rapport · Action · Succès observé",
    });
    expect(action).toHaveAccessibleDescription(/513 ms/);
    await user.click(action);
    const inspector = screen.getByRole("complementary", { name: "Détail du graphe" });
    expect(within(inspector).getByText(/513 ms/)).toBeVisible();
  });

  it("distingue les sorties observées de l’action des valeurs déclarées", async () => {
    const user = userEvent.setup();
    const reference = { source: "path", path: "/results/source/value" };
    renderRunGraph({
      state: "succeeded",
      steps: [
        {
          step_id: "replay",
          definition_node_id: "traitement",
          step_attempt: 1,
          state: "succeeded",
        },
      ],
      replay_actions: [
        { ...recordedAction, outputs: { mutation_count: 0, reference } },
        {
          ...recordedAction,
          action_id: "archive",
          definition_node_id: "archiver_lot",
          action_type: "archive_batch",
          outputs: { unrelated_count: 99 },
        },
      ],
    });

    await user.click(await screen.findByRole("button", { name: /Publier rapport · Action/ }));
    const inspector = within(screen.getByRole("complementary", { name: "Détail du graphe" }));
    const summary = inspector.getByText("Sorties observées", { selector: "summary" });
    const action = summary.closest("li");
    if (!action) throw new Error("Résultat attendu sous l’action enregistrée");
    expect(action).toHaveTextContent("write_report");
    const outputs = within(action);
    expect(outputs.getByText("mutation_count")).not.toBeVisible();
    await user.click(summary);
    expect(outputs.getByText("mutation_count", { selector: "dt" })).toBeVisible();
    expect(outputs.getByText("0", { selector: "dd" })).toBeVisible();
    expect(outputs.getByText(JSON.stringify(reference), { selector: "dd" })).toBeVisible();
    expect(outputs.queryByText("unrelated_count")).not.toBeInTheDocument();
    expect(inspector.getByRole("heading", { name: "Entrées déclarées" })).toBeVisible();
    expect(inspector.getByText("PDF")).toBeVisible();
    expect(inspector.getByRole("heading", { name: "Sorties déclarées" })).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Traitement · Séquence · Terminé" }));
    expect(inspector.queryByText("Sorties observées")).not.toBeInTheDocument();
  });

  it.each([undefined, {}])(
    "signale une sortie d’action indisponible lorsque GetRun livre %j",
    async (outputs) => {
      const user = userEvent.setup();
      renderRunGraph({
        state: "succeeded",
        steps: [],
        replay_actions: [{ ...recordedAction, outputs }],
      });

      await user.click(await screen.findByRole("button", { name: /Publier rapport · Action/ }));
      const inspector = within(screen.getByRole("complementary", { name: "Détail du graphe" }));
      expect(inspector.getByText("Aucune sortie disponible dans cette observation.")).toBeVisible();
      expect(inspector.queryByText("Sorties observées")).not.toBeInTheDocument();
    },
  );

  it("attribue le compteur de boucle à l’avancement observé", async () => {
    const user = userEvent.setup();
    renderRunGraph({
      state: "running",
      steps: [{ step_id: "lot", definition_node_id: "lots", step_attempt: 1, state: "running" }],
      for_each_cursors: [{ step_id: "lot", next_index: 0, item_count: 3 }],
    });

    await user.click(await screen.findByRole("button", { name: /Lots · Boucle/ }));
    const inspector = within(screen.getByRole("complementary", { name: "Détail du graphe" }));
    const progress = inspector.getByRole("heading", { name: "Avancement observé" }).parentElement;
    if (!progress) throw new Error("Section d’avancement attendue");
    expect(within(progress).getByText("Éléments traités", { selector: "dt" })).toBeVisible();
    expect(within(progress).getByText("0", { selector: "dd" })).toBeVisible();
    const declared = inspector.getByRole("heading", { name: "Sorties déclarées" }).parentElement;
    if (!declared) throw new Error("Section de sorties déclarées attendue");
    expect(within(declared).queryByText("Éléments traités")).not.toBeInTheDocument();
  });

  it("distingue l’échec du run de la réussite de son étape terminale", async () => {
    const user = userEvent.setup();
    renderRunGraph({
      state: "failed",
      steps: [
        {
          step_id: "root",
          definition_node_id: "traitement",
          step_attempt: 1,
          state: "succeeded",
          duration_ms: 650,
        },
      ],
      terminal_observation: {
        definition_node_id: "traitement",
        state: "failed",
        code: "DONE_NOT_MET",
      },
    });

    const root = await screen.findByRole("button", { name: "Traitement · Séquence · Terminé" });
    expect(root).toHaveAttribute("data-state", "succeeded");
    await user.click(root);
    const inspector = screen.getByRole("complementary", { name: "Détail du graphe" });
    expect(within(inspector).getByText("En erreur", { exact: true })).toBeVisible();
    expect(within(inspector).getByText("DONE_NOT_MET")).toBeVisible();
  });
});

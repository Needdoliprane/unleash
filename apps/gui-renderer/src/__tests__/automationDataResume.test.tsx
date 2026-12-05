// SPDX-License-Identifier: Apache-2.0
import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { AutomationDataTools } from "../components/workflows/AutomationDataTools";
import { FixtureTransport } from "../test/fixtureTransport";
const project = "00000000-0000-4000-8000-000000000001";
const reportId = `aer-data-${"e3".repeat(32)}`;
const dataId = `dr-${"29".repeat(32)}`;
const versionId = `av-${"58".repeat(32)}`;
const digest = `sha256:${"ab".repeat(32)}`;
const ok = (result: unknown) => ({ request_id: "r", result });
function fixture(
  reportOverrides: Record<string, unknown> = {},
  revisionOverrides: Record<string, unknown> = {},
  mode: "replay" | "supervised" = "replay",
  catalogue = [{ automation_id: "auto.csv", version: 1, status: "published", mode }],
) {
  return new FixtureTransport({
    queries: {
      SearchAutomations: ok({ items: catalogue }),
      GetAutomationVersion: ok({
        automation_version_id: versionId,
        content_hash: digest,
        modes: [{ automation_mode: mode, workflow_version_id: "workflow-exact" }],
      }),
      GetWorkflowVersion: ok({ content_hash: digest }),
      GetProject: ok({ project_id: project, name: "Alpha", sources: [], repositories: [] }),
      ListMissions: ok([]),
      GetAutomationDataRevision: ok({
        data_revision_id: dataId,
        source_binding_id: `sb-${"18".repeat(32)}`,
        row_count: 1,
        schema_hash: digest,
        parser_profile_hash: digest,
        content_hash: digest,
        validation_report_id: reportId,
        validation_report: {
          schema_version: 1,
          content_hash: digest,
          created_at_ms: 1796448207209,
          evaluation_report_id: reportId,
          subject_kind: "automation_data_revision",
          subject_id: dataId,
          result: "valid",
          judge_policy: "deterministic.csv.v1",
          validated_binding: {
            schema_version: 1,
            automation_version_id: versionId,
            automation_mode: mode,
            model_policy: "forbidden",
          },
          ...reportOverrides,
        },
        ...revisionOverrides,
      }),
      GetEvaluationReport: () => {
        throw new Error("InvalidArgument : Paramètres de projection invalides pour aer-data");
      },
    },
  });
}
async function open(transport: FixtureTransport) {
  const user = userEvent.setup();
  render(
    <AutomationDataTools
      transport={transport}
      projectId={project}
      setAutomationId={() => {}}
      template="template.reconcile-csv"
      goal="CSV"
      parameters={{}}
      modelPolicy="forbidden"
    />,
  );
  await user.click(
    await screen.findByRole("button", { name: /Afficher les choix Version à examiner/ }),
  );
  await user.click(await screen.findByRole("option", { name: "Auto csv" }));
  await user.click(screen.getByText("Reprendre une révision CSV enregistrée"));
  await user.type(
    screen.getByRole("textbox", { name: "Référence de révision CSV enregistrée" }),
    dataId,
  );
  return user;
}
it("T-F019-CSV — affiche la version CSV sélectionnée et actualise la relecture au changement ou à l’effacement", async () => {
  const t = fixture({}, {}, "replay", [
    { automation_id: "auto.csv", version: 1, status: "published", mode: "replay" },
    { automation_id: "auto.reprise-csv-ventes", version: 12, status: "published", mode: "replay" },
  ]);
  const user = await open(t);
  const version = screen.getByRole("combobox", { name: "Version à examiner" });
  const restore = screen.getByRole("button", { name: "Relire et vérifier la révision" });
  expect(version).toHaveValue("Auto csv");
  expect(screen.getByText("Auto csv · Version 1")).toBeVisible();
  await user.click(restore);
  expect(await screen.findByTestId("csv-restored-revision")).toBeVisible();

  await user.click(screen.getByRole("button", { name: /Afficher les choix Version à examiner/ }));
  await user.click(await screen.findByRole("option", { name: "Auto reprise csv ventes" }));
  expect(version).toHaveValue("Auto reprise csv ventes");
  expect(screen.getByText("Auto reprise csv ventes · Version 12")).toBeVisible();
  expect(screen.queryByText("Auto csv · Version 1")).not.toBeInTheDocument();
  expect(screen.queryByTestId("csv-restored-revision")).not.toBeInTheDocument();
  expect(t.queries("GetAutomationVersion").at(-1)?.request).toEqual({
    project_id: project,
    payload: { entry_id: "auto.reprise-csv-ventes", version: 12 },
  });

  await user.click(screen.getByRole("button", { name: "Effacer Version à examiner" }));
  expect(version).toHaveValue("");
  expect(screen.queryByText("Auto reprise csv ventes · Version 12")).not.toBeInTheDocument();
  expect(restore).toBeDisabled();
  expect(t.queries("GetAutomationDataRevision")).toHaveLength(1);
  expect(t.calls.filter((call) => call.method === "submitCommand")).toHaveLength(0);
});

it("T-F019-CSV — reprend après rechargement une révision scellée relue avec son rapport sans réimport ni revalidation", async () => {
  const t = fixture();
  const u = await open(t);
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restored-revision")).toHaveTextContent(
    "Révision enregistrée vérifiée",
  );
  await u.click(screen.getByText("Préparer une exécution"));
  expect(await screen.findByText("Données corrigées épinglées à cette exécution.")).toBeVisible();
  expect(t.queries("GetAutomationDataRevision")[0]?.request).toEqual({
    project_id: project,
    payload: { data_revision_id: dataId },
  });
  expect(t.queries("GetEvaluationReport")).toHaveLength(0);
  expect(t.calls.filter((c) => c.method === "submitCommand")).toHaveLength(0);
  expect(screen.getByLabelText("Contenu CSV à éditer")).toHaveValue("");
  expect(screen.queryByRole("textbox", { name: "Référence de la révision CSV" })).not.toBeVisible();
  await u.click(screen.getByText("Détails de la révision"));
  const reference = screen.getByRole<HTMLInputElement>("textbox", {
    name: "Référence de la révision CSV",
  });
  expect(reference).toHaveValue(dataId);
  expect(reference).toHaveAttribute("readonly");
  await u.tab();
  expect(reference).toHaveFocus();
  expect(reference.selectionStart).toBe(0);
  expect(reference.selectionEnd).toBe(dataId.length);
  await u.keyboard("ne pas modifier");
  expect(reference).toHaveValue(dataId);
  expect(t.calls.filter((c) => c.method === "submitCommand")).toHaveLength(0);
});
it.each([
  { subject_id: "other" },
  { schema_version: 2 },
  { content_hash: "invalid" },
  { evaluation_report_id: "aer-data-other" },
  { validated_binding: null },
  { result: "failed" },
  {
    validated_binding: {
      schema_version: 1,
      automation_version_id: "other",
      automation_mode: "replay",
      model_policy: "forbidden",
    },
  },
  {
    validated_binding: {
      schema_version: 1,
      automation_version_id: versionId,
      automation_mode: "supervised",
      model_policy: "forbidden",
    },
  },
])("T-F019-CSV — refuse le rapport divergent %j", async (overrides) => {
  const t = fixture(overrides);
  const u = await open(t);
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restore-error")).toBeVisible();
  expect(
    screen.queryByText("Données corrigées épinglées à cette exécution."),
  ).not.toBeInTheDocument();
  expect(t.calls.filter((c) => c.method === "submitCommand")).toHaveLength(0);
});
it("T-F019-CSV — conserve le brouillon modifié et invalide une reprise si le CSV change", async () => {
  const t = fixture();
  const u = await open(t);
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restored-revision")).toBeVisible();
  fireEvent.change(screen.getByLabelText("Contenu CSV à éditer"), {
    target: { value: "id,qty\nlocal,2" },
  });
  expect(
    screen.queryByText("Données corrigées épinglées à cette exécution."),
  ).not.toBeInTheDocument();
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restore-error")).toHaveTextContent(/modifié/);
  expect(screen.getByLabelText("Contenu CSV à éditer")).toHaveValue("id,qty\nlocal,2");
  expect(t.queries("GetAutomationDataRevision")).toHaveLength(1);
});

it.each([
  { validation_report_id: null },
  { validation_report: null },
  { data_revision_id: "different" },
  { schema_hash: "invalid" },
])("T-F019-CSV — refuse la référence durable non vérifiable %j", async (overrides) => {
  const t = fixture({}, overrides);
  const u = await open(t);
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restore-error")).toBeVisible();
  expect(screen.queryByText("Préparer une exécution")).not.toBeInTheDocument();
  expect(t.queries("GetEvaluationReport")).toHaveLength(0);
  expect(t.calls.filter((c) => c.method === "submitCommand")).toHaveLength(0);
});
it.each([
  ["Profil d’analyse CSV", "csv_semicolon"],
  ["Limite de lignes CSV (max_rows)", "50"],
  ["Schéma JSON des colonnes (schema_ref)", "{}"],
])("T-F019-CSV — protège le brouillon de configuration %s", async (label, value) => {
  const t = fixture();
  const u = await open(t);
  if (label.startsWith("Schéma"))
    await u.click(screen.getByText("Options avancées schéma, liaison & lignée CSV"));
  const control = label.startsWith("Profil")
    ? screen.getByLabelText("Profil d'analyse CSV")
    : screen.getByLabelText(label);
  fireEvent.change(control, { target: { value } });
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restore-error")).toHaveTextContent(/modifié/);
  expect(t.queries("GetAutomationDataRevision")).toHaveLength(0);
});
it("T-F019-CSV — écarte une réponse tardive après modification du brouillon", async () => {
  const t = fixture();
  t.hold("GetAutomationDataRevision");
  const u = await open(t);
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  fireEvent.change(screen.getByLabelText("Contenu CSV à éditer"), {
    target: { value: "id,qty\nlocal,2" },
  });
  await act(async () => {
    await t.release("GetAutomationDataRevision");
  });
  expect(await screen.findByTestId("csv-restore-error")).toHaveTextContent(
    /contexte ou le brouillon a changé/,
  );
  expect(screen.queryByText("Préparer une exécution")).not.toBeInTheDocument();
  expect(screen.getByLabelText("Contenu CSV à éditer")).toHaveValue("id,qty\nlocal,2");
});

it("T-F019-CSV — affiche le refus daemon de portée sans fabriquer une validation", async () => {
  const t = fixture();
  const original = t.executeQuery.bind(t);
  vi.spyOn(t, "executeQuery").mockImplementation((operation, request) =>
    operation === "GetAutomationDataRevision"
      ? Promise.reject(new Error("Révision inaccessible dans ce projet"))
      : original(operation, request),
  );
  const u = await open(t);
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restore-error")).toHaveTextContent(
    "Révision inaccessible dans ce projet",
  );
  expect(screen.queryByText("Préparer une exécution")).not.toBeInTheDocument();
  expect(t.queries("GetEvaluationReport")).toHaveLength(0);
  expect(t.calls.filter((c) => c.method === "submitCommand")).toHaveLength(0);
});

it("T-F019-CSV — reprend aussi le mode supervisé avec validation déterministe forbidden", async () => {
  const t = fixture({}, {}, "supervised");
  const u = await open(t);
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restored-revision")).toBeVisible();
  expect(t.queries("GetEvaluationReport")).toHaveLength(0);
  expect(t.calls.filter((c) => c.method === "submitCommand")).toHaveLength(0);
});
it("T-F019-CSV — une importation B invalide A avant et après sa fin asynchrone", async () => {
  const t = fixture();
  const original = t.executeQuery.bind(t);
  const dataB = `dr-${"30".repeat(32)}`;
  vi.spyOn(t, "executeQuery").mockImplementation((operation, request) =>
    operation === "GetAutomationDataRevision" && request.payload.data_revision_id === dataB
      ? Promise.resolve(
          ok({
            data_revision_id: dataB,
            source_binding_id: `sb-${"19".repeat(32)}`,
            row_count: 2,
            content_hash: digest,
            validation_report_id: null,
          }),
        )
      : original(operation, request),
  );
  let finish: ((value: import("../ipc/types").CommandReceipt) => void) | undefined;
  vi.spyOn(t, "submitCommand").mockImplementation(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  const u = await open(t);
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restored-revision")).toBeVisible();
  const path = screen.getByRole("combobox", { name: "Fichier CSV du projet" });
  fireEvent.change(path, { target: { value: "data/B.csv" } });
  expect(screen.queryByText("Préparer une exécution")).not.toBeInTheDocument();
  await u.click(screen.getByRole("button", { name: "Importer données CSV" }));
  expect(screen.queryByTestId("csv-restored-revision")).not.toBeInTheDocument();
  const complete = finish;
  if (!complete) throw new Error("Import non reçu");
  await act(async () => {
    complete({
      receipt_id: project,
      command_id: project,
      aggregate_id: dataB,
      accepted_at: "2026-12-05T00:00:00Z",
      new_revision: 1,
      operation_id: null,
      state: "completed",
      event_cursor: { stream_id: project, sequence: 10 },
      result_ref: `automation-data:${dataB}`,
    });
    await Promise.resolve();
  });
  expect(await screen.findByTestId("csv-revision-summary")).toHaveTextContent(
    "2 lignes enregistrées",
  );
  expect(screen.queryByText("Préparer une exécution")).not.toBeInTheDocument();
  expect(screen.queryByTestId("csv-restored-revision")).not.toBeInTheDocument();
  expect(screen.getByLabelText("Contenu CSV à éditer")).toHaveValue("");
});

it("T-F019-CSV — valider une autre révision active libère la reprise A sans écraser le brouillon", async () => {
  const t = fixture();
  const original = t.executeQuery.bind(t);
  const dataB = `dr-${"30".repeat(32)}`;
  vi.spyOn(t, "executeQuery").mockImplementation((operation, request) =>
    operation === "GetAutomationDataRevision" && request.payload.data_revision_id === dataB
      ? Promise.resolve(
          ok({
            data_revision_id: dataB,
            source_binding_id: `sb-${"19".repeat(32)}`,
            row_count: 2,
            content_hash: digest,
            validation_report_id: null,
          }),
        )
      : original(operation, request),
  );
  let finish: ((value: import("../ipc/types").CommandReceipt) => void) | undefined;
  const submit = vi.spyOn(t, "submitCommand").mockImplementation(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  const u = await open(t);
  await u.click(screen.getByText("Options avancées schéma, liaison & lignée CSV"));
  fireEvent.change(screen.getByLabelText("Révision de données active (data_revision_id)"), {
    target: { value: dataB },
  });
  await u.click(screen.getByRole("button", { name: "Relire et vérifier la révision" }));
  expect(await screen.findByTestId("csv-restored-revision")).toBeVisible();
  await u.click(screen.getByRole("button", { name: "Valider données CSV" }));
  expect(submit.mock.calls[0]?.[0]).toBe("ValidateAutomationData");
  expect(submit.mock.calls[0]?.[1].payload.data_revision_id).toBe(dataB);
  expect(screen.queryByTestId("csv-restored-revision")).not.toBeInTheDocument();
  const complete = finish;
  if (!complete) throw new Error("Validation non reçue");
  await act(async () => {
    complete({
      receipt_id: project,
      command_id: project,
      aggregate_id: dataB,
      accepted_at: "2026-12-05T00:00:00Z",
      new_revision: 2,
      operation_id: null,
      state: "completed",
      event_cursor: { stream_id: project, sequence: 10 },
      result_ref: `evaluation-report:aer-data-${"31".repeat(32)}`,
    });
    await Promise.resolve();
  });
  expect(await screen.findByTestId("csv-revision-summary")).toHaveTextContent(
    "2 lignes enregistrées",
  );
  expect(screen.queryByTestId("csv-restored-revision")).not.toBeInTheDocument();
  expect(screen.queryByText("Préparer une exécution")).not.toBeInTheDocument();
  expect(screen.getByLabelText("Contenu CSV à éditer")).toHaveValue("");
});

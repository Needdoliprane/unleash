// SPDX-License-Identifier: Apache-2.0
// Mandate M213 (Astra 185-R3) — Automation & CSV editor regression tests (7 findings:
// FIAB-910, 914, 915, 916, 921, 922, 924).
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { AutomationDataTools } from "../components/workflows/AutomationDataTools";
import { parseCsvText, validateCsvTable, type CsvColumnType } from "../ipc/csvEditor";
import type { CommandReceipt, GuiCommandInput, QueryResponse } from "../ipc/types";
import { AutomationsSpace } from "../spaces/AutomationsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

function makeId(n: number): string {
  return `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
}

const PROJECT_A = makeId(1);
const REVISION_B = makeId(2);
const REVISION_M = makeId(3);
const EVAL_R = makeId(4);
const STREAM_S = makeId(5);
const VERSION_V = makeId(6);
const REPORT_T = makeId(7);
const DIGEST = `sha256:${"a".repeat(64)}`;

function reply(result: unknown): QueryResponse {
  return { request_id: makeId(50), watermark: null, result };
}

function okReceipt(
  request: GuiCommandInput,
  overrides: Partial<CommandReceipt> = {},
): CommandReceipt {
  return {
    receipt_id: makeId(59),
    command_id: request.command_id,
    aggregate_id: request.aggregate_id,
    state: "completed",
    new_revision: request.expected_revision + 1,
    operation_id: null,
    event_cursor: { stream_id: STREAM_S, sequence: 1 },
    accepted_at: "2026-12-11T09:00:00Z",
    ...overrides,
  };
}

async function clickNode(target: string | Element): Promise<void> {
  await act(async () => {
    const element = typeof target === "string" ? screen.getByText(target) : target;
    fireEvent.click(element);
    await Promise.resolve();
  });
}

afterEach(() => {
  cleanup();
});

describe("Mandat M213 (Astra 185-R3) — Outils d’automatisation et éditeur CSV", () => {
  it("FIAB-910: AutomationDataTools invalide une lecture de fichier locale tardive dès qu’une cellule ou ligne est modifiée dans la grille", async () => {
    const bus = new FixtureTransport({
      queries: {
        SearchAutomations: reply([]),
        GetProject: reply({ project_id: PROJECT_A, name: "Atlas" }),
      },
      commands: { ImportAutomationData: (req) => okReceipt(req, { state: "rejected" }) },
    });

    await act(async () => {
      render(
        <AutomationDataTools
          projectId={PROJECT_A}
          transport={bus}
          template="template.reconcile-csv"
          goal="Factures"
          parameters={{}}
          modelPolicy="forbidden"
          setAutomationId={() => {}}
        />,
      );
      await Promise.resolve();
    });

    const editor = screen.getByLabelText<HTMLTextAreaElement>("Contenu CSV à éditer");
    const original = "id,qty\nF17,1\n";
    const delayed = "id,qty\nF20,99\n";
    fireEvent.change(editor, { target: { value: original } });

    const file = new File([delayed], "second.csv", { type: "text/csv" });
    let releaseFile: ((content: string) => void) | null = null;
    const pendingRead = new Promise<string>((resolve) => {
      releaseFile = resolve;
    });
    Object.defineProperty(file, "text", { value: () => pendingRead });

    fireEvent.change(screen.getByLabelText("Charger un fichier CSV local"), {
      target: { files: [file] },
    });
    fireEvent.change(screen.getByLabelText("Cellule L1 qty"), { target: { value: "7" } });
    const corrected = editor.value;
    expect(corrected).toMatch(/F17,7/);

    await act(async () => {
      releaseFile?.(delayed);
      await pendingRead;
    });

    await clickNode("Enregistrer révision CSV corrigée");
    const source = bus.commands("ImportAutomationData").at(-1)?.request.payload.source as
      { csv_utf8?: string } | undefined;
    expect(source?.csv_utf8).toBe(corrected);
  });

  it("FIAB-914: AutomationDataTools préserve amount_columns, separator, duplicate_policy, max_items et max_bytes des paramètres structurés", async () => {
    const parameters = {
      amount_columns: ["tax"],
      separator: "semicolon",
      max_items: 31,
      max_bytes: 4096,
      duplicate_policy: "block",
    };
    const bus = new FixtureTransport({
      queries: {
        ListGuidedTemplates: reply([]),
        ListProviderProfiles: reply({ profiles: [], next_after_profile_id: null }),
        SearchAutomations: reply([]),
        GetProject: reply({ project_id: PROJECT_A, name: "Atlas" }),
      },
      commands: { CreateAutomationDraft: (req) => okReceipt(req, { state: "rejected" }) },
    });

    await act(async () => {
      render(<AutomationsSpace transport={bus} projectId={PROJECT_A} />);
      await Promise.resolve();
    });

    const summary = screen.getByTestId("guided-technical-details").querySelector("summary");
    if (!summary) throw new Error("Résumé des détails techniques absent");
    await clickNode(summary);

    const paramsField = screen.getByLabelText<HTMLTextAreaElement>("Paramètres structurés");
    expect(paramsField).toBeEnabled();
    fireEvent.change(paramsField, { target: { value: JSON.stringify(parameters) } });

    await clickNode("Préparer les données CSV et évaluer une automatisation");
    await clickNode("Brouillon, publication et références avancées");

    fireEvent.change(screen.getByPlaceholderText("auto.rapprochement"), {
      target: { value: "auto.factures" },
    });
    fireEvent.change(screen.getByLabelText("Source CSV gauche"), {
      target: { value: "left.csv" },
    });
    fireEvent.change(screen.getByLabelText("Source CSV droite"), {
      target: { value: "right.csv" },
    });
    fireEvent.change(screen.getByLabelText("Colonnes à comparer"), {
      target: { value: "note" },
    });
    await clickNode("Créer brouillon d'automatisation");

    const creates = bus.commands("CreateAutomationDraft");
    expect(creates.length).toBeGreaterThan(0);
    const rawContent = creates[0]?.request.payload.content;
    const content = typeof rawContent === "string" ? rawContent : "";
    const doc = JSON.parse(content) as { parameters: Record<string, unknown> };
    expect(doc.parameters.compare_columns).toEqual(["note"]);
    expect(doc.parameters.left_source).toBe("left.csv");
    expect(doc.parameters.amount_columns).toEqual(parameters.amount_columns);
    expect(doc.parameters.separator).toBe(parameters.separator);
    expect(doc.parameters.max_items).toBe(parameters.max_items);
    expect(doc.parameters.max_bytes).toBe(parameters.max_bytes);
    expect(doc.parameters.duplicate_policy).toBe(parameters.duplicate_policy);
  });

  it("FIAB-915: AutomationDataTools efface la fiche de révision CSV précédente lorsqu’une nouvelle révision échoue à la relecture", async () => {
    let importCount = 0;
    const bus = new FixtureTransport({
      queries: {
        SearchAutomations: reply([]),
        GetProject: reply({ project_id: PROJECT_A, name: "Atlas" }),
        GetAutomationDataRevision: ({ payload }) => {
          if (payload.data_revision_id === REVISION_B) {
            throw new Error("Relecture indisponible");
          }
          return reply({
            data_revision_id: REVISION_M,
            row_count: 1,
            source_binding_id: "fixture",
          });
        },
      },
      commands: {
        ImportAutomationData: (req) =>
          okReceipt(req, {
            result_ref: `automation-data:${importCount++ === 0 ? REVISION_M : REVISION_B}`,
          }),
      },
    });

    await act(async () => {
      render(
        <AutomationDataTools
          transport={bus}
          projectId={PROJECT_A}
          parameters={{}}
          setAutomationId={() => {}}
          template="template.reconcile-csv"
          goal="Factures"
          modelPolicy="forbidden"
        />,
      );
      await Promise.resolve();
    });

    const csv = screen.getByLabelText("Contenu CSV à éditer");
    const saveCsv = async (text: string) => {
      fireEvent.change(csv, { target: { value: text } });
      await clickNode("Enregistrer révision CSV corrigée");
    };

    await saveCsv("id,qty\nF17,1\n");
    expect(screen.getByLabelText<HTMLInputElement>("Référence de la révision CSV").value).toBe(
      REVISION_M,
    );
    expect(screen.getByTestId("csv-revision-summary")).toBeInTheDocument();

    await saveCsv("id,qty\nF18,3\nF19,2\n");
    expect(bus.queries("GetAutomationDataRevision").at(-1)?.request.payload.data_revision_id).toBe(
      REVISION_B,
    );
    expect(screen.getByText(/Lecture révision CSV impossible/)).toBeInTheDocument();
    expect(screen.queryByTestId("csv-revision-summary")).toBeNull();
  });

  it("FIAB-916: AutomationDataTools ignore une réponse GetAutomationEvaluation obsolète qui arrive après une évaluation plus récente", async () => {
    let evalCalls = 0;
    let resolveFirst: ((response: QueryResponse) => void) | null = null;
    const firstEvalPromise = new Promise<QueryResponse>((resolve) => {
      resolveFirst = resolve;
    });
    const makeEvalReply = (evaluationId: string, state: string) =>
      reply({
        evaluation_id: evaluationId,
        target_category: "fixture",
        state,
        model_dispatch_count: 0,
        limitations: [],
      });

    const bus = new FixtureTransport({
      queries: {
        SearchAutomations: reply([]),
        GetProject: reply({ project_id: PROJECT_A, name: "Atlas" }),
        GetAutomationDraft: reply({
          project_id: PROJECT_A,
          draft_id: REVISION_M,
          entry_id: "auto.factures",
          revision: 1,
          state: "draft",
        }),
        GetAutomationEvaluation: ({ payload }) =>
          payload.evaluation_id === EVAL_R ? firstEvalPromise : makeEvalReply(VERSION_V, "failed"),
      },
      commands: {
        EvaluateAutomationDraft: (req) =>
          okReceipt(req, {
            result_ref: `automation-evaluation:${evalCalls++ === 0 ? EVAL_R : VERSION_V}`,
          }),
      },
    });

    await act(async () => {
      render(
        <AutomationDataTools
          transport={bus}
          projectId={PROJECT_A}
          parameters={{}}
          setAutomationId={() => {}}
          template="template.reconcile-csv"
          goal="Factures"
          modelPolicy="forbidden"
        />,
      );
      await Promise.resolve();
    });

    await clickNode("Brouillon, publication et références avancées");
    await act(async () => {
      fireEvent.change(screen.getByPlaceholderText("Identifiant d’un brouillon existant"), {
        target: { value: REVISION_M },
      });
      await Promise.resolve();
    });

    const evaluateBtn = screen.getByRole("button", { name: "Lancer l'évaluation dry-run" });
    expect(evaluateBtn).toBeEnabled();

    await clickNode(evaluateBtn);
    await clickNode(evaluateBtn);

    const panel = () => screen.getByTestId("automation-evaluation-summary").textContent;
    const latestBefore = panel();
    expect(latestBefore).toContain(VERSION_V);

    await act(async () => {
      resolveFirst?.(makeEvalReply(EVAL_R, "passed"));
      await firstEvalPromise;
    });

    expect(panel()).toBe(latestBefore);
  });

  it("FIAB-921: AutomationDataTools invalide la préparation d’exécution dès qu’un paramètre d’éditeur CSV comme le séparateur change", async () => {
    const user = userEvent.setup();
    const bus = new FixtureTransport({
      queries: {
        SearchAutomations: reply({
          items: [{ automation_id: "auto.csv", version: 1, status: "published", mode: "replay" }],
        }),
        GetProject: reply({ project_id: PROJECT_A, name: "Atlas" }),
        GetAutomationVersion: reply({
          automation_version_id: VERSION_V,
          content_hash: DIGEST,
          modes: [{ automation_mode: "replay", workflow_version_id: EVAL_R }],
        }),
        GetWorkflowVersion: reply({ content_hash: DIGEST }),
        GetAutomationDataRevision: reply({
          data_revision_id: REVISION_M,
          row_count: 1,
          source_binding_id: "fixture",
          validation_report_id: REPORT_T,
        }),
      },
      commands: {
        ImportAutomationData: (req) =>
          okReceipt(req, { result_ref: `automation-data:${REVISION_M}` }),
        ValidateAutomationData: (req) => okReceipt(req),
      },
    });

    await act(async () => {
      render(
        <AutomationDataTools
          transport={bus}
          projectId={PROJECT_A}
          parameters={{}}
          setAutomationId={() => {}}
          template="template.reconcile-csv"
          goal="Factures"
          modelPolicy="forbidden"
        />,
      );
      await Promise.resolve();
    });

    await user.click(screen.getByRole("combobox", { name: "Version à examiner" }));
    await user.keyboard("{ArrowDown}");
    await screen.findByRole("option", { name: /Auto csv/ });
    await user.keyboard("{Enter}");
    await screen.findByText("Auto csv · Version 1");

    fireEvent.change(screen.getByLabelText("Contenu CSV à éditer"), {
      target: { value: "id,qty\nF17,1\n" },
    });
    await clickNode("Enregistrer révision CSV corrigée");
    await clickNode("Valider données CSV");
    expect(screen.getByText("Préparer une exécution")).toBeInTheDocument();
    expect(bus.commands("ImportAutomationData")[0]?.request.payload.parser_profile).toBe("rfc4180");

    const parserSelect = screen.getByLabelText("Profil d'analyse CSV");
    await act(async () => {
      fireEvent.change(parserSelect, { target: { value: "csv_semicolon" } });
      await Promise.resolve();
    });

    expect(screen.getByTestId("csv-validation-issues")).toBeInTheDocument();
    expect(screen.queryByText("Préparer une exécution")).toBeNull();

    fireEvent.change(parserSelect, { target: { value: "rfc4180" } });
    expect(screen.getByText("Préparer une exécution")).toBeInTheDocument();
  });

  it("FIAB-922: csvEditor valide les montants i64 et quantités sur 64 bits via BigInt sans accepter hors plage ni refuser les grands entiers valides", async () => {
    const cases: ReadonlyArray<readonly [CsvColumnType, string]> = [
      ["integer_minor_units", "9223372036854775807"],
      ["integer_minor_units", "9223372036854775808"],
      ["integer_minor_units", "-9223372036854775808"],
      ["integer_minor_units", "-9223372036854775809"],
      ["positive_quantity", "9223372036854775807"],
      ["positive_quantity", "0"],
      ["non_negative_integer", "9007199254740993"],
      ["non_negative_integer", "-2"],
    ];

    for (const [columnType, raw] of cases) {
      const n = BigInt(raw);
      const expectedValid =
        n >= -(2n ** 63n) &&
        n < 2n ** 63n &&
        (columnType === "integer_minor_units" ||
          n >= (columnType === "positive_quantity" ? 1n : 0n));
      const issues = validateCsvTable(parseCsvText(`n\n${raw}\n`, ","), {
        columns: [{ name: "n", column_type: columnType, required: true, unique: false }],
      });
      expect(issues.length === 0).toBe(expectedValid);
    }

    const bus = new FixtureTransport({
      queries: {
        SearchAutomations: reply([]),
        GetProject: reply({ project_id: PROJECT_A, name: "Atlas" }),
      },
      commands: { ImportAutomationData: (req) => okReceipt(req, { state: "rejected" }) },
    });

    await act(async () => {
      render(
        <AutomationDataTools
          transport={bus}
          projectId={PROJECT_A}
          parameters={{}}
          setAutomationId={() => {}}
          template="template.reconcile-csv"
          goal="Factures"
          modelPolicy="forbidden"
        />,
      );
      await Promise.resolve();
    });

    const csv = screen.getByLabelText("Contenu CSV à éditer");
    const schemaField = screen.getByLabelText("Schéma JSON des colonnes (schema_ref)");
    const details = schemaField.closest("details");
    if (details) details.open = true;

    for (const [columnType, raw] of cases) {
      const n = BigInt(raw);
      const expectedEnabled =
        n >= -(2n ** 63n) &&
        n < 2n ** 63n &&
        (columnType === "integer_minor_units" ||
          n >= (columnType === "positive_quantity" ? 1n : 0n));
      fireEvent.change(schemaField, {
        target: {
          value: JSON.stringify({
            columns: [{ name: "n", column_type: columnType, required: true, unique: false }],
          }),
        },
      });
      fireEvent.change(csv, { target: { value: `n\n${raw}\n` } });
      const submit = screen.getByRole<HTMLButtonElement>("button", {
        name: "Enregistrer révision CSV corrigée",
      });
      expect(!submit.disabled).toBe(expectedEnabled);
      if (!expectedEnabled && !submit.disabled) {
        await clickNode(submit);
      }
    }
    expect(bus.commands("ImportAutomationData")).toHaveLength(0);
  });

  it("FIAB-924: csvEditor exige la présence, la non-vacuité et l’unicité de row_id_column même sans contrainte unique explicite", async () => {
    const schema = {
      row_id_column: "sku",
      columns: [
        { name: "sku", column_type: "identifier_string" as const, required: false, unique: false },
        { name: "article", column_type: "text" as const, required: false, unique: false },
      ],
    };
    const samples = [
      "sku,article\nA,pomme\nB,abricot\n",
      "sku,article\nA,pomme\nA,abricot\n",
      "sku,article\n,pomme\n",
      "article\npomme\n",
    ];
    expect(
      samples.map((csv) => validateCsvTable(parseCsvText(csv, ","), schema).length === 0),
    ).toEqual([true, false, false, false]);

    const bus = new FixtureTransport({
      queries: {
        SearchAutomations: reply([]),
        GetProject: reply({ project_id: PROJECT_A, name: "Atlas" }),
      },
      commands: { ImportAutomationData: (req) => okReceipt(req, { state: "rejected" }) },
    });

    await act(async () => {
      render(
        <AutomationDataTools
          transport={bus}
          projectId={PROJECT_A}
          parameters={{}}
          setAutomationId={() => {}}
          template="template.reconcile-csv"
          goal="Factures"
          modelPolicy="forbidden"
        />,
      );
      await Promise.resolve();
    });

    const schemaField = screen.getByLabelText("Schéma JSON des colonnes (schema_ref)");
    const details = schemaField.closest("details");
    if (details) details.open = true;
    fireEvent.change(schemaField, { target: { value: JSON.stringify(schema) } });

    const csvField = screen.getByLabelText("Contenu CSV à éditer");
    const enabledStates: boolean[] = [];
    for (const [index, sample] of samples.entries()) {
      fireEvent.change(csvField, { target: { value: sample } });
      const btn = screen.getByRole<HTMLButtonElement>("button", {
        name: "Enregistrer révision CSV corrigée",
      });
      enabledStates.push(!btn.disabled);
      if (index > 0) {
        await clickNode(btn);
      }
    }

    expect(enabledStates).toEqual([true, false, false, false]);
    expect(bus.commands("ImportAutomationData")).toHaveLength(0);
  });
});

// SPDX-License-Identifier: Apache-2.0

import { useCallback, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { useWorkflowCommand } from "./useWorkflowCommand";
import {
  MAX_CSV_EDITOR_ROWS,
  buildSchemaFromTable,
  parseCsvSchemaJson,
  parseCsvText,
  serializeCsvTable,
  validateCsvTable,
} from "../../ipc/csvEditor";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { newUuid } from "../../ipc/uuid";
import {
  CommandFeedbackBox,
  asRecord,
  decodeRecordList,
  extractErrorDetails,
  decodeProjectList,
  formatEnumLabel,
  isSuccessReceiptState,
  isValidUuid,
  readNumber,
  readOptionalString,
  readString,
} from "../../spaces/shared";
import type { AutomationRunSource } from "../WorkflowRunPreparationFields";
import { WorkflowRunCreateForm } from "../WorkflowRunCreateForm";
import { WorkflowRunViewer } from "../WorkflowRunPanel";
import { SmartField } from "../SmartField";
import { PublishedWorkflowGraph } from "./PublishedWorkflowGraph";
import { workflowLabel } from "./workflowGraphModel";
import { modeBadge } from "./automationLabels";
import "./automationDataTools.css";

type AutomationRow = {
  readonly id: string;
  readonly version: number;
  readonly mode: string | null;
  readonly status: string;
};

type CsvRevisionView = {
  readonly dataRevisionId: string;
  readonly sourceBindingId: string;
  readonly parentDataRevisionId: string | null;
  readonly correctionProvenanceRef: string | null;
  readonly rowCount: number;
  readonly contentHash: string;
  readonly validationReportId: string | null;
};

type AutomationEvaluationView = {
  readonly evaluationId: string;
  readonly state: string;
  readonly targetCategory: string;
  readonly dataRevisionId: string | null;
  readonly modelDispatchCount: number;
  readonly modelDeniedAttemptCount: number;
  readonly evaluationRunId: string | null;
  readonly limitations: readonly string[];
};

function decodeCsvRevisionView(value: unknown): CsvRevisionView {
  const rec = asRecord(value);
  return {
    dataRevisionId: readString(rec, "data_revision_id", ""),
    sourceBindingId: readString(rec, "source_binding_id", ""),
    parentDataRevisionId: readOptionalString(rec, "parent_data_revision_id"),
    correctionProvenanceRef: readOptionalString(rec, "correction_provenance_ref"),
    rowCount: readNumber(rec, "row_count", 0),
    contentHash: readString(rec, "content_hash", ""),
    validationReportId: readOptionalString(rec, "validation_report_id"),
  };
}

function decodeAutomationEvaluationView(value: unknown): AutomationEvaluationView {
  const rec = asRecord(value);
  const limitations = Array.isArray(rec.limitations)
    ? rec.limitations.filter((item): item is string => typeof item === "string" && item.length > 0)
    : [];
  return {
    evaluationId: readString(rec, "evaluation_id", ""),
    state: readString(rec, "state", "inconclusive"),
    targetCategory: readString(rec, "target_category", "fixture"),
    dataRevisionId: readOptionalString(rec, "data_revision_id"),
    modelDispatchCount: readNumber(rec, "model_dispatch_count", 0),
    modelDeniedAttemptCount: readNumber(rec, "model_denied_attempt_count", 0),
    evaluationRunId: readOptionalString(rec, "evaluation_run_id"),
    limitations,
  };
}

function decodeAutomations(value: unknown): AutomationRow[] {
  const rows = decodeRecordList(value, ["automations", "items"]);
  return rows.map((row) => {
    const id = readOptionalString(row, "automation_id") ?? readOptionalString(row, "id");
    if (!id) {
      throw new Error("automation_id absent");
    }
    const mode = readOptionalString(row, "mode") ?? readOptionalString(row, "model_policy");
    return {
      id,
      version: readNumber(row, "version", 1),
      mode,
      status: readString(row, "status", "draft"),
    };
  });
}

function decodeCsvSources(value: unknown): string[] {
  const project = decodeProjectList([value])[0];
  if (!project) return [];
  const roots = [project.primaryRootPath, ...project.repositories.map((repo) => repo.rootPath)]
    .filter((root): root is string => root !== null)
    .map((root) => (root.endsWith("/") ? root : `${root}/`));
  return project.sources.flatMap((source) => {
    const path = source.pathOrUri;
    if (!/\.csv$/iu.test(path) || path.includes("://")) return [];
    if (!path.startsWith("/")) return [path];
    const root = roots.find((candidate) => path.startsWith(candidate));
    return root ? [path.slice(root.length)] : [];
  });
}

export function AutomationDataTools({
  transport,
  projectId,
  setAutomationId,
  template,
  goal,
  parameters,
  modelPolicy,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  setAutomationId: (id: string | null) => void;
  template: string;
  goal: string;
  parameters: Record<string, unknown>;
  modelPolicy: string | null;
}) {
  const { remoteSession } = useRuntimeContext();
  const readOnlySession = remoteSession?.read_only === true;
  const publishing = useRef<{ entry: string; version: number } | null>(null);
  const [sealedRevisionRef, setSealedRevisionRef] = useState("");
  const [restoredData, setRestoredData] = useState<{ context: string; revision: string } | null>(
    null,
  );
  const [restoreError, setRestoreError] = useState<string | null>(null);
  const [restoreBusy, setRestoreBusy] = useState(false);
  const restoreSequence = useRef(0);
  const csvRevisionReadSequence = useRef(0);
  const [discoveryReceipt, setDiscoveryReceipt] = useState("");
  const [leftSource, setLeftSource] = useState("");
  const [rightSource, setRightSource] = useState("");
  const [joinKey, setJoinKey] = useState("id");
  const [compareColumns, setCompareColumns] = useState("qty,currency");
  const [validatedData, setValidatedData] = useState<{
    revision: string;
    version: string;
    mode: string;
  } | null>(null);
  const validating = useRef<typeof validatedData>(null);
  const [importedContent, setImportedContent] = useState<string | null>(null);
  const importingContent = useRef<string | null>(null);
  const [consultedRun, setConsultedRun] = useState<string | null>(null);
  const [csvPath, setCsvPath] = useState("");
  const [knownPaths, setKnownPaths] = useState<readonly string[]>([]);
  const [csvFileReadError, setCsvFileReadError] = useState<string | null>(null);
  const localFileRead = useRef(0);
  const inlineImport = useRef(true);
  const [csvContent, setCsvContent] = useState("");
  const [csvParserProfile, setCsvParserProfile] = useState<"rfc4180" | "csv_semicolon">("rfc4180");
  const [csvMaxRowsText, setCsvMaxRowsText] = useState("1000");
  const [csvSchemaJson, setCsvSchemaJson] = useState(
    JSON.stringify(
      {
        columns: [
          { name: "id", column_type: "identifier_string", required: true, unique: true },
          { name: "qty", column_type: "positive_quantity", required: true, unique: false },
          { name: "currency", column_type: "currency_code", required: false, unique: false },
        ],
        row_id_column: "id",
      },
      null,
      2,
    ),
  );
  const [dataRevisionId, setDataRevisionId] = useState("");
  const [parentDataRevisionId, setParentDataRevisionId] = useState("");
  const [sourceBindingId, setSourceBindingId] = useState("");
  const [correctionProvenance, setCorrectionProvenance] = useState("gui:csv-editor");
  const [csvRevisionView, setCsvRevisionView] = useState<CsvRevisionView | null>(null);
  const [csvRevisionQueryError, setCsvRevisionQueryError] = useState<string | null>(null);
  const [evalTarget, setEvalTarget] = useState<"fixture" | "test_service" | "live">("fixture");
  const [confirmRealTarget, setConfirmRealTarget] = useState(false);
  const [automationEntryId, setAutomationEntryId] = useState("");
  const [catalogVersion, setCatalogVersion] = useState("");
  const [modeKey, setModeKey] = useState("");
  const [automationDraftId, setAutomationDraftId] = useState<string | null>(null);
  const [automationDraftRef, setAutomationDraftRef] = useState("");
  const [stepId, setStepId] = useState("");
  const [stepRevision, setStepRevision] = useState("");
  const [automationVersionId, setAutomationVersionId] = useState("");
  const evaluationReadSequence = useRef(0);
  const [evaluationView, setEvaluationView] = useState<AutomationEvaluationView | null>(null);
  const [evaluationQueryError, setEvaluationQueryError] = useState<string | null>(null);

  const [attempt, setAttempt] = useState(0);
  const queryRequest = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: {} }),
    [projectId],
  );
  const automationsRead = useIpcRead(
    transport,
    "SearchAutomations",
    queryRequest,
    decodeAutomations,
    attempt,
  );
  const catalog = automationsRead.state === "ready" ? automationsRead.data : [];
  const selectedVersion = catalog.find(
    (item) => `${item.id}@${String(item.version)}` === catalogVersion,
  );
  const versionRequest = useMemo<GuiQueryInput | null>(
    () =>
      selectedVersion && projectId
        ? {
            project_id: projectId,
            payload: { entry_id: selectedVersion.id, version: selectedVersion.version },
          }
        : null,
    [projectId, selectedVersion],
  );
  const versionRead = useIpcRead(
    transport,
    "GetAutomationVersion",
    versionRequest,
    asRecord,
    attempt,
  );
  const version = versionRead.state === "ready" ? versionRead.data : null;
  const modes = version && Array.isArray(version.modes) ? decodeRecordList(version.modes, []) : [];
  const selectedMode = modes.find((mode) => mode.automation_mode === modeKey) ?? modes[0];
  const workflowVersionId = selectedMode
    ? readOptionalString(selectedMode, "workflow_version_id")
    : null;
  const targetVersionId =
    automationVersionId.trim() || (version ? readString(version, "automation_version_id") : "");
  const targetMode =
    selectedMode && !automationVersionId.trim()
      ? readString(selectedMode, "automation_mode", "replay")
      : modelPolicy === "allowed_bounded"
        ? "supervised"
        : "replay";

  const workflowRequest = useMemo<GuiQueryInput | null>(
    () =>
      workflowVersionId && projectId
        ? { project_id: projectId, payload: { workflow_version_id: workflowVersionId } }
        : null,
    [projectId, workflowVersionId],
  );
  const workflowRead = useIpcRead(transport, "GetWorkflowVersion", workflowRequest, asRecord);
  const workflowDigest =
    workflowRead.state === "ready" ? readString(workflowRead.data, "content_hash") : "";
  const editorSnapshot = JSON.stringify([
    csvContent,
    csvSchemaJson,
    csvParserProfile,
    csvMaxRowsText,
  ]);
  const pristineEditor = useRef(editorSnapshot);
  const restoreContext = JSON.stringify([
    projectId,
    targetVersionId,
    targetMode,
    catalogVersion,
    workflowVersionId,
    sealedRevisionRef.trim(),
    dataRevisionId,
    csvPath,
    editorSnapshot,
  ]);
  const latestRestoreContext = useRef(restoreContext);
  latestRestoreContext.current = restoreContext;
  const restoredReady = restoredData?.context === restoreContext;
  const dataReady =
    restoredReady ||
    (validatedData?.revision === dataRevisionId &&
      validatedData.version === targetVersionId &&
      validatedData.mode === targetMode &&
      importedContent === editorSnapshot);
  const runSource: AutomationRunSource | null =
    dataReady &&
    version &&
    selectedVersion &&
    workflowVersionId &&
    workflowDigest &&
    (targetMode === "replay" || targetMode === "supervised")
      ? {
          id: targetVersionId,
          version: selectedVersion.version,
          digest: readString(version, "content_hash"),
          mode: targetMode,
          dataRevisionRef: restoredReady ? restoredData.revision : dataRevisionId,
          workflowVersionId,
          workflowDigest,
          label: `${workflowLabel(selectedVersion.id)} · v${String(selectedVersion.version)}`,
        }
      : null;

  async function restoreSealedRevision() {
    setRestoreError(null);
    setRestoredData(null);
    if (editorSnapshot !== pristineEditor.current) {
      setRestoreError(
        "Le brouillon CSV a été modifié. Conservez ou enregistrez vos modifications avant de reprendre une révision enregistrée.",
      );
      return;
    }
    if (
      !projectId ||
      !targetVersionId ||
      !sealedRevisionRef.trim() ||
      !selectedVersion ||
      !workflowVersionId ||
      !workflowDigest
    )
      return;
    if (
      version?.automation_version_id !== targetVersionId ||
      selectedMode?.automation_mode !== targetMode
    ) {
      setRestoreError(
        "Choisissez la version publiée et son mode avant de reprendre cette révision.",
      );
      return;
    }
    const context = restoreContext;
    const sequence = ++restoreSequence.current;
    const revisionReadSequence = ++csvRevisionReadSequence.current;
    const revisionId = sealedRevisionRef.trim();
    const stillCurrent = () =>
      sequence === restoreSequence.current &&
      revisionReadSequence === csvRevisionReadSequence.current &&
      latestRestoreContext.current === context;
    setRestoreBusy(true);
    setCsvRevisionView(null);
    try {
      const response = await transport.executeQuery("GetAutomationDataRevision", {
        project_id: projectId,
        payload: { data_revision_id: revisionId },
      });
      const revision = asRecord(response.result);
      const reportId = readOptionalString(revision, "validation_report_id");
      if (
        revision.data_revision_id !== revisionId ||
        !reportId ||
        ![revision.schema_hash, revision.parser_profile_hash, revision.content_hash].every(
          (digest) => typeof digest === "string" && /^sha256:[a-f0-9]{64}$/u.test(digest),
        )
      ) {
        throw new Error(
          "La révision relue ne possède pas de validation scellée et de références de schéma vérifiables.",
        );
      }
      if (!stillCurrent())
        throw new Error(
          "Le contexte ou le brouillon a changé pendant la relecture. Relisez la révision dans le contexte actuel.",
        );
      const report = asRecord(revision.validation_report);
      const binding = asRecord(report.validated_binding);
      if (
        report.schema_version !== 1 ||
        binding.schema_version !== 1 ||
        typeof report.content_hash !== "string" ||
        !/^sha256:[a-f0-9]{64}$/u.test(report.content_hash) ||
        report.evaluation_report_id !== reportId ||
        report.subject_kind !== "automation_data_revision" ||
        report.subject_id !== revisionId ||
        report.result !== "valid" ||
        report.judge_policy !== "deterministic.csv.v1" ||
        binding.automation_version_id !== targetVersionId ||
        binding.automation_mode !== targetMode ||
        binding.model_policy !== "forbidden"
      ) {
        throw new Error(
          "Le rapport lié ne valide pas cette révision pour la version et le mode sélectionnés.",
        );
      }
      if (!stillCurrent())
        throw new Error(
          "Le contexte ou le brouillon a changé pendant la relecture. Relisez la révision dans le contexte actuel.",
        );
      setCsvRevisionView(decodeCsvRevisionView(response.result));
      setRestoredData({ context, revision: revisionId });
    } catch (error) {
      if (sequence === restoreSequence.current) setRestoreError(extractErrorDetails(error).message);
    } finally {
      if (sequence === restoreSequence.current) setRestoreBusy(false);
    }
  }

  const draftRequest = useMemo<GuiQueryInput | null>(
    () =>
      projectId && isValidUuid(automationDraftRef)
        ? {
            project_id: projectId,
            payload: { draft_id: automationDraftRef },
          }
        : null,
    [projectId, automationDraftRef],
  );
  const draftRead = useIpcRead(transport, "GetAutomationDraft", draftRequest, asRecord, attempt);
  const evalDraft =
    draftRead.state === "ready" &&
    draftRead.data.project_id === projectId &&
    draftRead.data.draft_id === automationDraftRef
      ? draftRead.data
      : null;
  const evalId = evalDraft ? readString(evalDraft, "draft_id") : "";
  const evalRevision = evalDraft ? readNumber(evalDraft, "revision") : 0;
  const canEvaluateDraft = Boolean(
    evalId && evalRevision && evalDraft?.state !== "published" && evalDraft?.state !== "discarded",
  );
  const stepRev = Number(stepRevision);
  const hasStep = isValidUuid(stepId) && Number.isSafeInteger(stepRev) && stepRev > 0;
  const projectRead = useIpcRead(
    transport,
    "GetProject",
    projectId ? queryRequest : null,
    decodeCsvSources,
  );
  const projectPaths = projectRead.state === "ready" ? projectRead.data : [];
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useWorkflowCommand(projectId, transport, (operation, receipt) => {
    if (!isSuccessReceiptState(receipt.state)) return;
    if (operation === "ImportAutomationData" || operation === "ValidateAutomationData") {
      setRestoredData(null);
      setRestoreBusy(false);
      ++restoreSequence.current;
    }
    if (operation === "CreateAutomationDraft" && receipt.aggregate_id) {
      setAutomationDraftId(receipt.aggregate_id);
      setAutomationDraftRef(receipt.aggregate_id);
      setAutomationId(receipt.aggregate_id);
    } else if (operation === "PublishAutomationVersion" && publishing.current) {
      setCatalogVersion(`${publishing.current.entry}@${String(publishing.current.version)}`);
      setAutomationVersionId("");
      setModeKey("");
    } else if (operation === "ImportAutomationData") {
      const drId = receipt.result_ref?.startsWith("automation-data:")
        ? receipt.result_ref.slice("automation-data:".length).trim()
        : "";
      if (drId) {
        const wasInline = inlineImport.current;
        const imported = csvPath.trim();
        if (!wasInline && imported) setKnownPaths((paths) => [...new Set([...paths, imported])]);
        setCsvRevisionView(null);
        setDataRevisionId(drId);
        setImportedContent(importingContent.current);
        setValidatedData(null);
        if (wasInline) setParentDataRevisionId(drId);
        setCsvRevisionQueryError(null);
        const readSequence = ++csvRevisionReadSequence.current;
        void transport
          .executeQuery("GetAutomationDataRevision", {
            project_id: projectId,
            payload: { data_revision_id: drId },
          })
          .then((resp) => {
            if (readSequence !== csvRevisionReadSequence.current) return;
            const decoded = decodeCsvRevisionView(resp.result);
            setCsvRevisionView(decoded);
            if (wasInline && decoded.sourceBindingId) {
              setSourceBindingId(decoded.sourceBindingId);
            }
          })
          .catch((err: unknown) => {
            if (readSequence !== csvRevisionReadSequence.current) return;
            setCsvRevisionQueryError(extractErrorDetails(err).message);
          });
      }
    } else if (operation === "ValidateAutomationData" && dataRevisionId) {
      setValidatedData(validating.current);
      const readSequence = ++csvRevisionReadSequence.current;
      void transport
        .executeQuery("GetAutomationDataRevision", {
          project_id: projectId,
          payload: { data_revision_id: dataRevisionId },
        })
        .then((resp) => {
          if (readSequence !== csvRevisionReadSequence.current) return;
          setCsvRevisionView(decodeCsvRevisionView(resp.result));
          setCsvRevisionQueryError(null);
        })
        .catch(() => {
          // Relecture silencieuse optionnelle
        });
    } else if (operation === "EvaluateAutomationDraft") {
      const evalId = receipt.result_ref?.startsWith("automation-evaluation:")
        ? receipt.result_ref.slice("automation-evaluation:".length).trim()
        : "";
      if (evalId) {
        const sequence = ++evaluationReadSequence.current;
        setEvaluationView(null);
        setEvaluationQueryError(null);
        void transport
          .executeQuery("GetAutomationEvaluation", {
            project_id: projectId,
            payload: { evaluation_id: evalId },
          })
          .then((resp) => {
            if (sequence !== evaluationReadSequence.current) return;
            setEvaluationView(decodeAutomationEvaluationView(resp.result));
          })
          .catch((err: unknown) => {
            if (sequence !== evaluationReadSequence.current) return;
            setEvaluationQueryError(extractErrorDetails(err).message);
          });
      }
    }
    refresh();
  });
  const isRealEvalTarget = evalTarget === "live" || evalTarget === "test_service";
  const csvSeparator = csvParserProfile === "csv_semicolon" ? ";" : ",";
  const parsedCsvSchema = useMemo(() => {
    try {
      return { ok: true as const, schema: parseCsvSchemaJson(csvSchemaJson), error: null };
    } catch (err) {
      return { ok: false as const, schema: null, error: extractErrorDetails(err).message };
    }
  }, [csvSchemaJson]);

  const parsedCsv = useMemo(() => {
    try {
      return {
        ok: true as const,
        table: parseCsvText(csvContent, csvSeparator),
        error: null,
      };
    } catch (err) {
      return { ok: false as const, table: null, error: extractErrorDetails(err).message };
    }
  }, [csvContent, csvSeparator]);

  const parsedCsvMaxRows = useMemo<{
    ok: boolean;
    value: number | null;
    error: string | null;
  }>(() => {
    const trimmed = csvMaxRowsText.trim();
    if (!trimmed) {
      return { ok: true, value: parsedCsvSchema.schema?.max_rows ?? null, error: null };
    }
    if (!/^-?\d+$/.test(trimmed)) {
      return {
        ok: false,
        value: null,
        error: "max_rows doit être un entier >= 1 (et <= 10000).",
      };
    }
    const num = Number.parseInt(trimmed, 10);
    if (!Number.isSafeInteger(num) || num < 1 || num > MAX_CSV_EDITOR_ROWS) {
      return {
        ok: false,
        value: null,
        error: `max_rows doit être un entier >= 1 (et <= ${String(MAX_CSV_EDITOR_ROWS)}).`,
      };
    }
    return { ok: true, value: num, error: null };
  }, [csvMaxRowsText, parsedCsvSchema.schema?.max_rows]);

  const csvIssues = useMemo(() => {
    if (!parsedCsv.ok) {
      return [];
    }
    if (!parsedCsvMaxRows.ok) {
      return [
        {
          rowIndex: -1,
          colIndex: -1,
          columnName: "max_rows",
          value: csvMaxRowsText,
          reason: parsedCsvMaxRows.error ?? "max_rows invalide.",
        },
        ...validateCsvTable(parsedCsv.table, parsedCsvSchema.schema, null),
      ];
    }
    return validateCsvTable(parsedCsv.table, parsedCsvSchema.schema, parsedCsvMaxRows.value);
  }, [
    csvMaxRowsText,
    parsedCsv,
    parsedCsvMaxRows.error,
    parsedCsvMaxRows.ok,
    parsedCsvMaxRows.value,
    parsedCsvSchema.schema,
  ]);

  const csvIssueByCell = useMemo(() => {
    const map = new Map<string, string>();
    for (const issue of csvIssues) {
      map.set(`${String(issue.rowIndex)}:${String(issue.colIndex)}`, issue.reason);
    }
    return map;
  }, [csvIssues]);

  const updateCsvCell = useCallback(
    (rowIdx: number, colIdx: number, nextValue: string) => {
      if (!parsedCsv.ok) {
        return;
      }
      ++localFileRead.current;
      const nextRows = parsedCsv.table.rows.map((row, rIdx) =>
        rIdx === rowIdx ? row.map((cell, cIdx) => (cIdx === colIdx ? nextValue : cell)) : row,
      );
      setCsvContent(
        serializeCsvTable({ headers: parsedCsv.table.headers, rows: nextRows }, csvSeparator),
      );
    },
    [csvSeparator, parsedCsv],
  );

  const addCsvRow = useCallback(() => {
    if (!parsedCsv.ok) {
      return;
    }
    ++localFileRead.current;
    const blankRow = parsedCsv.table.headers.map(() => "");
    setCsvContent(
      serializeCsvTable(
        { headers: parsedCsv.table.headers, rows: [...parsedCsv.table.rows, blankRow] },
        csvSeparator,
      ),
    );
  }, [csvSeparator, parsedCsv]);

  const removeCsvRow = useCallback(
    (rowIdx: number) => {
      if (!parsedCsv.ok) {
        return;
      }
      ++localFileRead.current;
      const nextRows = parsedCsv.table.rows.filter((_, idx) => idx !== rowIdx);
      setCsvContent(
        serializeCsvTable({ headers: parsedCsv.table.headers, rows: nextRows }, csvSeparator),
      );
    },
    [csvSeparator, parsedCsv],
  );

  const canImportInlineCsv = Boolean(
    projectId &&
    parsedCsv.ok &&
    parsedCsvSchema.ok &&
    parsedCsvMaxRows.ok &&
    csvIssues.length === 0 &&
    csvContent.trim().length > 0,
  );
  const canValidateCsvRevision = Boolean(
    projectId && dataRevisionId.trim().length > 0 && targetVersionId,
  );
  const commandBusy =
    restoreBusy ||
    cmd.state.kind === "submitting" ||
    cmd.state.kind === "outcome_unknown" ||
    cmd.state.kind === "stale_lineage" ||
    cmd.state.kind === "retryable";

  return (
    <section className="space-subcard" aria-label="Automatisations, données CSV et supervision">
      <h3>Fichiers CSV et évaluation</h3>
      <div className="space-form-grid">
        <SmartField
          label="Version à examiner"
          className="csv-version-picker"
          {...(selectedVersion
            ? {
                description: `${workflowLabel(selectedVersion.id)} · Version ${String(selectedVersion.version)}`,
              }
            : {})}
          options={catalog
            .filter((item) => item.status !== "draft")
            .map((item) => ({
              value: `${item.id}@${String(item.version)}`,
              label: workflowLabel(item.id),
              description: `Version ${String(item.version)} · ${modeBadge(item.mode).label}`,
              keywords: [item.id],
            }))}
          value={catalogVersion}
          loading={automationsRead.state === "loading"}
          emptyMessage="Aucune automatisation publiée disponible."
          clearable
          onValueChange={(value) => {
            setCatalogVersion(value);
            setModeKey("");
            setAutomationVersionId("");
          }}
        />
        {modes.length > 1 ? (
          <SmartField
            label="Mode de la version"
            options={modes.map((mode) => ({
              value: readString(mode, "automation_mode"),
              label: modeBadge(readString(mode, "automation_mode")).label,
            }))}
            value={selectedMode ? readString(selectedMode, "automation_mode") : ""}
            onValueChange={setModeKey}
          />
        ) : null}
      </div>
      {versionRead.state === "error" ? (
        <p className="space-empty-note" role="status">
          Impossible de lire la définition de cette automatisation.
        </p>
      ) : null}
      <details className="q20-tech-details">
        <summary>Reprendre une révision CSV enregistrée</summary>
        <p>
          Relisez sa référence et son rapport de validation dans ce projet. Les lignes CSV restent
          dans le service local ; aucune réimportation ni revalidation n’est lancée.
        </p>
        <label className="space-field">
          <span>Référence de révision CSV enregistrée</span>
          <input
            className="control-input mono"
            value={sealedRevisionRef}
            onChange={(event) => {
              setSealedRevisionRef(event.currentTarget.value);
            }}
          />
        </label>
        <Button
          className="control-button"
          isDisabled={
            commandBusy ||
            !projectId ||
            !selectedVersion ||
            !sealedRevisionRef.trim() ||
            !workflowDigest
          }
          onPress={() => {
            void restoreSealedRevision();
          }}
        >
          {restoreBusy ? "Relecture de la révision…" : "Relire et vérifier la révision"}
        </Button>
        {restoreError ? (
          <p role="alert" data-testid="csv-restore-error">
            {restoreError}
          </p>
        ) : null}
        {restoredReady ? (
          <p role="status" data-testid="csv-restored-revision">
            Révision enregistrée vérifiée pour cette version et ce mode. Vous pouvez préparer
            l’exécution avec la mission et la portée relues.
          </p>
        ) : null}
      </details>
      {workflowVersionId && projectId ? (
        <PublishedWorkflowGraph
          transport={transport}
          projectId={projectId}
          versionId={workflowVersionId}
          title="Étapes de l’automatisation"
        />
      ) : null}

      <div className="space-receipt-card space-mt-3" data-testid="csv-interactive-editor">
        <h4>Vérifier et corriger un CSV</h4>

        <div className="space-form-grid space-mt-2">
          <label className="space-field">
            <span>Charger un fichier CSV local</span>
            <input
              type="file"
              accept=".csv,text/csv"
              className="control-input"
              onChange={(e) => {
                const file = e.currentTarget.files?.[0];
                if (!file) {
                  return;
                }
                const request = ++localFileRead.current;
                setCsvFileReadError(null);
                void file
                  .text()
                  .then((text) => {
                    if (request !== localFileRead.current) return;
                    setCsvContent(text);
                    setSourceBindingId("");
                    setParentDataRevisionId("");
                  })
                  .catch((error: unknown) => {
                    if (request === localFileRead.current)
                      setCsvFileReadError(extractErrorDetails(error).message);
                  });
              }}
            />
          </label>
          <label className="space-field">
            <span>Profil d&apos;analyse CSV</span>
            <select
              className="control-input"
              value={csvParserProfile}
              onChange={(e) => {
                const v = e.currentTarget.value;
                if (v === "rfc4180" || v === "csv_semicolon") {
                  setCsvParserProfile(v);
                }
              }}
            >
              <option value="rfc4180">RFC 4180 (virgule)</option>
              <option value="csv_semicolon">CSV point-virgule (;)</option>
            </select>
          </label>
          <label className="space-field">
            <span>Nombre maximal de lignes</span>
            <input
              type="number"
              min={1}
              max={MAX_CSV_EDITOR_ROWS}
              aria-label="Limite de lignes CSV (max_rows)"
              className="control-input mono"
              value={csvMaxRowsText}
              onChange={(e) => {
                setCsvMaxRowsText(e.currentTarget.value);
              }}
            />
          </label>
        </div>

        {csvFileReadError ? (
          <p className="space-error-box" role="alert">
            {csvFileReadError}
          </p>
        ) : null}
        <label className="space-field space-mt-2">
          <span>Contenu CSV à éditer</span>
          <textarea
            className="control-input mono"
            rows={4}
            placeholder={"id,qty,currency\narticle-1,2,EUR"}
            value={csvContent}
            onChange={(e) => {
              ++localFileRead.current;
              setCsvContent(e.currentTarget.value);
            }}
          />
        </label>

        {!csvContent.trim() ? (
          <p className="space-empty-note">
            Charger un fichier ou coller son contenu pour afficher le tableau.
          </p>
        ) : !parsedCsv.ok ? (
          <div
            className="space-error-box space-mt-2"
            role="alert"
            data-testid="csv-validation-issues"
          >
            <span>Erreur de syntaxe CSV : {parsedCsv.error}</span>
          </div>
        ) : !parsedCsvSchema.ok ? (
          <div
            className="space-error-box space-mt-2"
            role="alert"
            data-testid="csv-validation-issues"
          >
            <span>Schéma CSV invalide : {parsedCsvSchema.error}</span>
          </div>
        ) : (
          <>
            {csvIssues.length > 0 ? (
              <div
                className="space-error-box space-mt-2"
                role="alert"
                data-testid="csv-validation-issues"
              >
                <div>
                  <strong>{String(csvIssues.length)} anomalie(s) CSV détectée(s) :</strong>
                  <ul className="space-list space-mt-1">
                    {csvIssues.map((issue, idx) => (
                      <li
                        key={`${String(issue.rowIndex)}-${String(issue.colIndex)}-${String(idx)}`}
                      >
                        {issue.rowIndex >= 0 ? (
                          <>
                            Ligne {String(issue.rowIndex + 1)}, colonne{" "}
                            <code>{issue.columnName}</code> : {issue.reason}
                          </>
                        ) : (
                          <>
                            En-tête / schéma (<code>{issue.columnName}</code>) : {issue.reason}
                          </>
                        )}
                      </li>
                    ))}
                  </ul>
                </div>
              </div>
            ) : (
              <p className="badge badge-success space-mt-2" role="status">
                Tableau CSV conforme ({String(parsedCsv.table.rows.length)} ligne(s))
              </p>
            )}

            <div className="csv-grid-wrap space-mt-2">
              <table className="csv-grid-table" aria-label="Tableau interactif des lignes CSV">
                <thead>
                  <tr>
                    <th>#</th>
                    {parsedCsv.table.headers.map((header, colIdx) => (
                      <th key={`${header}-${String(colIdx)}`}>{header}</th>
                    ))}
                    <th>Actions</th>
                  </tr>
                </thead>
                <tbody>
                  {parsedCsv.table.rows.map((row, rowIdx) => (
                    <tr key={rowIdx}>
                      <td className="mono">{String(rowIdx + 1)}</td>
                      {parsedCsv.table.headers.map((header, colIdx) => {
                        const cellError = csvIssueByCell.get(`${String(rowIdx)}:${String(colIdx)}`);
                        return (
                          <td key={`${header}-${String(colIdx)}`}>
                            <input
                              aria-label={`Cellule L${String(rowIdx + 1)} ${header}`}
                              className={`control-input mono csv-grid-input${
                                cellError ? " csv-grid-cell-invalid" : ""
                              }`}
                              aria-invalid={cellError ? "true" : undefined}
                              title={cellError}
                              value={row[colIdx] ?? ""}
                              onChange={(e) => {
                                updateCsvCell(rowIdx, colIdx, e.currentTarget.value);
                              }}
                            />
                          </td>
                        );
                      })}
                      <td>
                        <Button
                          className="control-button"
                          onPress={() => {
                            removeCsvRow(rowIdx);
                          }}
                        >
                          Retirer
                        </Button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>

            <div className="space-actions space-mt-2">
              <Button className="control-button" onPress={addCsvRow}>
                Ajouter une ligne CSV
              </Button>
              <Button
                className="control-button"
                onPress={() => {
                  setCsvSchemaJson(JSON.stringify(buildSchemaFromTable(parsedCsv.table), null, 2));
                }}
              >
                Déduire les colonnes du fichier
              </Button>
              <Button
                className="control-button control-button-primary"
                isDisabled={readOnlySession || !canImportInlineCsv || commandBusy}
                onPress={() => {
                  if (!projectId || !canImportInlineCsv) {
                    return;
                  }
                  const importPayload: Record<string, unknown> = {
                    source: { kind: "client_upload_inline", csv_utf8: csvContent },
                    parser_profile: csvParserProfile,
                  };
                  if (parsedCsvMaxRows.ok && parsedCsvMaxRows.value !== null) {
                    importPayload.max_rows = parsedCsvMaxRows.value;
                  }
                  if (csvSchemaJson.trim()) {
                    importPayload.schema_ref = csvSchemaJson.trim();
                  }
                  if (sourceBindingId.trim()) {
                    importPayload.source_binding_id = sourceBindingId.trim();
                  }
                  if (parentDataRevisionId.trim()) {
                    importPayload.parent_data_revision_ref = parentDataRevisionId.trim();
                  }
                  if (correctionProvenance.trim()) {
                    importPayload.correction_provenance_ref = correctionProvenance.trim();
                  }
                  setRestoredData(null);
                  setRestoreBusy(false);
                  ++restoreSequence.current;
                  inlineImport.current = true;
                  importingContent.current = editorSnapshot;
                  void cmd.submit("ImportAutomationData", {
                    projectId,
                    aggregateId: newUuid(),
                    expectedRevision: 0,
                    payload: importPayload,
                  });
                }}
              >
                Enregistrer révision CSV corrigée
              </Button>
            </div>
          </>
        )}

        <details className="q20-tech-details space-mt-2">
          <summary>Options avancées schéma, liaison &amp; lignée CSV</summary>
          <div className="space-form-grid space-mt-2">
            <label className="space-field">
              <span>Provenance de correction</span>
              <input
                className="control-input mono"
                value={correctionProvenance}
                onChange={(e) => {
                  setCorrectionProvenance(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Schéma JSON des colonnes (schema_ref)</span>
              <textarea
                className="control-input mono"
                rows={4}
                value={csvSchemaJson}
                onChange={(e) => {
                  setCsvSchemaJson(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Liaison source (source_binding_id)</span>
              <input
                className="control-input mono"
                value={sourceBindingId}
                onChange={(e) => {
                  setSourceBindingId(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Révision parente (parent_data_revision_ref)</span>
              <input
                className="control-input mono"
                value={parentDataRevisionId}
                onChange={(e) => {
                  setParentDataRevisionId(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Révision de données active (data_revision_id)</span>
              <input
                className="control-input mono"
                value={dataRevisionId}
                onChange={(e) => {
                  setDataRevisionId(e.currentTarget.value);
                }}
              />
            </label>
          </div>
        </details>

        {csvRevisionQueryError ? (
          <p className="badge badge-danger space-mt-2" role="alert">
            Lecture révision CSV impossible : {csvRevisionQueryError}
          </p>
        ) : null}
        {csvRevisionView ? (
          <div
            className="space-receipt-card space-mt-2"
            role="status"
            data-testid="csv-revision-summary"
          >
            <strong>Révision de données enregistrée</strong>{" "}
            <p className="space-mt-2">
              {String(csvRevisionView.rowCount)}{" "}
              {csvRevisionView.rowCount === 1 ? "ligne enregistrée" : "lignes enregistrées"}
            </p>
            <details className="q20-tech-details">
              <summary>Détails de la révision</summary>
              <label className="space-field">
                <span>Référence de la révision CSV</span>
                <input
                  className="control-input mono"
                  value={csvRevisionView.dataRevisionId}
                  readOnly
                  onFocus={(event) => {
                    event.currentTarget.select();
                  }}
                />
              </label>
              <div className="mono space-muted">
                Révision {csvRevisionView.dataRevisionId} · liaison=
                {csvRevisionView.sourceBindingId}
                {csvRevisionView.parentDataRevisionId
                  ? ` · parent=${csvRevisionView.parentDataRevisionId}`
                  : ""}
                {csvRevisionView.correctionProvenanceRef
                  ? ` · provenance=${csvRevisionView.correctionProvenanceRef}`
                  : ""}
                {csvRevisionView.validationReportId
                  ? ` · rapport=${csvRevisionView.validationReportId}`
                  : ""}
              </div>
            </details>
          </div>
        ) : null}
      </div>

      <div className="space-form-grid space-mt-3">
        <SmartField
          label="Fichier CSV du projet"
          options={[...new Set([...projectPaths, ...knownPaths])].map((path) => ({
            value: path,
            label: path,
          }))}
          allowCustomValue
          clearable
          value={csvPath}
          onValueChange={setCsvPath}
          placeholder="data/ventes.csv"
          description="Chemin du fichier dans le projet ou source déjà importée."
        />
        <label className="space-field">
          <span>Cible d&apos;évaluation</span>
          <select
            className="control-input"
            value={evalTarget}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "fixture" || v === "test_service" || v === "live") {
                setEvalTarget(v);
                setConfirmRealTarget(false);
              }
            }}
          >
            <option value="fixture">fixture (dry-run déterministe)</option>
            <option value="test_service">test_service (cible de test réelle)</option>
            <option value="live">live (effets réels explicites)</option>
          </select>
        </label>
      </div>

      {evalId ? (
        <p className="space-muted">
          Brouillon sélectionné ·{" "}
          {workflowLabel(readString(evalDraft ?? {}, "entry_id", "Automatisation"))}
        </p>
      ) : (
        <p className="space-muted">
          Pour évaluer, choisissez un brouillon dans les options avancées.
        </p>
      )}
      {isRealEvalTarget ? (
        <div className="space-warning-box space-mt-2" role="alert">
          <span>
            Attention : la cible <code>{evalTarget}</code> peut exécuter de véritables effets
            externes ; elle n&apos;est pas un dry-run sans effet.
          </span>
          <label className="space-checkbox">
            <input
              type="checkbox"
              checked={confirmRealTarget}
              onChange={(e) => {
                setConfirmRealTarget(e.currentTarget.checked);
              }}
            />
            <span>Confirmer l&apos;évaluation sur cible réelle</span>
          </label>
        </div>
      ) : null}

      <div className="space-actions space-mt-3">
        <Button
          className="control-button"
          isDisabled={readOnlySession || !projectId || !csvPath.trim() || commandBusy}
          onPress={() => {
            if (!projectId) {
              return;
            }
            setRestoredData(null);
            setRestoreBusy(false);
            ++restoreSequence.current;
            inlineImport.current = false;
            importingContent.current = editorSnapshot;
            void cmd.submit("ImportAutomationData", {
              projectId,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: { source: { kind: "project_file", path: csvPath.trim() } },
            });
          }}
        >
          Importer données CSV
        </Button>
        <Button
          className="control-button"
          isDisabled={readOnlySession || !canValidateCsvRevision || commandBusy}
          onPress={() => {
            const targetVer = targetVersionId;
            if (!projectId || !dataRevisionId.trim() || !targetVer) {
              return;
            }
            setRestoredData(null);
            setRestoreBusy(false);
            ++restoreSequence.current;
            validating.current = {
              revision: dataRevisionId,
              version: targetVersionId,
              mode: targetMode,
            };
            void cmd.submit("ValidateAutomationData", {
              projectId,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: {
                data_revision_id: dataRevisionId.trim(),
                automation_version_id: targetVer,
                automation_mode: targetMode,
              },
            });
          }}
        >
          Valider données CSV
        </Button>
        <Button
          className="control-button"
          isDisabled={
            readOnlySession ||
            !projectId ||
            !canEvaluateDraft ||
            commandBusy ||
            (isRealEvalTarget && !confirmRealTarget)
          }
          onPress={() => {
            if (!projectId || !canEvaluateDraft) return;
            void cmd.submit("EvaluateAutomationDraft", {
              projectId,
              aggregateId: evalId,
              expectedRevision: evalRevision,
              payload: {
                ...(dataRevisionId.trim() ? { data_revision_id: dataRevisionId.trim() } : {}),
                target: evalTarget,
                dry_run: !isRealEvalTarget,
                explicit_real_target_confirmed: isRealEvalTarget ? confirmRealTarget : false,
              },
            });
          }}
        >
          {isRealEvalTarget
            ? "Lancer l'évaluation sur cible réelle (effets explicites)"
            : "Lancer l'évaluation dry-run"}
        </Button>
      </div>

      {runSource && projectId ? (
        <WorkflowRunCreateForm
          key={`${runSource.id}/${runSource.dataRevisionRef}`}
          transport={transport}
          projectId={projectId}
          automationSource={runSource}
          onConfirmed={() => {
            setConsultedRun(null);
          }}
          onConsult={setConsultedRun}
        />
      ) : null}
      {consultedRun && projectId ? (
        <WorkflowRunViewer
          transport={transport}
          projectId={projectId}
          runId={consultedRun}
          daemonReady
        />
      ) : null}
      <details className="q20-tech-details">
        <summary>Brouillon, publication et références avancées</summary>
        <p>
          La publication exige une découverte préalable, une validation et une évaluation réussie du
          brouillon.
        </p>
        <label className="space-field">
          Reçu de découverte préalable
          <input
            className="control-input"
            value={discoveryReceipt}
            onChange={(event) => {
              setDiscoveryReceipt(event.currentTarget.value);
            }}
          />
        </label>
        {template === "template.reconcile-csv" ? (
          <div className="space-form-grid">
            <label className="space-field">
              Source CSV gauche
              <input
                className="control-input"
                value={leftSource}
                onChange={(event) => {
                  setLeftSource(event.currentTarget.value);
                }}
                placeholder="ventes.csv"
              />
            </label>
            <label className="space-field">
              Source CSV droite
              <input
                className="control-input"
                value={rightSource}
                onChange={(event) => {
                  setRightSource(event.currentTarget.value);
                }}
                placeholder="factures.csv"
              />
            </label>
            <label className="space-field">
              Colonne de rapprochement
              <input
                className="control-input"
                value={joinKey}
                onChange={(event) => {
                  setJoinKey(event.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              Colonnes à comparer
              <input
                className="control-input"
                value={compareColumns}
                onChange={(event) => {
                  setCompareColumns(event.currentTarget.value);
                }}
              />
            </label>
          </div>
        ) : null}
        <div className="space-form-grid">
          <SmartField
            label="Identifiant du brouillon"
            value={automationEntryId}
            options={Array.from(new Set(catalog.map((item) => item.id)), (id) => ({
              value: id,
              label: workflowLabel(id),
              keywords: [id],
            }))}
            onValueChange={setAutomationEntryId}
            allowCustomValue
            placeholder="auto.rapprochement"
          />
          <SmartField
            label="Brouillon à évaluer ou publier"
            options={
              automationDraftId
                ? [
                    {
                      value: automationDraftId,
                      label: "Brouillon créé ici",
                      keywords: [automationDraftId],
                    },
                  ]
                : []
            }
            value={automationDraftRef}
            onValueChange={setAutomationDraftRef}
            allowCustomValue
            placeholder="Identifiant d’un brouillon existant"
          />
          {draftRead.state === "error" && draftRequest ? (
            <p className="space-muted" role="status">
              Brouillon indisponible dans ce projet.
            </p>
          ) : null}
          <label className="space-field">
            <span>Identifiant de l’étape à accepter</span>
            <input
              className="control-input mono"
              value={stepId}
              onChange={(event) => {
                setStepId(event.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Révision de l’étape</span>
            <input
              type="number"
              min={1}
              className="control-input"
              value={stepRevision}
              onChange={(event) => {
                setStepRevision(event.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Identifiant technique de la version</span>
            <input
              className="control-input mono"
              value={automationVersionId}
              onChange={(event) => {
                setAutomationVersionId(event.currentTarget.value);
              }}
            />
          </label>
        </div>
        <div className="space-actions space-mt-3">
          <Button
            className="control-button"
            isDisabled={readOnlySession || !projectId || !automationEntryId.trim() || commandBusy}
            onPress={() => {
              if (!projectId || !automationEntryId.trim()) {
                return;
              }
              void cmd.submit("CreateAutomationDraft", {
                projectId,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  entry_id: automationEntryId.trim(),
                  origin_kind: "manual",
                  ...(discoveryReceipt.trim()
                    ? { discovery_receipt_id: discoveryReceipt.trim() }
                    : {}),
                  supported_modes: ["replay"],
                  content: JSON.stringify({
                    template_id: template,
                    goal,
                    parameters:
                      template === "template.reconcile-csv" && leftSource && rightSource
                        ? {
                            ...parameters,
                            left_source: leftSource,
                            right_source: rightSource,
                            join_key: joinKey,
                            compare_columns: compareColumns
                              .split(",")
                              .map((column) => column.trim())
                              .filter(Boolean),
                            amount_columns: parameters.amount_columns ?? [],
                            separator: parameters.separator ?? "comma",
                            duplicate_policy: parameters.duplicate_policy ?? "block",
                            max_items: parameters.max_items ?? 100,
                            max_bytes: parameters.max_bytes ?? 1048576,
                          }
                        : parameters,
                  }),
                },
              });
            }}
          >
            Créer brouillon d&apos;automatisation
          </Button>
          <Button
            className="control-button"
            isDisabled={readOnlySession || !projectId || !canEvaluateDraft || commandBusy}
            onPress={() => {
              if (projectId && canEvaluateDraft)
                void cmd.submit("ValidateAutomationDraft", {
                  projectId,
                  aggregateId: evalId,
                  expectedRevision: evalRevision,
                  payload: {},
                });
            }}
          >
            Valider le brouillon d’automatisation
          </Button>
          <Button
            className="control-button"
            isDisabled={readOnlySession || !projectId || !evalId || !evalRevision || commandBusy}
            onPress={() => {
              if (!projectId || !evalId || !evalRevision) return;
              const entry = readString(evalDraft ?? {}, "entry_id");
              const previousVersion = Math.max(
                0,
                ...catalog.filter((row) => row.id === entry).map((row) => row.version),
              );
              publishing.current = { entry, version: previousVersion + 1 };
              void cmd.submit("PublishAutomationVersion", {
                projectId,
                aggregateId: evalId,
                expectedRevision: evalRevision,
                payload: { expected_previous_version: previousVersion },
              });
            }}
          >
            Publier la version
          </Button>
          <Button
            className="control-button"
            isDisabled={readOnlySession || !projectId || !hasStep || commandBusy}
            onPress={() => {
              if (!projectId || !hasStep) return;
              void cmd.submit("AcceptStep", {
                projectId,
                aggregateId: stepId.trim(),
                expectedRevision: stepRev,
                payload: { reason: "AUTOMATION_HUMAN_STEP_REQUIRED résolu par l'utilisateur" },
              });
            }}
          >
            Reprendre après étape humaine
          </Button>
        </div>
      </details>

      {evaluationQueryError ? (
        <p className="badge badge-danger space-mt-2" role="alert">
          Lecture évaluation impossible : {evaluationQueryError}
        </p>
      ) : null}
      {evaluationView ? (
        <div
          className="space-receipt-card space-mt-2"
          role={evaluationView.state === "failed" ? "alert" : "status"}
          data-testid="automation-evaluation-summary"
        >
          <strong>
            {evaluationView.targetCategory === "fixture"
              ? `Évaluation à blanc (${formatEnumLabel(evaluationView.targetCategory)})`
              : `Évaluation sur cible réelle (${formatEnumLabel(evaluationView.targetCategory)} · dry_run=false)`}{" "}
            : {formatEnumLabel(evaluationView.state)}
          </strong>
          <div className="mono space-muted">
            eval={evaluationView.evaluationId} · appels modèle=
            {String(evaluationView.modelDispatchCount)} · refus modèle=
            {String(evaluationView.modelDeniedAttemptCount)}
            {evaluationView.dataRevisionId ? ` · données=${evaluationView.dataRevisionId}` : ""}
          </div>
          {evaluationView.limitations.length > 0 ? (
            <div className="space-muted">{evaluationView.limitations.join(" · ")}</div>
          ) : null}
        </div>
      ) : null}
      <CommandFeedbackBox
        state={cmd.state}
        testId="automation-data-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />
    </section>
  );
}

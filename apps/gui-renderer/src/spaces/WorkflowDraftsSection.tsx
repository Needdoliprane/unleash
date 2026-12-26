// SPDX-License-Identifier: Apache-2.0

import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { CopyPlus, Download } from "lucide-react";
import { useWorkflowCommand } from "../components/workflows/useWorkflowCommand";
import { SmartField } from "../components/SmartField";
import { AiLogicAssistButton } from "../components/ui/AiLogicAssistModal";
import { StructuredDataView } from "../components/ui/StructuredDetailModal";
import {
  buildWorkflowMarkdown,
  downloadMarkdownFile,
  sanitizeFilenameSegment,
} from "../utils/markdownExport";
import { PublishedWorkflowGraph } from "../components/workflows/PublishedWorkflowGraph";
import { VisualWorkflowEditor } from "../components/workflows/VisualWorkflowEditor";
import {
  decodeWorkflowActionCatalogue,
  workflowNodeAt,
} from "../components/workflows/visualWorkflowEditorModel";
import { WorkflowScaleWorkbench } from "../components/workflows/WorkflowScaleWorkbench";
import { WorkflowTierGallery } from "../components/workflows/WorkflowTierGallery";
import {
  buildWorkflowTierSource,
  flattenWorkflowSteps,
  type WorkflowTierPresetSpec,
} from "../components/workflows/workflowTierPresets";
import {
  parseWorkflowSource,
  workflowLabel,
  workflowStateLabel,
} from "../components/workflows/workflowGraphModel";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import { useRuntimeContext } from "../ipc/runtimeContext";
import { formatReadableWorkspaceLabel, formatWorkspaceScopeTooltip } from "../ipc/webBridge";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  RunControlFeedbackBanner,
  type RunControlFeedbackState,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  executeRunControlWithRetry,
  extractErrorDetails,
  formatEnumLabel,
  inspectRunControlReceipt,
  isValidUuid,
  readNumber,
  readOptionalNumber,
  readOptionalString,
  readString,
} from "./shared";

const DEFAULT_WORKFLOW_DRAFT_SOURCE = JSON.stringify(
  {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf.sample",
    version: 1,
    name: "workflow sample",
    description: "workflow sample déterministe sans appel modèle.",
    model_policy: "forbidden",
    bindings: {},
    budget: {
      max_duration_seconds: 60,
      max_step_activations: 1,
      max_llm_calls: 0,
      max_output_tokens: 0,
      max_cost_microusd: 0,
      max_agent_executions: 0,
      max_concurrent_action_executions: 0,
    },
    body: {
      id: "root",
      kind: "fail",
      code: "DONE",
      message: "terminaison bornée",
    },
    completion: {
      success_when: { op: "exists", path: "/results/root/status" },
    },
  },
  null,
  2,
);

type WorkflowCatalogRow = {
  readonly id: string;
  readonly versionId: string;
  readonly version: number;
  readonly status: string;
  readonly digest: string;
};

type RunSummaryRow = {
  readonly runId: string;
  readonly workflowId: string;
  readonly state: string;
  readonly revision: number;
};

type WorkflowValidationDiagnosticView = {
  readonly code: string;
  readonly severity: string;
  readonly pointer: string;
  readonly message: string;
  readonly suggestion: string | null;
};

type WorkflowValidationReportView = {
  readonly validationReportId: string;
  readonly status: "valid" | "invalid" | "unknown";
  readonly normalizedDigest: string | null;
  readonly draftRevision: number | null;
  readonly diagnostics: readonly WorkflowValidationDiagnosticView[];
};

type WorkflowSimulationView = {
  readonly simulationId: string;
  readonly resultStatus: string;
  readonly exploredPathsCount: number;
  readonly maxPaths: number | null;
  readonly fixtureKeys: readonly string[];
  readonly visited: readonly string[];
  readonly unexploredBranches: readonly string[];
  readonly limitations: readonly string[];
};

function decodeWorkflows(value: unknown): WorkflowCatalogRow[] {
  return decodeRecordList(value, ["workflows", "items"]).map((rec, idx) => ({
    id: readString(rec, "workflow_id", readString(rec, "id", `wf-${String(idx)}`)),
    versionId: readString(rec, "workflow_version_id"),
    version: readNumber(rec, "version", 1),
    status: readString(rec, "status", "published"),
    digest: readString(rec, "digest", "—"),
  }));
}

async function workflowPages(
  transport: TransportAdapter,
  request: GuiQueryInput,
  current: () => boolean,
) {
  const reply = await transport.executeQuery("ListWorkflows", request);
  const first = asOptionalRecord(reply.result);
  let cursor = readOptionalString(first ?? {}, "next_cursor");
  if (!cursor || !current()) return reply;
  const items = decodeRecordList(reply.result, ["workflows", "items"]);
  const ids = new Set(items.map((item) => item.workflow_version_id));
  const seen = new Set<string>();
  while (cursor) {
    if (seen.has(cursor)) throw new Error("Page de workflows répétée.");
    seen.add(cursor);
    const page = await transport.executeQuery("ListWorkflows", {
      ...request,
      payload: { ...request.payload, opaque_cursor: cursor },
    });
    if (!current()) return reply;
    for (const entry of decodeRecordList(page.result, ["workflows", "items"])) {
      const id = entry.workflow_version_id;
      if (id && ids.has(id)) continue;
      ids.add(id);
      items.push(entry);
    }
    cursor = readOptionalString(asOptionalRecord(page.result) ?? {}, "next_cursor");
  }
  return { ...reply, result: { items, action_catalogue: first?.action_catalogue } };
}

function decodeDrafts(value: unknown) {
  return {
    workflows: decodeWorkflows(value),
    actionCatalogue: decodeWorkflowActionCatalogue(value),
  };
}

function decodeRuns(value: unknown): RunSummaryRow[] {
  return decodeRecordList(value, ["items", "runs"]).flatMap((rec) => {
    const runId = readOptionalString(rec, "run_id");
    if (!runId) {
      return [];
    }
    return [
      {
        runId,
        workflowId:
          readOptionalString(rec, "workflow_version_id") ??
          readString(rec, "workflow_id", "workflow"),
        state: readString(rec, "state", "prepared"),
        revision: readNumber(rec, "revision", 1),
      },
    ];
  });
}

function decodeWorkflowValidationReport(
  value: unknown,
  fallbackReportId: string,
): WorkflowValidationReportView {
  const rec = asRecord(value);
  const rawStatus = readString(rec, "status", "unknown").toLowerCase();
  const status: WorkflowValidationReportView["status"] =
    rawStatus === "valid" ? "valid" : rawStatus === "invalid" ? "invalid" : "unknown";
  const normalizedDigest = readOptionalString(rec, "normalized_digest");
  const diagnostics = Array.isArray(rec.diagnostics)
    ? rec.diagnostics.flatMap((entry) => {
        const d = asOptionalRecord(entry);
        if (!d) {
          return [];
        }
        return [
          {
            code: readString(d, "code", "DIAGNOSTIC"),
            severity: readString(d, "severity", "error"),
            pointer: readString(d, "pointer", ""),
            message: readString(d, "message", ""),
            suggestion: readOptionalString(d, "suggestion"),
          },
        ];
      })
    : [];
  return {
    validationReportId: readOptionalString(rec, "validation_report_id") ?? fallbackReportId,
    status,
    normalizedDigest,
    draftRevision: readOptionalNumber(rec, "draft_revision"),
    diagnostics,
  };
}

function decodeWorkflowSimulationView(value: unknown, fallbackId: string): WorkflowSimulationView {
  const rec = asRecord(value);
  const steps = asOptionalRecord(rec.trace)?.steps;
  const visited = Array.isArray(steps)
    ? steps.flatMap((step: unknown) => {
        const id = readOptionalString(asOptionalRecord(step) ?? {}, "node_id");
        return id ? [id] : [];
      })
    : [];
  const keys = asOptionalRecord(rec.assumptions)?.fixture_keys;
  const fixtureKeys = Array.isArray(keys)
    ? keys.filter((k: unknown): k is string => typeof k === "string" && k.length > 0)
    : [];
  const unexploredBranches = Array.isArray(rec.unexplored_branches)
    ? rec.unexplored_branches.filter((b): b is string => typeof b === "string")
    : [];
  const limitations = Array.isArray(rec.limitations)
    ? rec.limitations.filter((l): l is string => typeof l === "string" && l.length > 0)
    : [];
  return {
    simulationId: readOptionalString(rec, "simulation_id") ?? fallbackId,
    resultStatus: readString(rec, "result_status", "completed"),
    exploredPathsCount: readNumber(rec, "explored_paths_count", 0),
    maxPaths: readOptionalNumber(rec, "max_paths"),
    fixtureKeys,
    visited,
    unexploredBranches,
    limitations,
  };
}

const INTENT_SUGGESTIONS = [
  "Classer des factures par date",
  "Compter les lignes de chaque tableau",
  "Rapprocher deux exports CSV",
];

type DraftStage = "goal" | "graph" | "review" | "publish";

export function WorkflowDraftsSection({
  transport,
  projectId: activeProject,
  onNavigateRuns,
  onMutation,
  initialIntent,
  intentRequest,
  sourceRef,
  createdDraft,
  onCreatedDraftConsumed,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  onNavigateRuns: () => void;
  onMutation?: () => void;
  initialIntent?: string;
  intentRequest?: number;
  sourceRef?: string;
  createdDraft?: { readonly id: string; readonly source: string; readonly nonce: number };
  onCreatedDraftConsumed?: (nonce: number) => void;
}) {
  const navigationTarget = useContext(NavigationTargetContext);
  const { dataWorkspaceScope, remoteSession } = useRuntimeContext();
  const readOnlySession = remoteSession?.read_only === true;
  const library = useRef<HTMLElement>(null);
  const handledNavigation = useRef<number | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [draftSource, setDraftSource] = useState(DEFAULT_WORKFLOW_DRAFT_SOURCE);
  const [markdownExportFailed, setMarkdownExportFailed] = useState(false);
  const [intent, setIntent] = useState("");
  const [intentSource, setIntentSource] = useState<string | null>(null);
  const [pendingIntent, setPendingIntent] = useState<{
    text: string;
    source: string | null;
  } | null>(null);
  const handledIntent = useRef<string | null>(null);
  const [stage, setStage] = useState<DraftStage>("goal");
  const runControlLockRef = useRef(false);
  const [draftId, setDraftId] = useState(() => newUuid());
  const latestDraftIdRef = useRef(draftId);
  latestDraftIdRef.current = draftId;
  const [draftReadBusy, setDraftReadBusy] = useState(false);
  const [draftReadError, setDraftReadError] = useState<string | null>(null);
  const [conflictedSource, setConflictedSource] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  const [published, setPublished] = useState(false);
  const [libraryFilter, setLibraryFilter] = useState("");
  const [selectedVersion, setSelectedVersion] = useState<{ id: string; visible: boolean } | null>(
    null,
  );
  const expert = useRef<HTMLDetailsElement>(null);
  const sourceEditor = useRef<HTMLTextAreaElement>(null);
  const [draftRevision, setDraftRevision] = useState<number>(0);
  const latestRevisionRef = useRef<number>(0);
  latestRevisionRef.current = draftRevision;
  const draftEpoch = useRef(0);
  const pendingValidateAfterSaveRef = useRef(false);
  const [dryRunVisible, setDryRunVisible] = useState(false);
  const [dryRunMissingProjectError, setDryRunMissingProjectError] = useState<string | null>(null);
  const [selectedEditorPath, setSelectedEditorPath] = useState<string | null>(null);
  const [validationReportId, setValidationReportId] = useState("");
  const [normalizedDigest, setNormalizedDigest] = useState("");
  const [workflowId, setWorkflowId] = useState("wf.sample");
  const [expectedPrevVersion, setExpectedPrevVersion] = useState(0);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [validationReport, setValidationReport] = useState<WorkflowValidationReportView | null>(
    null,
  );
  const [validationReadNotice, setValidationReadNotice] = useState<string | null>(null);
  const [simulationView, setSimulationView] = useState<WorkflowSimulationView | null>(null);
  const [simulationReadError, setSimulationReadError] = useState<string | null>(null);
  const [runControlFeedback, setRunControlFeedback] = useState<RunControlFeedbackState | null>(
    null,
  );
  const [runControlBusy, setRunControlBusy] = useState(false);
  useEffect(() => {
    if (!initialIntent?.trim()) return;
    const key = `${String(intentRequest ?? 0)}:${initialIntent}`;
    if (handledIntent.current === key) return;
    handledIntent.current = key;
    if (draftRevision === 0 && !dirty) {
      setIntent(initialIntent);
      setIntentSource(sourceRef ?? null);
      setStage("goal");
    } else {
      setPendingIntent({ text: initialIntent, source: sourceRef ?? null });
    }
  }, [initialIntent, intentRequest, sourceRef, draftRevision, dirty]);

  const projectReq = useMemo<GuiQueryInput | null>(
    () => (activeProject ? { project_id: activeProject, payload: {} } : null),
    [activeProject],
  );
  const runsReq = useMemo<GuiQueryInput | null>(
    () => (activeProject ? { project_id: activeProject, payload: { page_size: 25 } } : null),
    [activeProject],
  );
  const workflowsRead = useIpcRead(
    transport,
    "ListWorkflows",
    projectReq,
    decodeWorkflows,
    attempt,
    workflowPages,
  );
  useEffect(() => {
    if (
      navigationTarget?.kind !== "workflow" ||
      navigationTarget.projectId !== activeProject ||
      !navigationTarget.id ||
      workflowsRead.state !== "ready"
    )
      return;
    if (handledNavigation.current === navigationTarget.nonce) return;
    const matching = navigationTarget.workflowVersionId
      ? workflowsRead.data.find((row) => row.versionId === navigationTarget.workflowVersionId)
      : workflowsRead.data
          .filter((row) => row.versionId === navigationTarget.id || row.id === navigationTarget.id)
          .sort((left, right) => right.version - left.version)[0];
    if (!matching?.versionId) {
      setSelectedVersion(null);
      return;
    }
    handledNavigation.current = navigationTarget.nonce;
    setLibraryFilter(matching.id);
    setSelectedVersion({ id: matching.versionId, visible: true });
    library.current?.focus();
  }, [navigationTarget, activeProject, workflowsRead]);
  const runsRead = useIpcRead(transport, "ListRuns", runsReq, decodeRuns, attempt);

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const draftsReq = useMemo<GuiQueryInput | null>(
    () =>
      activeProject
        ? { project_id: activeProject, payload: { visibility: "draft", page_size: 50 } }
        : null,
    [activeProject],
  );
  const draftsRead = useIpcRead(
    transport,
    "ListWorkflows",
    draftsReq,
    decodeDrafts,
    attempt,
    workflowPages,
  );
  const actionCatalogue =
    draftsRead.state === "ready"
      ? draftsRead.data.actionCatalogue
      : draftsRead.previousData?.actionCatalogue;
  const clearValidation = () => {
    draftEpoch.current += 1;
    setValidationReport(null);
    setValidationReportId("");
    setNormalizedDigest("");
    setValidationReadNotice(null);
    setSimulationView(null);
    setSimulationReadError(null);
    setDryRunVisible(false);
    setDryRunMissingProjectError(null);
    setPublished(false);
  };

  function resetDraft() {
    setMarkdownExportFailed(false);
    setStage("goal");
    const freshDraftId = newUuid();
    latestDraftIdRef.current = freshDraftId;
    setDraftId(freshDraftId);
    latestRevisionRef.current = 0;
    setDraftRevision(0);
    setDraftSource(DEFAULT_WORKFLOW_DRAFT_SOURCE);
    setWorkflowId("wf.sample");
    setExpectedPrevVersion(0);
    setDirty(false);
    setSelectedEditorPath(null);
    setDraftReadError(null);
    setConflictedSource(null);
    setIntentSource(null);
    pendingValidateAfterSaveRef.current = false;
    clearValidation();
  }

  async function loadDraft(target: string, revision?: number) {
    if (!activeProject || draftReadBusy) return;
    setDraftReadBusy(true);
    ++draftEpoch.current;
    setDraftReadError(null);
    try {
      const { result } = await transport.executeQuery("GetWorkflowDraft", {
        project_id: activeProject,
        payload: { draft_id: target },
      });
      const row = asRecord(result);
      const latestRevision = readOptionalNumber(row, "revision");
      if (
        row.project_id !== activeProject ||
        row.draft_id !== target ||
        latestRevision === null ||
        latestRevision < 1 ||
        (revision !== undefined && latestRevision !== revision) ||
        typeof row.text !== "string"
      ) {
        throw new Error("Le brouillon relu ne correspond pas à la révision demandée.");
      }
      const source = parseWorkflowSource(row.text);
      latestDraftIdRef.current = target;
      setDraftId(target);
      latestRevisionRef.current = latestRevision;
      setDraftRevision(latestRevision);
      setDraftSource(row.text);
      setWorkflowId(readString(source ?? {}, "workflow_id"));
      setExpectedPrevVersion(Math.max(0, readNumber(source ?? {}, "version", 1) - 1));
      setDirty(false);
      setSelectedEditorPath(null);
      clearValidation();
      setStage("graph");
    } catch (error) {
      setDraftReadError(extractErrorDetails(error).message);
    } finally {
      setDraftReadBusy(false);
    }
  }

  const cmd = useWorkflowCommand(
    activeProject,
    transport,
    (op, receipt) => {
      if (op === "DraftWorkflowFromIntent") {
        const currentDraftId = latestDraftIdRef.current;
        if (receipt.aggregate_id === currentDraftId && receipt.new_revision > 0) {
          void loadDraft(currentDraftId, receipt.new_revision);
        } else {
          setDraftReadError("Le reçu ne correspond pas au brouillon demandé.");
        }
      } else if (
        op === "CreateWorkflowDraft" ||
        op === "SaveWorkflowDraft" ||
        op === "NormalizeWorkflowDraft"
      ) {
        const rev = receipt.new_revision > 0 ? receipt.new_revision : 1;
        latestRevisionRef.current = rev;
        setDraftRevision(rev);
        setDirty(false);
        const keepDryRun = pendingValidateAfterSaveRef.current;
        clearValidation();
        if (keepDryRun) setDryRunVisible(true);
        if (op === "NormalizeWorkflowDraft") {
          void loadDraft(latestDraftIdRef.current, rev);
        }
      } else if (op === "ValidateWorkflowDraft") {
        const validationEpoch = ++draftEpoch.current;
        const refId = receipt.result_ref?.startsWith("workflow-validation:")
          ? receipt.result_ref.slice("workflow-validation:".length).trim()
          : "";
        const reportId = isValidUuid(refId)
          ? refId
          : isValidUuid(receipt.aggregate_id)
            ? receipt.aggregate_id
            : "";
        if (reportId) {
          setValidationReportId(reportId);
          setValidationReadNotice(null);
          if (activeProject) {
            void transport
              .executeQuery("GetWorkflowValidation", {
                project_id: activeProject,
                payload: { validation_report_id: reportId },
              })
              .then((resp) => {
                if (draftEpoch.current !== validationEpoch) return;
                const report = asRecord(resp.result);
                if (
                  report.project_id !== activeProject ||
                  report.draft_id !== latestDraftIdRef.current ||
                  report.draft_revision !== latestRevisionRef.current ||
                  report.validation_report_id !== reportId
                ) {
                  throw new Error("Le rapport ne correspond pas à la révision du brouillon.");
                }
                const decoded = decodeWorkflowValidationReport(report, reportId);
                setValidationReport(decoded);
                if (
                  decoded.status === "valid" &&
                  decoded.normalizedDigest &&
                  /^sha256:[0-9a-f]{64}$/.test(decoded.normalizedDigest)
                ) {
                  setNormalizedDigest(decoded.normalizedDigest);
                } else if (decoded.status !== "valid") {
                  setNormalizedDigest("");
                }
              })
              .catch((err: unknown) => {
                if (draftEpoch.current !== validationEpoch) return;
                setValidationReadNotice(
                  `Impossible de lire le rapport de validation. ${extractErrorDetails(err).message}`,
                );
              });
          }
        }
      } else if (op === "SimulateWorkflow") {
        const simulationEpoch = ++draftEpoch.current;
        setSimulationView(null);
        const simId = receipt.result_ref?.startsWith("workflow-simulation:")
          ? receipt.result_ref.slice("workflow-simulation:".length).trim()
          : "";
        setSimulationReadError(null);
        const currentDraftId = latestDraftIdRef.current;
        if (activeProject && (simId || currentDraftId)) {
          void transport
            .executeQuery("GetWorkflowSimulation", {
              project_id: activeProject,
              payload: simId ? { simulation_id: simId } : { draft_id: currentDraftId },
            })
            .then((resp) => {
              if (draftEpoch.current === simulationEpoch) {
                setSimulationView(
                  decodeWorkflowSimulationView(resp.result, simId || currentDraftId),
                );
              }
            })
            .catch((err: unknown) => {
              const msg = extractErrorDetails(err).message;
              if (draftEpoch.current === simulationEpoch) setSimulationReadError(msg);
            });
        }
      } else if (op === "PublishWorkflowVersion") {
        setPublished(true);
        onMutation?.();
      }
      refresh();
    },
    (op, details) => {
      if (op === "SaveWorkflowDraft" && details.code === "RevisionConflict") {
        setConflictedSource(draftSource);
        setDraftReadError(
          "Le brouillon a changé depuis votre ouverture. Relisez sa version enregistrée avant de sauvegarder. Vos modifications locales sont conservées ci-dessous.",
        );
      }
    },
  );

  const runs = useMemo(() => (runsRead.state === "ready" ? runsRead.data : []), [runsRead]);
  const selectedRun = useMemo(() => {
    if (selectedRunId) {
      const found = runs.find((r) => r.runId === selectedRunId);
      if (found) {
        return found;
      }
    }
    return runs[0] ?? null;
  }, [runs, selectedRunId]);

  const sendRunControlWithRetry = useCallback(
    async (op: "PauseRun" | "ResumeRun" | "CancelRun", targetRun: RunSummaryRow) => {
      if (!activeProject || runControlLockRef.current) {
        return;
      }
      runControlLockRef.current = true;
      setRunControlBusy(true);
      try {
        await executeRunControlWithRetry(transport, {
          op,
          projectId: activeProject,
          runId: targetRun.runId,
          initialRevision: targetRun.revision,
          reason:
            op === "CancelRun"
              ? "Annulation demandée depuis Workflows"
              : op === "PauseRun"
                ? "Pause demandée depuis Workflows"
                : "Reprise demandée depuis Workflows",
          setFeedback: setRunControlFeedback,
          onSuccess: () => {
            refresh();
            onMutation?.();
          },
        });
      } finally {
        runControlLockRef.current = false;
        setRunControlBusy(false);
      }
    },
    [onMutation, activeProject, refresh, transport],
  );

  const validationFailed = validationReport !== null && validationReport.status !== "valid";
  const validationPassed =
    !dirty &&
    validationReport?.draftRevision === draftRevision &&
    validationReport.status === "valid" &&
    validationReport.validationReportId === validationReportId.trim() &&
    (!validationReport.normalizedDigest ||
      validationReport.normalizedDigest === normalizedDigest.trim());
  const canPublish =
    !readOnlySession &&
    Boolean(activeProject) &&
    draftRevision > 0 &&
    !dirty &&
    !validationFailed &&
    validationPassed &&
    isValidUuid(validationReportId) &&
    /^sha256:[0-9a-f]{64}$/.test(normalizedDigest.trim()) &&
    workflowId.trim().length > 0;

  const definition = useMemo(() => parseWorkflowSource(draftSource), [draftSource]);
  const workflowRows =
    workflowsRead.state === "ready" ? workflowsRead.data : (workflowsRead.previousData ?? []);
  const draftRows =
    draftsRead.state === "ready"
      ? draftsRead.data.workflows.filter((wf) => wf.status === "draft" && isValidUuid(wf.versionId))
      : [];
  const selectedPublished = workflowRows.find((wf) => wf.versionId === selectedVersion?.id);
  const catalogReady = !activeProject || workflowsRead.state === "ready";
  const blockingCommand =
    cmd.state.kind === "submitting" ||
    cmd.state.kind === "outcome_unknown" ||
    cmd.state.kind === "stale_lineage" ||
    cmd.state.kind === "retryable";
  const canCreateIntent = Boolean(
    !readOnlySession &&
    activeProject &&
    intent.trim() &&
    !draftReadBusy &&
    !blockingCommand &&
    draftRevision === 0,
  );

  const updateSource = (source: string) => {
    const parsed = parseWorkflowSource(source);
    if (
      parsed &&
      typeof parsed.workflow_id === "string" &&
      parsed.workflow_id.length > 0 &&
      (!definition ||
        parsed.workflow_id !== definition.workflow_id ||
        parsed.version !== definition.version)
    ) {
      setWorkflowId(parsed.workflow_id);
      setExpectedPrevVersion(Math.max(0, readNumber(parsed, "version", 1) - 1));
    }
    setDraftSource(source);
    setDirty(true);
    clearValidation();
  };

  const handledCreatedNonceRef = useRef<number | null>(null);
  useEffect(() => {
    if (createdDraft && createdDraft.nonce !== handledCreatedNonceRef.current) {
      const source = parseWorkflowSource(createdDraft.source);
      handledCreatedNonceRef.current = createdDraft.nonce;
      latestDraftIdRef.current = createdDraft.id;
      setDraftId(createdDraft.id);
      setDraftSource(createdDraft.source);
      setWorkflowId(readString(source ?? {}, "workflow_id", "wf.sample"));
      setExpectedPrevVersion(Math.max(0, readNumber(source ?? {}, "version", 1) - 1));
      latestRevisionRef.current = 1;
      setDraftRevision(1);
      setDirty(false);
      setSelectedEditorPath(null);
      clearValidation();
      setStage("graph");
      setAttempt((n) => n + 1);
      onCreatedDraftConsumed?.(createdDraft.nonce);
    }
  }, [createdDraft, onCreatedDraftConsumed]);

  function activateDraftSource(
    nextSource: string,
    options?: { readonly validateOnCreate?: boolean },
  ) {
    const parsed = parseWorkflowSource(nextSource);
    const nextWorkflowId = readString(parsed ?? {}, "workflow_id", "wf.sample");
    const publishedVersion = workflowRows
      .filter((row) => row.id === nextWorkflowId)
      .reduce((max, row) => Math.max(max, row.version), 0);
    const catalogKnown =
      workflowsRead.state === "ready" ||
      (workflowsRead.state === "loading" && workflowsRead.previousData !== undefined);
    const effectiveSource =
      parsed && catalogKnown && readNumber(parsed, "version", 1) !== publishedVersion + 1
        ? JSON.stringify({ ...parsed, version: publishedVersion + 1 }, null, 2)
        : nextSource;
    const freshDraftId = newUuid();
    latestDraftIdRef.current = freshDraftId;
    setDraftId(freshDraftId);
    setDraftSource(effectiveSource);
    setWorkflowId(nextWorkflowId);
    setExpectedPrevVersion(publishedVersion);
    latestRevisionRef.current = 0;
    setDraftRevision(0);
    setDirty(!activeProject);
    setSelectedEditorPath(null);
    setDraftReadError(null);
    setConflictedSource(null);
    clearValidation();
    setStage("graph");
    if (activeProject && !blockingCommand && !draftReadBusy) {
      const validateOnCreate = Boolean(options?.validateOnCreate);
      pendingValidateAfterSaveRef.current = validateOnCreate;
      if (validateOnCreate) setDryRunVisible(true);
      void cmd
        .submit("CreateWorkflowDraft", {
          projectId: activeProject,
          aggregateId: freshDraftId,
          expectedRevision: 0,
          payload: { source: { kind: "text", text: effectiveSource } },
        })
        .then((created) => {
          pendingValidateAfterSaveRef.current = false;
          if (!created || !validateOnCreate) return;
          void cmd.submit("ValidateWorkflowDraft", {
            projectId: activeProject,
            aggregateId: newUuid(),
            expectedRevision: 0,
            payload: {
              draft_id: freshDraftId,
              draft_revision: latestRevisionRef.current,
              catalogue_snapshot_ref: null,
            },
          });
        });
    }
  }

  function loadTierPreset(preset: WorkflowTierPresetSpec) {
    const nextSource = buildWorkflowTierSource(preset);
    activateDraftSource(nextSource);
  }

  function handleImportWorkflowJson(formattedJson: string) {
    activateDraftSource(formattedJson, { validateOnCreate: true });
  }

  async function persistDraftSource(
    targetProjectId: string,
    options?: { readonly validateAfterSave?: boolean },
  ) {
    const targetDraftId = latestDraftIdRef.current;
    const keepDryRun = Boolean(options?.validateAfterSave);
    if (latestRevisionRef.current < 1) {
      pendingValidateAfterSaveRef.current = keepDryRun;
      const saved = await cmd.submit("CreateWorkflowDraft", {
        projectId: targetProjectId,
        aggregateId: targetDraftId,
        expectedRevision: 0,
        payload: { source: { kind: "text", text: draftSource } },
      });
      pendingValidateAfterSaveRef.current = false;
      return saved;
    }
    if (dirty) {
      pendingValidateAfterSaveRef.current = keepDryRun;
      const saved = await cmd.submit("SaveWorkflowDraft", {
        projectId: targetProjectId,
        aggregateId: targetDraftId,
        expectedRevision: latestRevisionRef.current,
        payload: { text: draftSource },
      });
      pendingValidateAfterSaveRef.current = false;
      return saved;
    }
    return true;
  }

  async function handleDryRun() {
    if (!activeProject) {
      setDryRunMissingProjectError(
        "Sélectionnez un projet pour exécuter la simulation Dry-Run côté service.",
      );
      return;
    }
    if (blockingCommand || draftReadBusy) return;
    setDryRunMissingProjectError(null);
    setDryRunVisible(true);
    const saved = await persistDraftSource(activeProject, { validateAfterSave: true });
    if (!saved) return;
    await cmd.submit("ValidateWorkflowDraft", {
      projectId: activeProject,
      aggregateId: newUuid(),
      expectedRevision: 0,
      payload: {
        draft_id: latestDraftIdRef.current,
        draft_revision: latestRevisionRef.current,
        catalogue_snapshot_ref: null,
      },
    });
  }

  function exportDraftMarkdown() {
    const title = readString(definition ?? {}, "name", workflowLabel(workflowId));
    const description = readOptionalString(definition ?? {}, "description");
    const policy = readOptionalString(definition ?? {}, "model_policy");
    const steps = flattenWorkflowSteps(definition).map(({ id, label, kind, summary }) => ({
      id,
      label,
      kind,
      detail: summary,
    }));
    const md = buildWorkflowMarkdown({
      name: title,
      description,
      modelPolicy: policy,
      steps,
      sourceJson: draftSource,
    });
    const started = downloadMarkdownFile(
      `unleash-workflow-${sanitizeFilenameSegment(title, "brouillon")}.md`,
      md,
    );
    setMarkdownExportFailed(!started);
  }

  function duplicateCurrentDraft() {
    if (!activeProject || blockingCommand || draftReadBusy) return;
    let nextSource = draftSource;
    if (definition) {
      const baseName = readString(definition, "name", "Workflow");
      const suffix = " (copie)";
      const copyName =
        Array.from(baseName)
          .slice(0, 256 - suffix.length)
          .join("") + suffix;
      const stem = sanitizeFilenameSegment(baseName, "").replace(/-+$/u, "").replace(/-/g, ".");
      const slug = stem ? `${stem}.copie` : "copie";
      nextSource = JSON.stringify(
        {
          ...definition,
          workflow_id: `wf.${slug}`,
          name: copyName,
          version: 1,
        },
        null,
        2,
      );
    }
    activateDraftSource(nextSource);
  }

  const currentModelPolicy = readOptionalString(definition ?? {}, "model_policy") ?? "forbidden";
  const workflowWorkspaceLabel = dataWorkspaceScope
    ? formatReadableWorkspaceLabel(dataWorkspaceScope.label, dataWorkspaceScope.slug)
    : null;
  const workflowWorkspaceTooltip = dataWorkspaceScope
    ? formatWorkspaceScopeTooltip(dataWorkspaceScope)
    : null;
  const assistErrorSummary =
    validationReport && validationReport.diagnostics.length > 0
      ? validationReport.diagnostics.map((d) => d.message).join(" · ")
      : (draftReadError ??
        (definition === null
          ? "La définition JSON du workflow contient une erreur de syntaxe."
          : "Vérifiez la cohérence des étapes, de la politique IA et du budget borné."));

  function openEditor(nodeId?: string) {
    if (!expert.current) return;
    expert.current.open = true;
    const field = sourceEditor.current;
    field?.focus();
    if (field && nodeId) {
      const match = field.value.indexOf(JSON.stringify(nodeId));
      if (match >= 0) field.setSelectionRange(match, match + nodeId.length + 2);
    }
  }

  return (
    <section
      className="panel-card space-panel workflow-draft-panel"
      aria-label="Brouillons, validation et publication"
    >
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Créer un workflow</h3>
          {draftRevision > 0 ? (
            <p className="space-subtitle">
              {readString(definition ?? {}, "name", workflowLabel(workflowId))}
            </p>
          ) : null}
        </div>
        <div className="header-meta">
          <Button
            className="control-button"
            data-testid={`workflow-draft-duplicate-${draftId}`}
            isDisabled={
              readOnlySession || !activeProject || draftReadBusy || blockingCommand || !catalogReady
            }
            onPress={duplicateCurrentDraft}
          >
            <CopyPlus size={14} strokeWidth={1.85} aria-hidden="true" />
            <span>Dupliquer</span>
          </Button>
          <Button
            className="control-button"
            data-testid="workflow-export-markdown"
            onPress={exportDraftMarkdown}
          >
            <Download size={14} strokeWidth={1.85} aria-hidden="true" />
            <span>Exporter .md</span>
          </Button>
          <AiLogicAssistButton
            transport={transport}
            projectId={activeProject}
            domain="workflow"
            errorSummary={assistErrorSummary}
            currentValue={draftSource}
            modelPolicy={currentModelPolicy}
            compact
            onApplyProposal={
              readOnlySession
                ? undefined
                : (nextValue) => {
                    updateSource(nextValue);
                    setStage("graph");
                  }
            }
          />
          {draftRevision > 0 || draftReadError ? (
            <Button
              className="control-button"
              isDisabled={readOnlySession || draftReadBusy || blockingCommand}
              onPress={resetDraft}
            >
              Nouveau brouillon
            </Button>
          ) : null}
        </div>
      </div>
      {markdownExportFailed ? (
        <p className="space-error-box" role="alert">
          Le dernier téléchargement Markdown a échoué. Réessayez.
        </p>
      ) : null}
      <ol className="workflow-stages" aria-label="Étapes de création">
        {(
          [
            ["goal", "Objectif et données"],
            ["graph", "Étapes sur le graphe"],
            ["review", "Vérification"],
            ["publish", "Lancer"],
          ] as const
        ).map(([id, label]) => (
          <li key={id} aria-current={stage === id ? "step" : undefined}>
            {label}
          </li>
        ))}
      </ol>
      {workflowWorkspaceLabel && workflowWorkspaceTooltip ? (
        <div
          className="space-subtitle"
          data-testid="workflow-workspace-scope-badge"
          title={workflowWorkspaceTooltip}
        >
          <span className="badge">Workspace : {workflowWorkspaceLabel}</span>{" "}
          <span>{workflowWorkspaceTooltip}</span>
        </div>
      ) : null}
      {!activeProject ? (
        <p className="space-empty-note">
          Choisissez un projet dans la barre du haut pour enregistrer un brouillon.
        </p>
      ) : null}
      {pendingIntent ? (
        <div className="space-receipt-card" role="status">
          <p>
            Une réponse est prête à devenir un workflow.{" "}
            {dirty
              ? "Enregistrez vos modifications actuelles pour ouvrir le nouveau brouillon."
              : "Votre brouillon actuel reste enregistré."}
          </p>
          <Button
            className="control-button"
            isDisabled={readOnlySession || dirty || draftReadBusy || blockingCommand}
            onPress={() => {
              resetDraft();
              setIntent(pendingIntent.text);
              setIntentSource(pendingIntent.source);
              setPendingIntent(null);
            }}
          >
            Utiliser la réponse pour un nouveau brouillon
          </Button>
        </div>
      ) : null}
      {stage === "goal" ? (
        <div className="space-stack">
          <WorkflowTierGallery
            onLoadPreset={loadTierPreset}
            disabled={readOnlySession || draftReadBusy || blockingCommand || !catalogReady}
            activeWorkflowId={workflowId}
          />
          <form
            className="workflow-intent"
            onSubmit={(event) => {
              event.preventDefault();
              if (!canCreateIntent || !activeProject) return;
              void cmd.submit("DraftWorkflowFromIntent", {
                projectId: activeProject,
                aggregateId: draftId,
                payload: {
                  intent_text: intent.trim(),
                  target_workflow_id: `wf.intent.${draftId}`,
                },
              });
            }}
          >
            {intentSource ? (
              <details className="q20-tech-details">
                <summary>Intention issue d’une réponse assistant</summary>
                <p>
                  Message source · <code>{intentSource}</code>
                </p>
              </details>
            ) : null}
            <label className="space-field">
              <span>Que voulez-vous automatiser ?</span>
              <textarea
                className="control-input"
                rows={3}
                value={intent}
                placeholder="Décrivez le résultat attendu et les données de départ…"
                onChange={(event) => {
                  setIntent(event.currentTarget.value);
                }}
              />
            </label>
            <div
              className="workflow-intent-suggestions"
              role="group"
              aria-label="Exemples d’objectifs"
            >
              {INTENT_SUGGESTIONS.map((suggestion) => (
                <Button
                  key={suggestion}
                  className="control-button"
                  type="button"
                  onPress={() => {
                    setIntent(suggestion);
                  }}
                >
                  {suggestion}
                </Button>
              ))}
            </div>
            <Button
              className="control-button control-button-primary"
              type="submit"
              isDisabled={!canCreateIntent}
              isPending={draftReadBusy || cmd.state.kind === "submitting"}
            >
              Créer le brouillon
            </Button>
          </form>
        </div>
      ) : (
        <>
          <details className="q20-tech-details wf-tier-switcher">
            <summary>Charger un autre modèle prêt à l’emploi (4 paliers)</summary>
            <WorkflowTierGallery
              onLoadPreset={loadTierPreset}
              disabled={readOnlySession || draftReadBusy || blockingCommand || !catalogReady}
              activeWorkflowId={workflowId}
            />
          </details>
          <VisualWorkflowEditor
            key={draftId}
            source={draftSource}
            onSourceChange={updateSource}
            transport={transport}
            projectId={activeProject}
            actionCatalogue={actionCatalogue ?? []}
            disabled={readOnlySession || draftReadBusy || blockingCommand || stage !== "graph"}
            validated={validationPassed}
            selectedPath={selectedEditorPath}
            onSelectedPathChange={setSelectedEditorPath}
            onOpenAdvanced={() => {
              openEditor();
            }}
          />
          {definition ? (
            <WorkflowScaleWorkbench
              definition={definition}
              sourceText={draftSource}
              onUpdateDocument={(nextDoc) => {
                // Inserting or moving a sibling can change the selected node's JSON pointer.
                if (selectedEditorPath && selectedEditorPath !== "/body") {
                  const selectedId = workflowNodeAt(definition, selectedEditorPath)?.id;
                  const matches = flattenWorkflowSteps(nextDoc).filter(
                    (step) => step.id === selectedId,
                  );
                  setSelectedEditorPath(matches.length === 1 ? (matches[0]?.path ?? null) : null);
                }
                updateSource(JSON.stringify(nextDoc, null, 2));
              }}
              onCloneWorkflow={duplicateCurrentDraft}
              onImportWorkflowJson={handleImportWorkflowJson}
              onDryRun={() => {
                void handleDryRun();
              }}
              onSelectStepOnGraph={(path) => {
                setSelectedEditorPath(path);
              }}
              dryRunReport={
                validationReport
                  ? {
                      status: validationReport.status === "valid" ? "valid" : "invalid",
                      validationReportId: validationReport.validationReportId,
                      normalizedDigest: validationReport.normalizedDigest,
                      diagnostics: validationReport.diagnostics,
                    }
                  : null
              }
              dryRunPending={blockingCommand}
              dryRunVisible={dryRunVisible}
              validationStatusLabel={
                validationPassed
                  ? "Validé"
                  : validationFailed
                    ? "Correctifs requis"
                    : dirty
                      ? "Modifié (à revalider)"
                      : "À vérifier"
              }
              disabled={readOnlySession || draftReadBusy || blockingCommand || stage !== "graph"}
              canEditProject={Boolean(activeProject) && !readOnlySession}
              catalogReady={catalogReady}
            />
          ) : null}
          {dryRunMissingProjectError ? (
            <p className="space-error-box" role="alert">
              {dryRunMissingProjectError}
            </p>
          ) : null}
          {stage === "graph" ? (
            <div className="space-actions workflow-draft-title-row">
              {typeof definition?.name === "string" ? (
                <label className="space-field">
                  <span>Titre du workflow</span>
                  <input
                    className="control-input"
                    value={definition.name}
                    disabled={readOnlySession || blockingCommand}
                    onChange={(event) => {
                      updateSource(
                        JSON.stringify({ ...definition, name: event.currentTarget.value }, null, 2),
                      );
                    }}
                  />
                </label>
              ) : null}
              <Button
                className="control-button control-button-primary"
                isDisabled={
                  blockingCommand || conflictedSource !== null || (dirty && readOnlySession)
                }
                onPress={() => {
                  if (dirty && activeProject) {
                    void persistDraftSource(activeProject).then((saved) => {
                      if (saved) setStage("review");
                    });
                  } else {
                    setStage("review");
                  }
                }}
              >
                Continuer vers la vérification
              </Button>
            </div>
          ) : null}
          {stage === "review" || stage === "publish" ? (
            <div className="space-actions">
              <Button
                className="control-button"
                onPress={() => {
                  setStage("graph");
                }}
              >
                Revoir les étapes
              </Button>
              {stage === "review" ? (
                <Button
                  className="control-button"
                  isDisabled={!canPublish || blockingCommand || draftReadBusy}
                  onPress={() => {
                    setStage("publish");
                  }}
                >
                  Continuer vers la publication
                </Button>
              ) : null}
              {published ? (
                <Button className="control-button control-button-primary" onPress={onNavigateRuns}>
                  Voir les exécutions
                </Button>
              ) : null}
            </div>
          ) : null}
        </>
      )}
      {draftReadError ? (
        <p role="alert" className="space-error-box">
          {draftReadError}
        </p>
      ) : null}
      {conflictedSource !== null ? (
        <div className="space-error-box">
          <Button
            className="control-button"
            isDisabled={draftReadBusy || blockingCommand}
            onPress={() => {
              void loadDraft(draftId);
            }}
          >
            Relire la version enregistrée
          </Button>
          <StructuredDataView
            title="Mes modifications avant le conflit"
            diff={{
              before: draftSource,
              after: conflictedSource,
              beforeLabel: "Version enregistrée",
              afterLabel: "Modifications locales",
            }}
            data={conflictedSource}
            rawLabel="Source technique"
            compact
          />
          {!dirty ? (
            <Button
              className="control-button"
              onPress={() => {
                setConflictedSource(null);
              }}
            >
              J’ai conservé mes modifications
            </Button>
          ) : null}
        </div>
      ) : null}
      {draftRows.length > 0 ? (
        <SmartField
          label="Ouvrir un brouillon enregistré"
          value={draftRevision > 0 ? draftId : ""}
          options={draftRows.map((wf, index) => ({
            value: wf.versionId,
            label:
              isValidUuid(wf.id) || wf.id.startsWith("wf.intent.")
                ? `Brouillon de workflow ${String(index + 1)}`
                : workflowLabel(wf.id),
            description: `Révision ${String(wf.version)}`,
            keywords: [wf.id, wf.versionId],
          }))}
          disabled={draftReadBusy || blockingCommand || dirty}
          onValueChange={(selectedId) => {
            if (selectedId) void loadDraft(selectedId);
          }}
        />
      ) : null}
      {draftRevision > 0 && stage !== "graph" ? (
        <div className="space-actions workflow-draft-checks">
          {" "}
          <Button
            className={
              stage === "review" ? "control-button control-button-primary" : "control-button"
            }
            isDisabled={
              readOnlySession ||
              !activeProject ||
              draftRevision < 1 ||
              dirty ||
              draftReadBusy ||
              blockingCommand
            }
            onPress={() => {
              if (!activeProject || draftRevision < 1 || dirty) {
                return;
              }
              void cmd.submit("ValidateWorkflowDraft", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  draft_id: draftId,
                  draft_revision: draftRevision,
                  catalogue_snapshot_ref: null,
                },
              });
            }}
          >
            Valider brouillon
          </Button>
          <Button
            className="control-button"
            isDisabled={
              readOnlySession ||
              !activeProject ||
              blockingCommand ||
              draftReadBusy ||
              draftRevision < 1 ||
              !isValidUuid(validationReportId) ||
              validationFailed ||
              !validationPassed
            }
            onPress={() => {
              if (!activeProject || draftRevision < 1 || !isValidUuid(validationReportId)) {
                return;
              }
              void cmd.submit("SimulateWorkflow", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  draft_id: draftId,
                  validation_report_id: validationReportId.trim(),
                  scenario_name: "default",
                  seed: 42,
                  max_paths: 8,
                  fixtures: { results: { root: { status: "ok" } } },
                },
              });
            }}
          >
            Simuler (fixtures)
          </Button>
          <Button
            className={
              stage === "publish" ? "control-button control-button-primary" : "control-button"
            }
            isDisabled={!canPublish || blockingCommand || draftReadBusy}
            onPress={() => {
              if (!activeProject || !canPublish) {
                return;
              }
              void cmd.submit("PublishWorkflowVersion", {
                projectId: activeProject,
                aggregateId: draftId,
                expectedRevision: draftRevision,
                payload: {
                  draft_id: draftId,
                  draft_revision: draftRevision,
                  validation_report_id: validationReportId.trim(),
                  normalized_digest: normalizedDigest.trim(),
                  workflow_id: workflowId.trim(),
                  expected_previous_version: expectedPrevVersion,
                },
              });
            }}
          >
            Publier version
          </Button>
        </div>
      ) : null}

      {validationReport ? (
        <div
          className={
            validationReport.status === "valid"
              ? "space-receipt-card space-mt-2"
              : "space-error-box space-mt-2"
          }
          role={validationReport.status === "valid" ? "status" : "alert"}
          data-testid="workflow-validation-report"
        >
          <div>
            <strong>
              Rapport de validation :{" "}
              {validationReport.status === "valid" ? "Valide" : "Invalide (publication bloquée)"}
            </strong>
            <details className="q20-tech-details">
              <summary>Détails du rapport</summary>
              <p className="mono space-muted">{validationReport.validationReportId}</p>
              {validationReport.normalizedDigest ? (
                <p className="mono space-muted">{validationReport.normalizedDigest}</p>
              ) : null}
            </details>
            {validationReport.diagnostics.length > 0 ? (
              <ul className="space-list space-mt-1">
                {validationReport.diagnostics.map((diag, idx) => (
                  <li key={`${diag.code}-${String(idx)}`}>
                    <strong>{diag.message}</strong>
                    {diag.suggestion ? <p>{diag.suggestion}</p> : null}
                    <details>
                      <summary>Détail technique du diagnostic</summary>
                      <code>
                        [{diag.severity}] {diag.code} {diag.pointer}
                      </code>
                    </details>
                  </li>
                ))}
              </ul>
            ) : null}
          </div>
        </div>
      ) : null}

      {validationReadNotice ? (
        <p className="badge badge-attention space-mt-2" role="status">
          {validationReadNotice}
        </p>
      ) : null}

      {simulationReadError ? (
        <p className="badge badge-danger space-mt-2" role="alert">
          Lecture simulation impossible : {simulationReadError}
        </p>
      ) : null}

      {simulationView ? (
        <div
          className="space-receipt-card space-mt-2"
          role="status"
          data-testid="workflow-simulation-summary"
        >
          <strong>
            Simulation déterministe :{" "}
            {simulationView.resultStatus === "bounded_partial"
              ? "Partielle"
              : formatEnumLabel(simulationView.resultStatus)}
          </strong>
          <div>
            Chemins explorés · {String(simulationView.exploredPathsCount)}
            {simulationView.maxPaths !== null ? " sur " + String(simulationView.maxPaths) : ""}
          </div>
          {simulationView.fixtureKeys.length > 0 ? (
            <div>Données de test · {simulationView.fixtureKeys.join(" · ")}</div>
          ) : null}
          {simulationView.visited.length > 0 ? (
            <div>Étapes simulées · {simulationView.visited.join(" · ")}</div>
          ) : null}
          {simulationView.unexploredBranches.length > 0 ? (
            <div>Branches non explorées · {simulationView.unexploredBranches.join(" · ")}</div>
          ) : null}
          {simulationView.limitations.length > 0 ? (
            <div className="space-muted">{simulationView.limitations.join(" · ")}</div>
          ) : null}
        </div>
      ) : null}

      <details className="q20-tech-details workflow-editor" ref={expert}>
        <summary>Édition avancée et contrôle des exécutions</summary>
        {runs.length > 0 ? (
          <SmartField
            label="Exécution à contrôler"
            value={selectedRun?.runId ?? ""}
            options={runs.map((run, index) => ({
              value: run.runId,
              label: `Exécution ${String(index + 1)} · ${workflowStateLabel(run.state)}`,
              description: isValidUuid(run.workflowId) ? undefined : workflowLabel(run.workflowId),
              keywords: [run.runId, run.workflowId],
            }))}
            onValueChange={setSelectedRunId}
          />
        ) : null}
        <label className="space-field space-mt-3">
          <span>Définition du workflow (révision {String(draftRevision)})</span>
          <textarea
            className="control-input mono"
            ref={sourceEditor}
            rows={8}
            value={draftSource}
            disabled={readOnlySession || draftReadBusy || blockingCommand}
            onChange={(e) => {
              updateSource(e.currentTarget.value);
            }}
          />
        </label>

        <div className="space-form-grid">
          <SmartField
            label="Identifiant workflow à publier"
            options={Array.from(new Set(workflowRows.map((wf) => wf.id)), (id) => ({
              value: id,
              label: id,
            }))}
            value={workflowId}
            onValueChange={setWorkflowId}
            allowCustomValue
          />
          <label className="space-field">
            <span>Référence du rapport de validation</span>
            <input
              className="control-input mono"
              value={validationReportId}
              placeholder="Rempli automatiquement après validation"
              onChange={(e) => {
                setValidationReportId(e.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Empreinte de validation</span>
            <input
              className="control-input mono"
              value={normalizedDigest}
              placeholder="Remplie automatiquement après validation"
              onChange={(e) => {
                setNormalizedDigest(e.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Version précédente attendue</span>
            <input
              type="number"
              min={0}
              className="control-input mono"
              value={expectedPrevVersion}
              onChange={(e) => {
                setExpectedPrevVersion(Number(e.currentTarget.value) || 0);
              }}
            />
          </label>
        </div>

        <div className="space-actions space-mt-2">
          <Button
            className="control-button control-button-primary"
            isDisabled={
              readOnlySession ||
              !activeProject ||
              blockingCommand ||
              draftReadBusy ||
              draftRevision > 0
            }
            onPress={() => {
              if (!activeProject) {
                return;
              }
              void cmd.submit("CreateWorkflowDraft", {
                projectId: activeProject,
                aggregateId: draftId,
                expectedRevision: 0,
                payload: { source: { kind: "text", text: draftSource } },
              });
            }}
          >
            Créer un brouillon workflow
          </Button>
          <Button
            className="control-button"
            isDisabled={
              readOnlySession ||
              !activeProject ||
              draftRevision < 1 ||
              blockingCommand ||
              draftReadBusy ||
              conflictedSource !== null
            }
            onPress={() => {
              if (!activeProject || draftRevision < 1) {
                return;
              }
              void cmd.submit("SaveWorkflowDraft", {
                projectId: activeProject,
                aggregateId: draftId,
                expectedRevision: draftRevision,
                payload: { text: draftSource },
              });
            }}
          >
            Sauvegarder brouillon
          </Button>
          <Button
            className="control-button"
            isDisabled={
              readOnlySession ||
              !activeProject ||
              draftRevision < 1 ||
              blockingCommand ||
              draftReadBusy
            }
            onPress={() => {
              if (!activeProject || draftRevision < 1) {
                return;
              }
              void cmd.submit("NormalizeWorkflowDraft", {
                projectId: activeProject,
                aggregateId: draftId,
                expectedRevision: draftRevision,
                payload: {},
              });
            }}
          >
            Normaliser le brouillon
          </Button>
          <Button
            className="control-button"
            isDisabled={readOnlySession || !activeProject || !selectedRun || runControlBusy}
            onPress={() => {
              if (!activeProject || !selectedRun) {
                return;
              }
              void sendRunControlWithRetry("PauseRun", selectedRun);
            }}
          >
            Mettre en pause
          </Button>
          <Button
            className="control-button"
            isDisabled={readOnlySession || !activeProject || !selectedRun || runControlBusy}
            onPress={() => {
              if (!activeProject || !selectedRun) {
                return;
              }
              void sendRunControlWithRetry("ResumeRun", selectedRun);
            }}
          >
            Reprendre l’exécution
          </Button>
          <Button
            className="control-button"
            isDisabled={readOnlySession || !activeProject || !selectedRun || runControlBusy}
            onPress={() => {
              if (!activeProject || !selectedRun) {
                return;
              }
              void sendRunControlWithRetry("CancelRun", selectedRun);
            }}
          >
            Annuler l’exécution
          </Button>
        </div>
      </details>

      {activeProject ? (
        <section
          ref={library}
          tabIndex={-1}
          className="workflow-catalog"
          aria-label="Versions publiées"
        >
          <div className="panel-header">
            <h4>Versions publiées</h4>
            {navigationTarget?.kind === "workflow" &&
            navigationTarget.projectId === activeProject &&
            Boolean(navigationTarget.workflowVersionId || navigationTarget.id) &&
            workflowsRead.state === "ready" &&
            !selectedVersion &&
            !(navigationTarget.workflowVersionId
              ? workflowsRead.data.some((wf) => wf.versionId === navigationTarget.workflowVersionId)
              : workflowsRead.data.some(
                  (wf) => wf.versionId === navigationTarget.id || wf.id === navigationTarget.id,
                )) ? (
              <p className="space-muted" role="status">
                La version demandée ne figure pas dans le catalogue.
              </p>
            ) : null}
            <Button className="control-button" onPress={refresh}>
              Actualiser workflows
            </Button>
          </div>
          <label className="space-field">
            Rechercher une version publiée
            <input
              className="control-input"
              type="search"
              value={libraryFilter}
              onChange={(event) => {
                setLibraryFilter(event.currentTarget.value);
              }}
              placeholder="Nom ou référence du workflow"
            />
          </label>
          <QueryStateView
            reading={workflowsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune version publiée dans ce projet."
            onRetry={refresh}
          >
            {(workflows) => {
              const needle = libraryFilter.trim().toLocaleLowerCase();
              const filtered = workflows.filter((wf) =>
                `${workflowLabel(wf.id)} ${wf.id} ${String(wf.version)}`
                  .toLocaleLowerCase()
                  .includes(needle),
              );
              if (filtered.length === 0) {
                return (
                  <p className="space-muted" role="status">
                    Aucune version publiée ne correspond à ce filtre.
                  </p>
                );
              }
              return (
                <ul className="space-list workflow-catalog-list">
                  {filtered.map((wf) => {
                    const isIntentRef = /^wf\.intent\./u.test(wf.id);
                    const displayTitle = isValidUuid(wf.id)
                      ? "Workflow publié"
                      : workflowLabel(wf.id);
                    return (
                      <li key={`${wf.id}-${String(wf.version)}`} className="space-list-row">
                        <strong title={wf.id}>
                          {displayTitle} · v{String(wf.version)}
                        </strong>
                        {isIntentRef ? (
                          <span className="space-muted" title={wf.id}>
                            Référence {wf.id.slice(-8)}
                          </span>
                        ) : null}
                        <span className="badge">{workflowStateLabel(wf.status)}</span>
                        {wf.versionId ? (
                          <Button
                            className="control-button"
                            aria-pressed={
                              selectedVersion?.id === wf.versionId && selectedVersion.visible
                            }
                            onPress={() => {
                              if (
                                navigationTarget?.kind === "workflow" &&
                                navigationTarget.projectId === activeProject
                              ) {
                                handledNavigation.current = navigationTarget.nonce;
                              }
                              setSelectedVersion((current) => ({
                                id: wf.versionId,
                                visible: current?.id === wf.versionId ? !current.visible : true,
                              }));
                            }}
                          >
                            {selectedVersion?.id === wf.versionId && selectedVersion.visible
                              ? "Masquer le graphe"
                              : "Voir le graphe"}
                          </Button>
                        ) : null}
                      </li>
                    );
                  })}
                </ul>
              );
            }}
          </QueryStateView>
          {selectedPublished && selectedVersion ? (
            <div hidden={!selectedVersion.visible}>
              <PublishedWorkflowGraph
                transport={transport}
                projectId={activeProject}
                versionId={selectedPublished.versionId}
                digest={selectedPublished.digest}
              />
            </div>
          ) : null}
        </section>
      ) : null}

      <RunControlFeedbackBanner
        feedback={runControlFeedback}
        testId="run-control-feedback"
        onInspectReceipt={() => {
          if (runControlFeedback?.kind === "outcome_unknown") {
            void inspectRunControlReceipt(transport, runControlFeedback, setRunControlFeedback);
          }
        }}
      />

      <CommandFeedbackBox
        state={cmd.state}
        testId="workflows-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />

      <ParityOperationDrawer
        spaceId="workflows"
        transport={transport}
        projectId={activeProject}
        defaultAggregateId={draftId}
      />
    </section>
  );
}

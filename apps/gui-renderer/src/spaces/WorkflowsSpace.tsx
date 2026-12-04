// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { TimelinePanel } from "../components/TimelinePanel";
import { WorkflowRunPanel } from "../components/WorkflowRunPanel";
import type {
  CommandReceipt,
  GuiQueryInput,
  TimelineEventItem,
  TransportAdapter,
} from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { AutomationsSpace } from "./AutomationsSpace";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  SpaceSubNav,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  extractErrorDetails,
  formatEnumLabel,
  isValidUuid,
  readNumber,
  readOptionalNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

const DEFAULT_WORKFLOW_DRAFT_SOURCE = JSON.stringify(
  {
    schema_version: "unleash.workflow.v1.1",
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
  readonly unexploredBranches: readonly string[];
  readonly limitations: readonly string[];
};

function decodeWorkflows(value: unknown): WorkflowCatalogRow[] {
  return decodeRecordList(value, ["workflows", "items"]).map((rec, idx) => ({
    id: readString(rec, "workflow_id", readString(rec, "id", `wf-${String(idx)}`)),
    version: readNumber(rec, "version", 1),
    status: readString(rec, "status", "published"),
    digest: readString(rec, "digest", "—"),
  }));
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
    unexploredBranches,
    limitations,
  };
}

function WorkflowDraftsSection({
  transport,
  onMutation,
}: {
  transport: TransportAdapter;
  onMutation?: () => void;
}) {
  const [attempt, setAttempt] = useState(0);
  const [draftSource, setDraftSource] = useState(DEFAULT_WORKFLOW_DRAFT_SOURCE);
  const [draftId] = useState(() => newUuid());
  const [draftRevision, setDraftRevision] = useState<number>(0);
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
  const [runControlFeedback, setRunControlFeedback] = useState<{
    readonly kind: "pending" | "success" | "error";
    readonly message: string;
  } | null>(null);
  const [runControlBusy, setRunControlBusy] = useState(false);

  const projectsDir = useProjectDirectory(transport, null, attempt);
  const projectReq = useMemo<GuiQueryInput | null>(
    () =>
      projectsDir.selectedProjectId
        ? { project_id: projectsDir.selectedProjectId, payload: {} }
        : null,
    [projectsDir.selectedProjectId],
  );
  const runsReq = useMemo<GuiQueryInput | null>(
    () =>
      projectsDir.selectedProjectId
        ? { project_id: projectsDir.selectedProjectId, payload: { page_size: 25 } }
        : null,
    [projectsDir.selectedProjectId],
  );
  const workflowsRead = useIpcRead(
    transport,
    "ListWorkflows",
    projectReq,
    decodeWorkflows,
    attempt,
  );
  const runsRead = useIpcRead(transport, "ListRuns", runsReq, decodeRuns, attempt);

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(
    transport,
    (op, receipt) => {
      if (
        op === "CreateWorkflowDraft" ||
        op === "SaveWorkflowDraft" ||
        op === "NormalizeWorkflowDraft"
      ) {
        const rev = receipt.new_revision > 0 ? receipt.new_revision : 1;
        setDraftRevision(rev);
        setValidationReport(null);
        setValidationReadNotice(null);
        setSimulationView(null);
        if (op === "NormalizeWorkflowDraft" && projectsDir.selectedProjectId) {
          void transport
            .executeQuery("GetWorkflowDraft", {
              project_id: projectsDir.selectedProjectId,
              payload: { draft_id: draftId },
            })
            .then((resp) => {
              const rec = asRecord(resp.result);
              const nextRev = readOptionalNumber(rec, "revision");
              if (nextRev !== null && nextRev > 0) {
                setDraftRevision(nextRev);
              }
              const nextText =
                readOptionalString(rec, "text_utf8") ?? readOptionalString(rec, "text");
              if (nextText) {
                setDraftSource(nextText);
              }
            })
            .catch(() => {
              // Lecture post-normalisation facultative
            });
        }
      } else if (op === "ValidateWorkflowDraft") {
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
          if (projectsDir.selectedProjectId) {
            void transport
              .executeQuery("GetWorkflowValidation", {
                project_id: projectsDir.selectedProjectId,
                payload: { validation_report_id: reportId },
              })
              .then((resp) => {
                const decoded = decodeWorkflowValidationReport(resp.result, reportId);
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
                const msg = extractErrorDetails(err).message;
                if (!msg.includes("non stubbée")) {
                  setValidationReadNotice(
                    `Rapport enregistré (${reportId}), relecture détaillée indisponible : ${msg}`,
                  );
                }
              });
          }
        }
      } else if (op === "SimulateWorkflow") {
        const simId = receipt.result_ref?.startsWith("workflow-simulation:")
          ? receipt.result_ref.slice("workflow-simulation:".length).trim()
          : "";
        setSimulationReadError(null);
        if (projectsDir.selectedProjectId && (simId || draftId)) {
          void transport
            .executeQuery("GetWorkflowSimulation", {
              project_id: projectsDir.selectedProjectId,
              payload: simId ? { simulation_id: simId } : { draft_id: draftId },
            })
            .then((resp) => {
              setSimulationView(decodeWorkflowSimulationView(resp.result, simId || draftId));
            })
            .catch((err: unknown) => {
              const msg = extractErrorDetails(err).message;
              if (!msg.includes("non stubbée")) {
                setSimulationReadError(msg);
              }
            });
        }
      } else if (op === "PublishWorkflowVersion") {
        onMutation?.();
      }
      refresh();
    },
    (op, details) => {
      if (
        op === "SaveWorkflowDraft" &&
        details.code === "RevisionConflict" &&
        projectsDir.selectedProjectId
      ) {
        void transport
          .executeQuery("GetWorkflowDraft", {
            project_id: projectsDir.selectedProjectId,
            payload: { draft_id: draftId },
          })
          .then((resp) => {
            const rec = asRecord(resp.result);
            const rev = readOptionalNumber(rec, "revision");
            if (rev !== null && rev > 0) {
              setDraftRevision(rev);
            }
          })
          .catch(() => {});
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
      if (!projectsDir.selectedProjectId || runControlBusy) {
        return;
      }
      const projId = projectsDir.selectedProjectId;
      setRunControlBusy(true);
      setRunControlFeedback({
        kind: "pending",
        message: `${op} en cours sur ${targetRun.runId}…`,
      });
      try {
        let nextRev = targetRun.revision;
        for (let attemptIdx = 0; attemptIdx < 12; attemptIdx += 1) {
          try {
            const runSnap = await transport.executeQuery("GetRun", {
              project_id: projId,
              payload: { run_id: targetRun.runId },
            });
            const snapRec = asRecord(runSnap.result);
            const latestRev = readOptionalNumber(snapRec, "revision");
            if (latestRev !== null && latestRev > 0) {
              nextRev = latestRev;
            }
          } catch {
            // Repli sur la révision déjà connue ou extraite du conflit
          }

          try {
            const receipt = await transport.submitCommand(op, {
              project_id: projId,
              aggregate_id: targetRun.runId,
              expected_revision: nextRev,
              command_id: newUuid(),
              payload:
                op === "CancelRun"
                  ? {
                      reason: "Annulation demandée depuis Workflows",
                      reconcile_immediately: true,
                    }
                  : {
                      reason:
                        op === "PauseRun"
                          ? "Pause demandée depuis Workflows"
                          : "Reprise demandée depuis Workflows",
                    },
            });
            if (receipt.state === "rejected" || receipt.state === "blocked") {
              setRunControlFeedback({
                kind: "error",
                message: `${op} non appliqué (${formatEnumLabel(receipt.state)}).`,
              });
              return;
            }
            setRunControlFeedback({
              kind: "success",
              message: `${op} confirmé sur ${targetRun.runId} (rév ${String(receipt.new_revision)}).`,
            });
            refresh();
            onMutation?.();
            return;
          } catch (err) {
            const details = extractErrorDetails(err);
            if (details.code === "RevisionConflict" && attemptIdx < 11) {
              nextRev += 1;
              continue;
            }
            setRunControlFeedback({
              kind: "error",
              message: details.message,
            });
            return;
          }
        }
        setRunControlFeedback({
          kind: "error",
          message:
            "Le run a progressé plus vite que 12 tentatives consécutives ; réessayez ou annulez.",
        });
      } finally {
        setRunControlBusy(false);
      }
    },
    [onMutation, projectsDir.selectedProjectId, refresh, runControlBusy, transport],
  );

  const activeProject = projectsDir.selectedProjectId;
  const validationFailed = validationReport !== null && validationReport.status !== "valid";
  const canPublish =
    Boolean(activeProject) &&
    draftRevision > 0 &&
    !validationFailed &&
    isValidUuid(validationReportId) &&
    /^sha256:[0-9a-f]{64}$/.test(normalizedDigest.trim()) &&
    workflowId.trim().length > 0;

  return (
    <section className="panel-card space-panel" aria-label="Brouillons, validation et publication">
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Brouillons, normalisation, validation &amp; publication</h3>
          <p className="space-subtitle">
            Les brouillons restent non exécutables jusqu&apos;à validation et publication
            versionnée.
          </p>
        </div>
        <div className="header-meta">
          {projectsDir.projects.length > 0 ? (
            <select
              aria-label="Projet actif"
              className="control-input"
              value={activeProject ?? ""}
              onChange={(e) => {
                projectsDir.setSelectedProjectId(e.currentTarget.value);
              }}
            >
              {projectsDir.projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          ) : null}
          <Button className="control-button" onPress={refresh}>
            Actualiser workflows
          </Button>
        </div>
      </div>

      {activeProject ? (
        <QueryStateView
          reading={workflowsRead}
          emptyCheck={(items) => items.length === 0}
          emptyLabel="Aucun workflow publié dans ce projet."
          onRetry={refresh}
        >
          {(workflows) => (
            <ul className="space-list">
              {workflows.map((wf) => (
                <li key={`${wf.id}-${String(wf.version)}`} className="space-list-row">
                  <div>
                    <strong className="mono">
                      {wf.id}@{String(wf.version)}
                    </strong>
                    <div className="mono space-muted">{wf.digest}</div>
                  </div>
                  <span className="badge badge-success">{wf.status}</span>
                </li>
              ))}
            </ul>
          )}
        </QueryStateView>
      ) : (
        <p className="space-empty-note">
          Sélectionnez ou créez un projet pour gérer ses workflows.
        </p>
      )}

      {runs.length > 0 ? (
        <div className="space-mt-2">
          <label className="space-field">
            <span>Run actif pour contrôle (Pause / Reprise / Annulation)</span>
            <select
              className="control-input mono"
              value={selectedRun?.runId ?? ""}
              onChange={(e) => {
                setSelectedRunId(e.currentTarget.value);
              }}
            >
              {runs.map((r) => (
                <option key={r.runId} value={r.runId}>
                  {r.workflowId} · {r.runId} · {formatEnumLabel(r.state)} (rév {String(r.revision)})
                </option>
              ))}
            </select>
          </label>
        </div>
      ) : null}

      <label className="space-field space-mt-3">
        <span>
          Définition JSON AST workflow (<code>unleash.workflow.v1.1</code> · brouillon{" "}
          <code className="mono">{draftId}</code> · rév {String(draftRevision)})
        </span>
        <textarea
          className="control-input mono"
          rows={8}
          value={draftSource}
          onChange={(e) => {
            setDraftSource(e.currentTarget.value);
            setValidationReport(null);
            setValidationReadNotice(null);
            setSimulationView(null);
          }}
        />
      </label>

      <div className="space-form-grid">
        <label className="space-field">
          <span>Identifiant workflow à publier</span>
          <input
            className="control-input mono"
            value={workflowId}
            onChange={(e) => {
              setWorkflowId(e.currentTarget.value);
            }}
          />
        </label>
        <label className="space-field">
          <span>ID rapport de validation (UUID)</span>
          <input
            className="control-input mono"
            value={validationReportId}
            placeholder="00000000-0000-4000-8000-..."
            onChange={(e) => {
              setValidationReportId(e.currentTarget.value);
            }}
          />
        </label>
        <label className="space-field">
          <span>Digest normalisé (sha256:…)</span>
          <input
            className="control-input mono"
            value={normalizedDigest}
            placeholder="sha256:..."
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
          isDisabled={!activeProject}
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
          isDisabled={!activeProject || draftRevision < 1}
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
          isDisabled={!activeProject || draftRevision < 1}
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
          Normaliser AST
        </Button>
        <Button
          className="control-button"
          isDisabled={!activeProject || draftRevision < 1}
          onPress={() => {
            if (!activeProject || draftRevision < 1) {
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
            !activeProject ||
            draftRevision < 1 ||
            !isValidUuid(validationReportId) ||
            validationFailed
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
          className="control-button"
          isDisabled={!canPublish}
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
        <Button
          className="control-button"
          isDisabled={!activeProject || !selectedRun || runControlBusy}
          onPress={() => {
            if (!activeProject || !selectedRun) {
              return;
            }
            void sendRunControlWithRetry("PauseRun", selectedRun);
          }}
        >
          Pause Run
        </Button>
        <Button
          className="control-button"
          isDisabled={!activeProject || !selectedRun || runControlBusy}
          onPress={() => {
            if (!activeProject || !selectedRun) {
              return;
            }
            void sendRunControlWithRetry("ResumeRun", selectedRun);
          }}
        >
          Reprendre Run
        </Button>
        <Button
          className="control-button"
          isDisabled={!activeProject || !selectedRun || runControlBusy}
          onPress={() => {
            if (!activeProject || !selectedRun) {
              return;
            }
            void sendRunControlWithRetry("CancelRun", selectedRun);
          }}
        >
          Annuler Run
        </Button>
      </div>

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
            <div className="mono space-muted">
              rapport={validationReport.validationReportId}
              {validationReport.normalizedDigest
                ? ` · digest=${validationReport.normalizedDigest}`
                : ""}
            </div>
            {validationReport.diagnostics.length > 0 ? (
              <ul className="space-list space-mt-1">
                {validationReport.diagnostics.map((diag, idx) => (
                  <li key={`${diag.code}-${String(idx)}`}>
                    <span className="mono">
                      [{diag.severity}] {diag.code}
                      {diag.pointer ? ` (${diag.pointer})` : ""}
                    </span>{" "}
                    : {diag.message}
                    {diag.suggestion ? ` — Suggestion : ${diag.suggestion}` : ""}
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
            Simulation déterministe : {formatEnumLabel(simulationView.resultStatus)} (
            {String(simulationView.exploredPathsCount)} chemin(s) exploré(s))
          </strong>
          {simulationView.limitations.length > 0 ? (
            <div className="space-muted">{simulationView.limitations.join(" · ")}</div>
          ) : null}
        </div>
      ) : null}

      {runControlFeedback ? (
        <div
          className={
            runControlFeedback.kind === "error"
              ? "space-error-box space-mt-2"
              : "space-receipt-card space-mt-2"
          }
          role={runControlFeedback.kind === "error" ? "alert" : "status"}
          data-testid="run-control-feedback"
        >
          <span>{runControlFeedback.message}</span>
        </div>
      ) : null}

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

export function WorkflowsSpace({
  transport,
  demoMode = false,
  daemonReady = true,
  connectionStatus = "connected",
  totalEvents = 1000,
  laggingCount = 0,
  selectedEventId = null,
  onSelectEvent,
  onApplied,
  onMutation,
}: {
  transport: TransportAdapter;
  demoMode?: boolean;
  daemonReady?: boolean;
  connectionStatus?: "connected" | "daemon non prêt" | "disconnected" | "connecting";
  totalEvents?: number;
  laggingCount?: number | null;
  selectedEventId?: string | null;
  onSelectEvent?: (item: TimelineEventItem) => void;
  onApplied?: (receipt: CommandReceipt) => void;
  onMutation?: () => void;
}) {
  const headingId = useId();
  const [subView, setSubView] = useState<"runs" | "drafts" | "automations" | "timeline">("runs");
  const [attempt, setAttempt] = useState(0);
  const projectsDir = useProjectDirectory(
    transport,
    null,
    attempt,
    daemonReady && (subView === "automations" || subView === "timeline"),
  );

  return (
    <section className="space-stack" aria-labelledby={headingId}>
      <div className="panel-card space-subnav-bar">
        <h2 id={headingId} className="sr-only">
          Espace Workflows et Procédures
        </h2>
        <SpaceSubNav
          label="Sous-vues de Workflows"
          activeId={subView}
          onChange={(id) => {
            if (id === "runs" || id === "drafts" || id === "automations" || id === "timeline") {
              setSubView(id);
            }
          }}
          items={[
            { id: "runs", label: "Exécutions (Runs)" },
            { id: "drafts", label: "Brouillons & Validation" },
            { id: "automations", label: "Automatisations & démarrage guidé" },
            { id: "timeline", label: "Timeline workflow" },
          ]}
        />
      </div>

      {subView === "runs" ? (
        <WorkflowRunPanel
          transport={transport}
          daemonReady={daemonReady}
          {...(onMutation ? { onMutation } : {})}
        />
      ) : null}
      {subView === "drafts" ? (
        <WorkflowDraftsSection transport={transport} {...(onMutation ? { onMutation } : {})} />
      ) : null}
      {subView === "automations" ? (
        <AutomationsSpace
          transport={transport}
          projectId={projectsDir.selectedProjectId}
          onApplied={(receipt) => {
            setAttempt((n) => n + 1);
            onApplied?.(receipt);
          }}
          onNavigateWorkflows={() => {
            setSubView("runs");
          }}
        />
      ) : null}
      {subView === "timeline" ? (
        <TimelinePanel
          transport={transport}
          demoMode={demoMode}
          enabled={daemonReady}
          connectionStatus={connectionStatus}
          projectId={projectsDir.selectedProjectId}
          totalEvents={totalEvents}
          laggingCount={laggingCount}
          selectedEventId={selectedEventId}
          onSelectEvent={(item) => {
            onSelectEvent?.(item);
          }}
          refreshSignal={attempt}
        />
      ) : null}
    </section>
  );
}

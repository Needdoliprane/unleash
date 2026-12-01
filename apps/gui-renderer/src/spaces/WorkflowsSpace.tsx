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
  decodeRecordList,
  isValidUuid,
  readNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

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
        workflowId: readString(rec, "workflow_id", "workflow"),
        state: readString(rec, "state", "prepared"),
        revision: readNumber(rec, "revision", 1),
      },
    ];
  });
}

function WorkflowDraftsSection({ transport }: { transport: TransportAdapter }) {
  const [attempt, setAttempt] = useState(0);
  const [draftSource, setDraftSource] = useState("workflow sample {\n  step validate {}\n}");
  const [draftId] = useState(() => newUuid());
  const [draftRevision, setDraftRevision] = useState<number>(0);
  const [validationReportId, setValidationReportId] = useState("");
  const [normalizedDigest, setNormalizedDigest] = useState("");
  const [workflowId, setWorkflowId] = useState("wf.sample");
  const [expectedPrevVersion, setExpectedPrevVersion] = useState(0);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);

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
  const cmd = useSpaceCommand(transport, (op, receipt) => {
    if (op === "CreateWorkflowDraft" || op === "SaveWorkflowDraft") {
      setDraftRevision(receipt.new_revision > 0 ? receipt.new_revision : 1);
    } else if (op === "ValidateWorkflowDraft" && isValidUuid(receipt.aggregate_id)) {
      setValidationReportId(receipt.aggregate_id);
    }
    refresh();
  });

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

  const activeProject = projectsDir.selectedProjectId;
  const canPublish =
    Boolean(activeProject) &&
    draftRevision > 0 &&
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
            <span>Run actif pour action PauseRun</span>
            <select
              className="control-input mono"
              value={selectedRun?.runId ?? ""}
              onChange={(e) => {
                setSelectedRunId(e.currentTarget.value);
              }}
            >
              {runs.map((r) => (
                <option key={r.runId} value={r.runId}>
                  {r.workflowId} · {r.state} (rev {String(r.revision)})
                </option>
              ))}
            </select>
          </label>
        </div>
      ) : null}

      <label className="space-field space-mt-3">
        <span>
          Source DSL WORKFLOW (draft=<code className="mono">{draftId}</code> · rev=
          {String(draftRevision)})
        </span>
        <textarea
          className="control-input mono"
          rows={4}
          value={draftSource}
          onChange={(e) => {
            setDraftSource(e.currentTarget.value);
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
          isDisabled={!activeProject || draftRevision < 1}
          onPress={() => {
            if (!activeProject || draftRevision < 1) {
              return;
            }
            void cmd.submit("SimulateWorkflow", {
              projectId: activeProject,
              aggregateId: draftId,
              expectedRevision: draftRevision,
              payload: { seed: 42 },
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
          isDisabled={!activeProject || !selectedRun}
          onPress={() => {
            if (!activeProject || !selectedRun) {
              return;
            }
            void cmd.submit("PauseRun", {
              projectId: activeProject,
              aggregateId: selectedRun.runId,
              expectedRevision: selectedRun.revision,
              payload: { reason: "Pause demandée depuis Workflows" },
            });
          }}
        >
          Pause Run
        </Button>
      </div>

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
}: {
  transport: TransportAdapter;
  demoMode?: boolean;
  daemonReady?: boolean;
  connectionStatus?: "connected" | "daemon non prêt" | "disconnected" | "connecting";
  totalEvents?: number;
  laggingCount?: number;
  selectedEventId?: string | null;
  onSelectEvent?: (item: TimelineEventItem) => void;
  onApplied?: (receipt: CommandReceipt) => void;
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
            { id: "automations", label: "Procédures F019 & Q-20" },
            { id: "timeline", label: "Timeline workflow" },
          ]}
        />
      </div>

      {subView === "runs" ? <WorkflowRunPanel transport={transport} /> : null}
      {subView === "drafts" ? <WorkflowDraftsSection transport={transport} /> : null}
      {subView === "automations" ? (
        <AutomationsSpace
          transport={transport}
          projectId={projectsDir.selectedProjectId}
          onApplied={(receipt) => {
            setAttempt((n) => n + 1);
            onApplied?.(receipt);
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

// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { buildInitialReportAst, buildTenThousandLineDiff } from "../data/m0Fixtures";
import {
  decodeReportSummaryList,
  reportSnapshotToMarkdownAst,
  reportSummaryToMarkdownAst,
} from "../ipc/connectedProjections";
import type {
  DiffDocument,
  GuiQueryInput,
  MarkdownDocumentAst,
  TransportAdapter,
} from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

export function ReportsSpace({
  transport,
  diff: providedDiff,
  reportAst: providedAst,
  demoMode = false,
  daemonReady = true,
}: {
  transport: TransportAdapter;
  diff?: DiffDocument | null;
  reportAst?: MarkdownDocumentAst | null;
  demoMode?: boolean;
  daemonReady?: boolean;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [selectedReportId, setSelectedReportId] = useState<string | null>(null);
  const [exportFormat, setExportFormat] = useState<"markdown" | "json">("markdown");
  const demoDiff = useMemo(() => (demoMode ? buildTenThousandLineDiff(40) : null), [demoMode]);
  const demoAst = useMemo(() => (demoMode ? buildInitialReportAst() : null), [demoMode]);

  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const activeProject = projectsDir.selectedProjectId;

  const req = useMemo<GuiQueryInput | null>(
    () => (daemonReady && activeProject ? { project_id: activeProject, payload: {} } : null),
    [activeProject, daemonReady],
  );
  const reportsRead = useIpcRead(transport, "ListReports", req, decodeReportSummaryList, attempt);
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, () => {
    refresh();
  });

  const reports = useMemo(
    () => (reportsRead.state === "ready" ? reportsRead.data : []),
    [reportsRead],
  );
  const selectedReport = useMemo(() => {
    if (selectedReportId) {
      const match = reports.find((r) => r.reportId === selectedReportId);
      if (match) {
        return match;
      }
    }
    return reports[0] ?? null;
  }, [reports, selectedReportId]);

  const snapshotReq = useMemo<GuiQueryInput | null>(() => {
    if (
      !daemonReady ||
      demoMode ||
      providedAst !== undefined ||
      !activeProject ||
      !selectedReport
    ) {
      return null;
    }
    return {
      project_id: activeProject,
      payload: { report_id: selectedReport.reportId },
    };
  }, [activeProject, daemonReady, demoMode, providedAst, selectedReport]);

  const snapshotRead = useIpcRead(
    transport,
    "GetReportSnapshot",
    snapshotReq,
    reportSnapshotToMarkdownAst,
    attempt,
  );

  const effectiveDiff = providedDiff !== undefined ? providedDiff : demoDiff;
  const effectiveAst =
    providedAst !== undefined
      ? providedAst
      : demoMode
        ? demoAst
        : snapshotRead.state === "ready"
          ? snapshotRead.data
          : selectedReport
            ? reportSummaryToMarkdownAst(selectedReport)
            : null;

  return (
    <section className="space-stack" aria-labelledby={headingId}>
      <section className="panel-card space-panel">
        <div className="panel-header">
          <div>
            <h2 id={headingId} className="panel-title">
              Rapports, Preuves, Exports &amp; Réparation mandatée
            </h2>
            <p className="space-subtitle">
              Séparation des claims, observations et jugements ; aucune issue incertaine convertie
              en succès ; réparation F019 exécutée comme job séparé.
            </p>
          </div>
          <Button className="control-button" onPress={refresh}>
            Actualiser rapports
          </Button>
        </div>

        {!activeProject ? (
          projectsDir.projectsRead.state === "error" ? (
            <div className="space-error-box" role="alert">
              <span>Lecture IPC indisponible ou daemon déconnecté.</span>
            </div>
          ) : (
            <p className="space-empty-note">Aucun projet actif dans le catalogue.</p>
          )
        ) : (
          <QueryStateView
            reading={reportsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun rapport généré pour ce projet."
            onRetry={refresh}
          >
            {(items) => (
              <ul className="space-list">
                {items.map((rep) => (
                  <li
                    key={rep.reportId}
                    className="space-list-row"
                    data-selected={selectedReport?.reportId === rep.reportId}
                  >
                    <div>
                      <strong>{rep.title}</strong>
                      <div className="mono space-muted">
                        {rep.reportId} · scope={rep.scope} · rev={String(rep.revision)}
                        {rep.costSummary ? ` · coût=${rep.costSummary}` : ""}
                      </div>
                    </div>
                    <div className="header-meta">
                      {rep.verdict ? <span className="badge">{rep.verdict}</span> : null}
                      <span
                        className={`badge ${
                          rep.status.includes("unknown") ? "badge-unknown" : "badge-success"
                        }`}
                      >
                        {rep.status}
                      </span>
                      <Button
                        className="control-button"
                        aria-pressed={selectedReport?.reportId === rep.reportId}
                        onPress={() => {
                          setSelectedReportId(rep.reportId);
                        }}
                      >
                        Sélectionner
                      </Button>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
        )}

        <div className="space-inline-form">
          <label className="space-field">
            <span>Format d&apos;export</span>
            <select
              className="control-input"
              value={exportFormat}
              onChange={(e) => {
                const v = e.currentTarget.value;
                if (v === "markdown" || v === "json") {
                  setExportFormat(v);
                }
              }}
            >
              <option value="markdown">Markdown (.md)</option>
              <option value="json">JSON structuré (.json)</option>
            </select>
          </label>
          <Button
            className="control-button control-button-primary"
            isDisabled={!activeProject}
            onPress={() => {
              if (!activeProject) {
                return;
              }
              void cmd.submit("CreateReportSnapshot", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: { scope: "project" },
              });
            }}
          >
            Créer snapshot rapport
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProject || !selectedReport}
            onPress={() => {
              if (!activeProject || !selectedReport) {
                return;
              }
              void cmd.submit("ExportReport", {
                projectId: activeProject,
                aggregateId: selectedReport.reportId,
                expectedRevision: selectedReport.revision,
                payload: { format: exportFormat },
              });
            }}
          >
            Exporter rapport
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProject || !selectedReport}
            onPress={() => {
              if (!activeProject || !selectedReport) {
                return;
              }
              void cmd.submit("RepairAutomation", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  source_report_id: selectedReport.reportId,
                  reason: "Réparation séparée après dérive observée",
                },
              });
            }}
          >
            Demander réparation séparée (RepairAutomation)
          </Button>
        </div>

        <CommandFeedbackBox
          state={cmd.state}
          testId="reports-command-feedback"
          onRetryPreserved={() => {
            void cmd.retryPreserved();
          }}
          onInspectReceipt={() => {
            void cmd.inspectReceipt();
          }}
        />

        <ParityOperationDrawer
          spaceId="reports"
          transport={transport}
          projectId={activeProject}
          defaultAggregateId={selectedReport?.reportId ?? null}
        />
      </section>

      <DiffAndReportPanel
        diff={effectiveDiff}
        reportAst={effectiveAst}
        diffEmptyLabel="Aucun diff rattaché à cette vue rapports."
        reportEmptyLabel="Aucun rapport généré pour ce projet."
      />
    </section>
  );
}

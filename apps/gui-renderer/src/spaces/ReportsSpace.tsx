// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { SmartField } from "../components/SmartField";
import { buildInitialReportAst, buildTenThousandLineDiff } from "../data/m0Fixtures";
import {
  decodeReportSummaryList,
  reportSnapshotToMarkdownAst,
  type ReportSummaryProjection,
} from "../ipc/connectedProjections";
import type {
  DiffDocument,
  GuiQueryInput,
  MarkdownDocumentAst,
  TransportAdapter,
} from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { ReportComparison } from "./ReportComparison";
import { CatalogDetails, CatalogHeader, CatalogMeta, CatalogStatus } from "./catalogPresentation";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

const reportScopes: Readonly<Record<string, string>> = {
  project: "Projet",
  mission: "Mission",
  run: "Exécution",
  goal: "Objectif",
  automation: "Automatisation",
};

function ReportStatus({ status }: { status: string }) {
  if (status === "complete") return <CatalogStatus label="Complet" tone="success" />;
  if (status.includes("unknown"))
    return <CatalogStatus label="Résultat incertain" tone="attention" />;
  if (status === "partial") return <CatalogStatus label="Partiel" tone="attention" />;
  return <CatalogStatus label={status} />;
}

function ReportList({
  reports,
  selectedReport,
  onSelect,
}: {
  reports: readonly ReportSummaryProjection[];
  selectedReport: ReportSummaryProjection | null;
  onSelect: (id: string | null) => void;
}) {
  return (
    <>
      {reports.length > 1 ? (
        <SmartField
          label="Rechercher un rapport"
          options={reports.map((report) => ({
            value: report.reportId,
            label: report.title,
            description: reportScopes[report.scope] ?? report.scope,
            keywords: [report.reportId],
          }))}
          value={selectedReport?.reportId ?? ""}
          onValueChange={(value) => {
            onSelect(value || null);
          }}
        />
      ) : null}
      <ul className="catalog-list">
        {reports.map((item) => (
          <li key={item.reportId}>
            <Button
              className="catalog-row"
              aria-pressed={selectedReport?.reportId === item.reportId}
              onPress={() => {
                onSelect(item.reportId);
              }}
            >
              <div className="catalog-row-name">
                <strong>{item.title === item.reportId ? "Rapport du projet" : item.title}</strong>
                <span className="catalog-caption">{reportScopes[item.scope] ?? "Rapport"}</span>
              </div>
              <ReportStatus status={item.status} />
            </Button>
          </li>
        ))}
      </ul>
    </>
  );
}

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
    setAttempt((number) => number + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (operation, receipt) => {
    if (operation === "CreateReportSnapshot") setSelectedReportId(receipt.aggregate_id);
    refresh();
  });
  const reports =
    reportsRead.state === "ready" ? reportsRead.data : (reportsRead.previousData ?? []);
  const selectedReport =
    reports.find((report) => report.reportId === selectedReportId) ?? reports[0] ?? null;
  const reportId = selectedReport?.reportId ?? null;

  const snapshotReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && !demoMode && providedAst === undefined && activeProject && reportId
        ? { project_id: activeProject, payload: { report_id: reportId } }
        : null,
    [activeProject, daemonReady, demoMode, providedAst, reportId],
  );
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
          : null;
  const busy = cmd.state.kind === "submitting";
  const actionsEnabled = Boolean(
    activeProject && selectedReport && reportsRead.state === "ready" && !busy,
  );

  return (
    <section className="catalog-page" aria-labelledby={headingId}>
      <CatalogHeader
        id={headingId}
        title="Rapports"
        description="Consultez et comparez les résultats de votre projet."
        actions={
          <>
            <Button className="control-button" onPress={refresh}>
              Actualiser
            </Button>
            <Button
              className="control-button control-button-primary"
              isDisabled={!activeProject || busy}
              onPress={() => {
                if (activeProject)
                  void cmd.submit("CreateReportSnapshot", {
                    projectId: activeProject,
                    payload: { scope: "project" },
                  });
              }}
            >
              Créer un rapport
            </Button>
          </>
        }
      />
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
      <div className={reportId || effectiveAst ? "catalog-layout" : "catalog-stack"}>
        <section className="catalog-pane" aria-label="Rapports disponibles">
          <h3>Rapports du projet</h3>
          {!activeProject ? (
            demoMode ? (
              <p className="catalog-caption">Le rapport d’exemple est ouvert.</p>
            ) : projectsDir.projectsRead.state === "error" ? (
              <div role="alert" className="space-error-box">
                <span>Impossible de charger les projets.</span>
                <Button className="control-button" onPress={refresh}>
                  Réessayer
                </Button>
              </div>
            ) : (
              <p className="catalog-empty">
                Sélectionnez un projet pour créer ou consulter un rapport.
              </p>
            )
          ) : (
            <QueryStateView
              reading={reportsRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucun rapport pour ce projet."
              loadingLabel="Chargement des rapports…"
              errorLabel="Impossible de charger les rapports."
              onRetry={refresh}
            >
              {(items) => (
                <ReportList
                  reports={items}
                  selectedReport={selectedReport}
                  onSelect={setSelectedReportId}
                />
              )}
            </QueryStateView>
          )}
        </section>

        {reportId || effectiveAst ? (
          <div className="catalog-stack">
            {reportId && snapshotReq && snapshotRead.state === "loading" && !effectiveAst ? (
              <p role="status" className="catalog-pane">
                Chargement du rapport…
              </p>
            ) : (
              <DiffAndReportPanel
                mode="report"
                diff={null}
                reportAst={effectiveAst}
                reportErrorLabel={
                  snapshotReq && snapshotRead.state === "error"
                    ? "Impossible d’ouvrir ce rapport."
                    : null
                }
              />
            )}
            {selectedReport ? (
              <section className="catalog-pane" aria-label="Actions pour le rapport sélectionné">
                <div className="space-actions">
                  <label className="space-field">
                    <span>Format d’export</span>
                    <select
                      className="control-input"
                      value={exportFormat}
                      onChange={(event) => {
                        setExportFormat(event.currentTarget.value === "json" ? "json" : "markdown");
                      }}
                    >
                      <option value="markdown">Markdown (.md)</option>
                      <option value="json">JSON (.json)</option>
                    </select>
                  </label>
                  <Button
                    className="control-button"
                    isDisabled={!actionsEnabled}
                    onPress={() => {
                      void cmd.submit("ExportReport", {
                        projectId: activeProject,
                        aggregateId: selectedReport.reportId,
                        expectedRevision: selectedReport.revision,
                        payload: { format: exportFormat },
                      });
                    }}
                  >
                    Exporter
                  </Button>
                </div>
                {activeProject && reports.length > 1 ? (
                  <ReportComparison
                    key={selectedReport.reportId}
                    transport={transport}
                    projectId={activeProject}
                    reportId={selectedReport.reportId}
                    reports={reports}
                    attempt={attempt}
                  />
                ) : null}
                <CatalogDetails title="Réparation d’automatisation">
                  <p className="catalog-caption">
                    La demande ouvre une tâche séparée pour le rapport sélectionné.
                  </p>
                  <div className="space-actions">
                    <Button
                      className="control-button"
                      isDisabled={!actionsEnabled}
                      onPress={() => {
                        void cmd.submit("RepairAutomation", {
                          projectId: activeProject,
                          payload: {
                            source_report_id: selectedReport.reportId,
                            reason: "Réparation séparée après dérive observée",
                          },
                        });
                      }}
                    >
                      Demander une réparation
                    </Button>
                  </div>
                </CatalogDetails>
                <CatalogDetails title="Détails techniques">
                  <CatalogMeta
                    rows={[
                      ["Identifiant", selectedReport.reportId],
                      ["Portée", selectedReport.scope],
                      ["Révision", selectedReport.revision],
                      ["Format", selectedReport.format],
                      ["Statut", selectedReport.status],
                      ["Verdict", selectedReport.verdict],
                      ["Coût rapporté", selectedReport.costSummary],
                    ]}
                  />
                </CatalogDetails>
              </section>
            ) : null}
          </div>
        ) : null}
      </div>
      {effectiveDiff ? (
        <CatalogDetails title="Modifications Git associées">
          <DiffAndReportPanel mode="diff" diff={effectiveDiff} reportAst={null} />
        </CatalogDetails>
      ) : null}
      <ParityOperationDrawer
        spaceId="reports"
        transport={transport}
        projectId={activeProject}
        defaultAggregateId={reportId}
      />
    </section>
  );
}

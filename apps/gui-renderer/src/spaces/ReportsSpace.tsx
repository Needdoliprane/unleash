// SPDX-License-Identifier: Apache-2.0

import { useCallback, useContext, useId, useMemo, useState } from "react";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import { Button } from "react-aria-components";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { SmartField } from "../components/SmartField";
import { buildInitialReportAst, buildTenThousandLineDiff } from "../data/m0Fixtures";
import { reportSnapshotToMarkdownAst } from "../ipc/connectedProjections";
import { useRuntimeContext } from "../ipc/runtimeContext";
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
  decodeReportChoices,
  decodeReportSnapshot,
  reportDate,
  reportChoiceLabel,
  reportScopeLabel,
  reportSectionLabel,
  reportStatusLabel,
  reportTitle,
  type ReportChoice,
  type ReportSection,
} from "./reportPresentation";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asRecord,
  decodeRecordList,
  useProjectDirectory,
  useSpaceCommand,
  formatEnumLabel,
  readNumber,
  readOptionalString,
  readString,
} from "./shared";

type RepairAutomationOption = {
  readonly key: string;
  readonly entryId: string;
  readonly version: number;
  readonly status: string;
};

function decodeRepairAutomations(value: unknown): RepairAutomationOption[] {
  const seen = new Set<string>();
  const rows: RepairAutomationOption[] = [];
  for (const row of decodeRecordList(value, ["automations", "items"])) {
    const entryId = readOptionalString(row, "automation_id") ?? readOptionalString(row, "id");
    const status = readString(row, "status", "draft");
    if (!entryId || (status !== "published" && status !== "deprecated")) continue;
    const version = readNumber(row, "version", 1);
    const key = `${entryId}@${String(version)}`;
    if (seen.has(key)) continue;
    seen.add(key);
    rows.push({ key, entryId, version, status });
  }
  return rows;
}

function ReportStatus({ status }: { status: string }) {
  return (
    <CatalogStatus
      label={reportStatusLabel(status)}
      tone={status === "complete" ? "success" : "attention"}
    />
  );
}

function readReportPage(value: unknown) {
  return {
    items: decodeReportChoices(value),
    next: Array.isArray(value) ? null : readOptionalString(asRecord(value), "next_cursor"),
  };
}

function ReportList({
  reports,
  selectedReport,
  projectName,
  onSelect,
}: {
  reports: readonly ReportChoice[];
  selectedReport: ReportChoice | null;
  projectName: string | null;
  onSelect: (id: string | null) => void;
}) {
  return (
    <>
      {reports.length > 1 ? (
        <SmartField
          label="Rechercher un rapport"
          options={reports.map((report) => ({
            value: report.reportId,
            label: reportChoiceLabel(report, projectName),
            description: reportDate(report.capturedAt) ?? reportScopeLabel(report.scope),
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
              <span className="catalog-row-name">
                <strong>{reportTitle(item.title, item.scope, item.reportId, projectName)}</strong>
                <span className="catalog-caption">
                  {reportDate(item.capturedAt) ?? reportScopeLabel(item.scope)}
                </span>
              </span>
              <ReportStatus
                status={
                  selectedReport?.reportId === item.reportId ? selectedReport.status : item.status
                }
              />
            </Button>
          </li>
        ))}
      </ul>
    </>
  );
}

function SnapshotSectionView({ section }: { section: ReportSection }) {
  return (
    <section className="catalog-pane" aria-label={section.label}>
      <h3>{section.label}</h3>
      {section.status && section.status !== "complete" ? (
        <ReportStatus status={section.status} />
      ) : null}
      {section.measures.length > 0 ? (
        <CatalogMeta rows={section.measures.map((item) => [item.label, item.value])} />
      ) : (
        <p className="catalog-caption">Aucune mesure projetée pour cette section.</p>
      )}
    </section>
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
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const [attempt, setAttempt] = useState(0);
  const target = useContext(NavigationTargetContext);
  const [selection, setSelection] = useState<{ id: string | null; nonce: number | null }>({
    id: null,
    nonce: null,
  });
  const [exportFormat, setExportFormat] = useState<"markdown" | "json">("markdown");
  const [selectedRepairAutomationKey, setSelectedRepairAutomationKey] = useState<string | null>(
    null,
  );
  const demoDiff = useMemo(() => (demoMode ? buildTenThousandLineDiff(40) : null), [demoMode]);
  const demoAst = useMemo(() => (demoMode ? buildInitialReportAst() : null), [demoMode]);
  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const activeProject = projectsDir.selectedProjectId;
  const projectName = projectsDir.selectedProject?.name ?? null;
  function setSelectedReportId(id: string | null) {
    setSelection({ id, nonce: target?.nonce ?? null });
  }
  const selectedReportId =
    target?.kind === "report" &&
    target.projectId === activeProject &&
    target.nonce !== selection.nonce
      ? (target.id ?? null)
      : selection.id;
  const [continuation, setContinuation] = useState<{
    project: string;
    cursor: string;
    previous: readonly ReportChoice[];
  } | null>(null);
  const page = continuation?.project === activeProject ? continuation : null;
  const req = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && activeProject
        ? {
            project_id: activeProject,
            payload: page ? { opaque_cursor: page.cursor } : {},
          }
        : null,
    [activeProject, daemonReady, page],
  );
  const reportsRead = useIpcRead(transport, "ListReports", req, readReportPage, attempt);
  const refresh = useCallback(() => {
    setContinuation(null);
    setAttempt((number) => number + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (operation, receipt) => {
    if (operation === "CreateReportSnapshot") setSelectedReportId(receipt.aggregate_id);
    refresh();
  });
  const resultPage = reportsRead.state === "ready" ? reportsRead.data : reportsRead.previousData;
  const reports = useMemo(() => {
    const byId = new Map((page?.previous ?? []).map((report) => [report.reportId, report]));
    for (const report of resultPage?.items ?? []) byId.set(report.reportId, report);
    return [...byId.values()];
  }, [page, resultPage]);
  const listedReport = selectedReportId
    ? (reports.find((report) => report.reportId === selectedReportId) ?? null)
    : (reports[0] ?? null);
  const reportId = listedReport?.reportId ?? null;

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
    decodeReportSnapshot,
    attempt,
  );
  const snapshot =
    snapshotRead.state === "ready" && snapshotRead.data.id === reportId ? snapshotRead.data : null;
  const selectedReport =
    listedReport && snapshot?.status ? { ...listedReport, status: snapshot.status } : listedReport;
  const automationsReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && activeProject && reportId ? { project_id: activeProject, payload: {} } : null,
    [activeProject, daemonReady, reportId],
  );
  const automationsRead = useIpcRead(
    transport,
    "SearchAutomations",
    automationsReq,
    decodeRepairAutomations,
    attempt,
  );
  const repairTargets =
    automationsRead.state === "ready" ? automationsRead.data : (automationsRead.previousData ?? []);
  const selectedRepairTarget =
    repairTargets.find((item) => item.key === selectedRepairAutomationKey) ??
    repairTargets[0] ??
    null;
  const repairVersionReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && activeProject && selectedRepairTarget
        ? {
            project_id: activeProject,
            payload: {
              entry_id: selectedRepairTarget.entryId,
              version: selectedRepairTarget.version,
            },
          }
        : null,
    [activeProject, daemonReady, selectedRepairTarget],
  );
  const repairVersionRead = useIpcRead(
    transport,
    "GetAutomationVersion",
    repairVersionReq,
    asRecord,
    attempt,
  );
  const repairAutomationVersionId =
    repairVersionRead.state === "ready"
      ? readOptionalString(repairVersionRead.data, "automation_version_id")
      : null;
  const noPublishedAutomation = automationsRead.state === "ready" && repairTargets.length === 0;
  const outcome = snapshot?.sections.find((section) => section.key === "outcome");
  const supportingSections =
    snapshot?.sections.filter((section) => section.key !== "outcome") ?? [];
  const snapshotRows = snapshot?.rows.filter((row) => row.actionRef || row.evidenceRef) ?? [];
  const effectiveDiff = providedDiff !== undefined ? providedDiff : demoDiff;
  const effectiveAst =
    providedAst !== undefined
      ? providedAst
      : demoMode
        ? demoAst
        : snapshot
          ? reportSnapshotToMarkdownAst({
              title: reportTitle(snapshot.title, snapshot.scope, snapshot.id, projectName),
              scope: reportScopeLabel(snapshot.scope),
              status: reportStatusLabel(snapshot.status),
              rows: snapshot.rows.map((row) => ({
                key: row.label,
                verdict: formatEnumLabel(row.verdict),
              })),
            })
          : null;
  const busy = cmd.state.kind === "submitting";
  const actionsEnabled = Boolean(
    !readOnlySession && activeProject && selectedReport && reportsRead.state === "ready" && !busy,
  );
  const canRequestRepair =
    actionsEnabled &&
    !noPublishedAutomation &&
    (repairTargets.length === 0 || repairAutomationVersionId !== null);

  return (
    <section className="catalog-page reports-space" aria-labelledby={headingId}>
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
              isDisabled={readOnlySession || !activeProject || busy}
              onPress={() => {
                if (!readOnlySession && activeProject)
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
          {selectedReportId && !selectedReport && reportsRead.state === "ready" ? (
            <p role="status">
              Le rapport demandé est absent de cette page. Sélectionnez un rapport.
            </p>
          ) : null}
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
              emptyCheck={() => reports.length === 0}
              emptyLabel="Aucun rapport pour ce projet."
              loadingLabel="Chargement des rapports…"
              errorLabel="Impossible de charger les rapports."
              onRetry={() => {
                setAttempt((n) => n + 1);
              }}
            >
              {({ next }) => (
                <>
                  <ReportList
                    reports={reports}
                    selectedReport={selectedReport}
                    projectName={projectName}
                    onSelect={setSelectedReportId}
                  />
                  {next && next !== page?.cursor ? (
                    <Button
                      className="control-button"
                      onPress={() => {
                        setContinuation({
                          project: activeProject,
                          cursor: next,
                          previous: reports,
                        });
                      }}
                    >
                      Charger les rapports suivants
                    </Button>
                  ) : null}
                </>
              )}
            </QueryStateView>
          )}
        </section>

        {reportId || effectiveAst ? (
          <div className="catalog-stack">
            {outcome ? <SnapshotSectionView section={outcome} /> : null}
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
            {snapshot?.unavailableSections.length ? (
              <p className="catalog-pane" role="status">
                Sections indisponibles dans cette projection.{" "}
                {snapshot.unavailableSections.map(reportSectionLabel).join(", ")}.
              </p>
            ) : null}
            {snapshot?.missing.length ? (
              <p className="catalog-pane" role="status">
                {snapshot.missing.length === 1
                  ? "Une source indisponible pour ce rapport."
                  : `${String(snapshot.missing.length)} sources indisponibles pour ce rapport.`}
              </p>
            ) : null}
            {supportingSections.length > 0 ? (
              <CatalogDetails title="Autres sections du rapport">
                {supportingSections.map((section) => (
                  <SnapshotSectionView key={section.key} section={section} />
                ))}
              </CatalogDetails>
            ) : null}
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
                    projectName={projectName}
                    reportId={selectedReport.reportId}
                    leftSnapshot={snapshot}
                    reports={reports}
                    attempt={attempt}
                  />
                ) : null}
                <CatalogDetails title="Réparation d’automatisation">
                  <p className="catalog-caption">
                    La demande ouvre une tâche séparée pour le rapport sélectionné.
                  </p>
                  {repairTargets.length > 0 ? (
                    <SmartField
                      label="Automatisation à réparer"
                      options={repairTargets.map((item) => ({
                        value: item.key,
                        label: `${item.entryId} · v${String(item.version)}`,
                        description: formatEnumLabel(item.status),
                        keywords: [item.entryId],
                      }))}
                      value={selectedRepairTarget?.key ?? ""}
                      onValueChange={(value) => {
                        setSelectedRepairAutomationKey(value || null);
                      }}
                    />
                  ) : noPublishedAutomation ? (
                    <p className="catalog-caption">
                      Aucune automatisation publiée dans ce projet — publiez une automatisation
                      avant de lancer une réparation.
                    </p>
                  ) : null}
                  <div className="space-actions">
                    <Button
                      className="control-button"
                      isDisabled={!canRequestRepair}
                      onPress={() => {
                        void cmd.submit("RepairAutomation", {
                          projectId: activeProject,
                          payload: {
                            ...(repairAutomationVersionId
                              ? { source_automation_version_id: repairAutomationVersionId }
                              : {}),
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
                      ["Sujet", snapshot?.subject],
                      ["Empreinte", snapshot?.contentHash],
                      ["Séquence de capture", snapshot?.sequence],
                      ["Portée", selectedReport.scope],
                      ["Révision", selectedReport.revision],
                      ["Format", selectedReport.format],
                      ["Statut", selectedReport.status],
                      ["Verdict", selectedReport.verdict],
                      ["Coût rapporté", selectedReport.costSummary],
                    ]}
                  />
                  {snapshot?.missing.length ? (
                    <ul>
                      {snapshot.missing.map((source) => (
                        <li key={source}>{source}</li>
                      ))}
                    </ul>
                  ) : null}
                  {snapshotRows.map((row) => (
                    <CatalogMeta
                      key={row.label}
                      rows={[
                        [`${row.label} · Action`, row.actionRef],
                        [`${row.label} · Preuve`, row.evidenceRef],
                      ]}
                    />
                  ))}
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

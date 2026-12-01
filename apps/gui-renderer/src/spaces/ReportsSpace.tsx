// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { buildInitialReportAst, buildTenThousandLineDiff } from "../data/m0Fixtures";
import type { DiffDocument, GuiQueryInput, MarkdownDocumentAst, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  readString,
  useSpaceCommand,
} from "./shared";

type ReportRow = {
  readonly id: string;
  readonly title: string;
  readonly status: string;
  readonly scope: string;
};

function decodeReports(value: unknown): ReportRow[] {
  return decodeRecordList(value, ["reports", "items"]).map((rec, idx) => ({
    id: readString(rec, "report_id", `rep-${String(idx)}`),
    title: readString(rec, "title", "Rapport"),
    status: readString(rec, "status", "ready"),
    scope: readString(rec, "scope", DEFAULT_PROJECT_UUID),
  }));
}

export function ReportsSpace({
  transport,
  diff: providedDiff,
  reportAst: providedAst,
}: {
  transport: TransportAdapter;
  diff?: DiffDocument;
  reportAst?: MarkdownDocumentAst;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [exportFormat, setExportFormat] = useState<"markdown" | "json">("markdown");
  const [fallbackDiff] = useState(() => providedDiff ?? buildTenThousandLineDiff(40));
  const [fallbackAst] = useState(() => providedAst ?? buildInitialReportAst());
  const effectiveDiff = providedDiff ?? fallbackDiff;
  const effectiveAst = providedAst ?? fallbackAst;

  const req = useMemo<GuiQueryInput>(
    () => ({ project_id: DEFAULT_PROJECT_UUID, payload: {} }),
    [],
  );
  const reportsRead = useIpcRead(transport, "ListReports", req, decodeReports, attempt);
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

  const firstReport =
    reportsRead.state === "ready" && reportsRead.data[0] ? reportsRead.data[0] : null;

  return (
    <div className="space-stack" aria-labelledby={headingId}>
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

        <QueryStateView
          reading={reportsRead}
          emptyCheck={(items) => items.length === 0}
          emptyLabel="Aucun rapport généré pour ce projet."
          onRetry={refresh}
        >
          {(reports) => (
            <ul className="space-list">
              {reports.map((rep) => (
                <li key={rep.id} className="space-list-row">
                  <div>
                    <strong>{rep.title}</strong>
                    <div className="mono space-muted">
                      {rep.id} · scope={rep.scope}
                    </div>
                  </div>
                  <span
                    className={`badge ${
                      rep.status.includes("unknown") ? "badge-unknown" : "badge-success"
                    }`}
                  >
                    {rep.status}
                  </span>
                </li>
              ))}
            </ul>
          )}
        </QueryStateView>

        <div className="space-inline-form" style={{ marginTop: "12px" }}>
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
            onPress={() => {
              void cmd.submit("CreateReportSnapshot", {
                projectId: DEFAULT_PROJECT_UUID,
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
            onPress={() => {
              void cmd.submit("ExportReport", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: firstReport?.id ?? DEFAULT_AGGREGATE_UUID,
                expectedRevision: 1,
                payload: { format: exportFormat },
              });
            }}
          >
            Exporter rapport
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("RepairAutomation", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  source_report_id: firstReport?.id ?? DEFAULT_AGGREGATE_UUID,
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
          projectId={DEFAULT_PROJECT_UUID}
        />
      </section>

      <DiffAndReportPanel diff={effectiveDiff} reportAst={effectiveAst} />
    </div>
  );
}

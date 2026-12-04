// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import type { ReportSummaryProjection } from "../ipc/connectedProjections";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { CatalogDetails } from "./catalogPresentation";
import {
  QueryStateView,
  asRecord,
  decodeRecordList,
  readOptionalString,
  readString,
} from "./shared";

function decodeComparison(value: unknown) {
  const page = asRecord(value);
  return {
    entries: decodeRecordList(value, ["entries"]).map((record) => ({
      key: readString(record, "key", "Ligne"),
      summary: readString(record, "summary"),
      before: readOptionalString(record, "left_verdict"),
      after: readOptionalString(record, "right_verdict"),
    })),
    missing: Array.isArray(page.missing_sections)
      ? page.missing_sections.filter((item): item is string => typeof item === "string")
      : [],
    truncated: page.truncated === true,
    nextCursor: readOptionalString(page, "next_cursor"),
  };
}

export function ReportComparison({
  transport,
  reports,
  reportId,
  projectId,
  attempt,
}: {
  transport: TransportAdapter;
  reports: readonly ReportSummaryProjection[];
  reportId: string;
  projectId: string;
  attempt: number;
}) {
  const [selection, setSelection] = useState({ rightId: "", cursor: null as string | null });
  const { rightId, cursor } = selection;
  const [retry, setRetry] = useState(0);
  const candidates = reports.filter((report) => report.reportId !== reportId);
  const rightSelected = candidates.some((report) => report.reportId === rightId);
  const request = useMemo<GuiQueryInput | null>(
    () =>
      rightSelected
        ? {
            project_id: projectId,
            payload: {
              left_report_id: reportId,
              right_report_id: rightId,
              ...(cursor ? { opaque_cursor: cursor } : {}),
            },
          }
        : null,
    [cursor, projectId, reportId, rightId, rightSelected],
  );
  const comparison = useIpcRead(
    transport,
    "CompareReports",
    request,
    decodeComparison,
    attempt + retry,
  );

  return (
    <CatalogDetails title="Comparer avec un autre rapport">
      <SmartField
        label="Rapport de comparaison"
        options={candidates.map((report) => ({
          value: report.reportId,
          label: report.title,
          keywords: [report.reportId],
        }))}
        value={rightSelected ? rightId : ""}
        onValueChange={(id) => {
          setSelection({ rightId: id, cursor: null });
        }}
      />
      {request ? (
        <QueryStateView
          reading={comparison}
          emptyCheck={() => false}
          emptyLabel=""
          loadingLabel="Comparaison en cours…"
          errorLabel="Impossible de comparer ces deux rapports."
          onRetry={() => {
            setRetry((number) => number + 1);
          }}
        >
          {(page) => (
            <>
              {page.missing.length > 0 ? (
                <p role="status">Sections indisponibles · {page.missing.join(", ")}</p>
              ) : null}
              {page.truncated ? <p role="status">Comparaison partielle.</p> : null}
              {page.entries.length > 0 ? (
                <ul className="catalog-list">
                  {page.entries.map((entry, index) => (
                    <li key={`${entry.key}-${String(index)}`} className="catalog-row">
                      <div className="catalog-row-name">
                        <strong>{entry.key}</strong>
                        <span className="catalog-caption">{entry.summary}</span>
                      </div>
                      <span>
                        {entry.before ?? "Absent"} → {entry.after ?? "Absent"}
                      </span>
                    </li>
                  ))}
                </ul>
              ) : (
                <p>Aucun écart observé dans cette page.</p>
              )}
              {page.nextCursor || cursor ? (
                <div className="space-actions">
                  {cursor ? (
                    <Button
                      className="control-button"
                      onPress={() => {
                        setSelection({ rightId, cursor: null });
                      }}
                    >
                      Première page
                    </Button>
                  ) : null}
                  {page.nextCursor ? (
                    <Button
                      className="control-button"
                      onPress={() => {
                        setSelection({ rightId, cursor: page.nextCursor });
                      }}
                    >
                      Page suivante
                    </Button>
                  ) : null}
                </div>
              ) : null}
            </>
          )}
        </QueryStateView>
      ) : null}
    </CatalogDetails>
  );
}

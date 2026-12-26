// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { CatalogDetails, CatalogMeta, CatalogStatus } from "./catalogPresentation";
import "./reportsV2.css";
import {
  decodeReportSnapshot,
  reportChoiceLabel,
  reportReference,
  reportDate,
  reportSectionLabel,
  type ReportChoice,
  type ReportSnapshot,
} from "./reportPresentation";
import {
  QueryStateView,
  asRecord,
  decodeRecordList,
  readOptionalString,
  readString,
} from "./shared";

const comparisonLabels = new Map([
  ["unchanged", "Inchangée"],
  ["modified", "Modifiée"],
  ["added", "Présente dans le second rapport"],
  ["removed", "Présente dans le premier rapport"],
  ["unavailable", "Indisponible"],
]);

function decodeComparison(value: unknown) {
  const page = asRecord(value);
  return {
    entries: decodeRecordList(value, ["entries"]).map((record) => {
      const key = readString(record, "key", "Ligne");
      const summary = readString(record, "summary");
      const prefix = `${key} (`;
      const status =
        summary.startsWith(prefix) && summary.endsWith(")") ? summary.slice(prefix.length, -1) : "";
      return {
        key,
        label: reportSectionLabel(key),
        status,
        statusLabel: comparisonLabels.get(status),
        summary,
        before: readOptionalString(record, "left_verdict"),
        after: readOptionalString(record, "right_verdict"),
      };
    }),
    missing: Array.isArray(page.missing_sections)
      ? page.missing_sections.filter((item): item is string => typeof item === "string")
      : [],
    truncated: page.truncated === true,
    nextCursor: readOptionalString(page, "next_cursor"),
  };
}

function changedMeasures(
  section: string,
  left: ReportSnapshot | null,
  right: ReportSnapshot | null,
) {
  const before = left?.sections.find((item) => item.key === section)?.measures ?? [];
  const after = right?.sections.find((item) => item.key === section)?.measures ?? [];
  const keys = new Set([...before, ...after].map((measure) => measure.key));
  return [...keys].flatMap((key) => {
    const original = before.find((item) => item.key === key);
    const compared = after.find((item) => item.key === key);
    const measure = original ?? compared;
    const imprecise = typeof original?.value === "string" || typeof compared?.value === "string";
    return measure && (imprecise || compared?.value !== original?.value)
      ? [
          {
            key: measure.key,
            label: measure.label,
            before: original?.value ?? null,
            after: compared?.value ?? null,
            delta:
              typeof original?.value === "number" && typeof compared?.value === "number"
                ? compared.value - original.value
                : null,
          },
        ]
      : [];
  });
}

function comparisonSummary(entries: readonly { status: string }[]): string {
  const counts = [
    ["modified", "modifiée", "modifiées"],
    ["unchanged", "inchangée", "inchangées"],
    ["added", "ajoutée", "ajoutées"],
    ["removed", "retirée", "retirées"],
    ["unavailable", "indisponible", "indisponibles"],
  ].flatMap(([status, singular, plural]) => {
    const count = entries.filter((entry) => entry.status === status).length;
    return count
      ? [
          `${String(count)} section${count === 1 ? "" : "s"} ${count === 1 ? (singular ?? "") : (plural ?? "")}`,
        ]
      : [];
  });
  return counts.length ? counts.join(" · ") : "Aucune variation classée sur cette page.";
}

function deltaTone(key: string, delta: number): "neutral" | "success" | "danger" {
  if (key === "runs.succeeded") return delta > 0 ? "success" : "neutral";
  if (
    [
      "runs.failed",
      "unknown_actions_count",
      "blocking_alerts_count",
      "missing_sources_count",
      "missing_count",
      "unknown_count",
    ].includes(key)
  )
    return delta > 0 ? "danger" : "success";
  return "neutral";
}

export function ReportComparison({
  transport,
  reports,
  reportId,
  projectId,
  projectName,
  leftSnapshot,
  attempt,
}: {
  transport: TransportAdapter;
  reports: readonly ReportChoice[];
  reportId: string;
  projectId: string;
  projectName: string | null;
  leftSnapshot: ReportSnapshot | null;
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
  const comparisonSnapshotReq = useMemo<GuiQueryInput | null>(
    () => (rightSelected ? { project_id: projectId, payload: { report_id: rightId } } : null),
    [projectId, rightId, rightSelected],
  );
  const comparisonSnapshot = useIpcRead(
    transport,
    "GetReportSnapshot",
    comparisonSnapshotReq,
    decodeReportSnapshot,
    attempt + retry,
  );
  const rightSnapshot =
    comparisonSnapshot.state === "ready" && comparisonSnapshot.data.id === rightId
      ? comparisonSnapshot.data
      : null;
  const left = leftSnapshot?.id === reportId ? leftSnapshot : null;

  return (
    <CatalogDetails title="Comparer avec un autre rapport">
      <SmartField
        label="Rapport de comparaison"
        options={candidates.map((report) => ({
          value: report.reportId,
          label: reportChoiceLabel(report, projectName),
          description: reportDate(report.capturedAt),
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
            <section className="catalog-stack" aria-label="Résultats de la comparaison">
              <p
                className="report-comparison-summary"
                aria-label="Bilan de cette page de comparaison"
              >
                {comparisonSummary(page.entries)}
              </p>
              <p className="space-subtitle">
                Évolution du rapport ouvert vers le rapport de comparaison, même si ce dernier est
                plus ancien.
              </p>
              <p className="space-subtitle" aria-label="Instantanés comparés">
                {reportReference(reportId)} (
                {reportDate(left?.capturedAt ?? null) ?? "date non renseignée"}){" → "}
                {reportReference(rightId)} (
                {reportDate(rightSnapshot?.capturedAt ?? null) ?? "date non renseignée"})
              </p>
              {page.missing.length > 0 ? (
                <p role="status">
                  {page.missing.length === 1
                    ? "Une source indisponible pour la comparaison."
                    : `${String(page.missing.length)} sources indisponibles pour la comparaison.`}
                </p>
              ) : null}
              {page.truncated ? <p role="status">Comparaison partielle.</p> : null}
              {!rightSnapshot ? (
                <p role="status">
                  {comparisonSnapshot.state === "loading"
                    ? "Lecture des mesures du second rapport…"
                    : "Mesures du second rapport indisponibles."}
                </p>
              ) : null}
              {page.entries.length > 0 ? (
                <ul className="catalog-list">
                  {page.entries.map((entry, index) => {
                    const measures =
                      left &&
                      rightSnapshot &&
                      ["modified", "added", "removed"].includes(entry.status)
                        ? changedMeasures(entry.key, left, rightSnapshot)
                        : [];
                    return (
                      <li key={`${entry.key}-${String(index)}`}>
                        <div className="catalog-row">
                          <div className="catalog-row-name">
                            <strong>{entry.label}</strong>
                            {entry.statusLabel ? null : (
                              <span className="catalog-caption">{entry.summary}</span>
                            )}
                          </div>
                          {entry.statusLabel ? (
                            <CatalogStatus
                              label={entry.statusLabel}
                              tone={entry.status === "unchanged" ? "neutral" : "attention"}
                            />
                          ) : null}
                        </div>
                        {measures.length > 0 ? (
                          <dl className="report-deltas">
                            {measures.map((measure) => (
                              <div key={measure.label}>
                                <dt>{measure.label}</dt>
                                <dd>
                                  <span>
                                    {measure.before ?? "Non renseigné"} →{" "}
                                    {measure.after ?? "Non renseigné"}
                                  </span>
                                  {measure.delta !== null ? (
                                    <span
                                      className="report-delta"
                                      data-direction={measure.delta > 0 ? "increase" : "decrease"}
                                      data-tone={deltaTone(measure.key, measure.delta)}
                                      aria-label={`Évolution de ${measure.label}`}
                                    >
                                      {measure.delta > 0 ? "+" : "−"}
                                      {Math.abs(measure.delta)}
                                    </span>
                                  ) : null}
                                </dd>
                              </div>
                            ))}
                          </dl>
                        ) : null}
                      </li>
                    );
                  })}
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
              {page.missing.length > 0 ||
              page.entries.some((entry) => entry.before || entry.after) ? (
                <CatalogDetails title="Détails techniques de la comparaison">
                  {page.entries.map((entry, index) => (
                    <div className="catalog-stack" key={`${entry.key}-${String(index)}`}>
                      <strong>{entry.label}</strong>
                      <CatalogMeta
                        rows={[
                          ["Rapport ouvert", entry.before],
                          ["Second rapport", entry.after],
                        ]}
                      />
                    </div>
                  ))}
                  {page.missing.length > 0 ? (
                    <ul>
                      {page.missing.map((source, index) => (
                        <li key={index}>{source}</li>
                      ))}
                    </ul>
                  ) : null}
                </CatalogDetails>
              ) : null}
            </section>
          )}
        </QueryStateView>
      ) : null}
    </CatalogDetails>
  );
}

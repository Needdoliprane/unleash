// SPDX-License-Identifier: Apache-2.0

import { decodeReportSummaryList, type ReportSummaryProjection } from "../ipc/connectedProjections";
import {
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  isValidUuid,
  readOptionalNumber,
  readOptionalString,
  readString,
} from "./shared";

const scopes: Readonly<Record<string, { label: string; report: string }>> = {
  project: { label: "Projet", report: "Rapport du projet" },
  mission: { label: "Mission", report: "Rapport de mission" },
  run: { label: "Exécution", report: "Rapport d’exécution" },
  goal: { label: "Objectif", report: "Rapport d’objectif" },
  automation: { label: "Automatisation", report: "Rapport d’automatisation" },
  action: { label: "Action", report: "Rapport d’action" },
};

const sections: Readonly<Record<string, { label: string; metrics: Record<string, string> }>> = {
  outcome: {
    label: "Résultat",
    metrics: {
      "runs.total": "Exécutions recensées",
      "runs.active": "Exécutions actives",
      "runs.succeeded": "Exécutions réussies",
      "runs.failed": "Exécutions échouées",
      "runs.cancelled": "Exécutions annulées",
      decisions_count: "Décisions enregistrées",
    },
  },
  deliverables: {
    label: "Livrables",
    metrics: {
      items_count: "Actions enregistrées",
      publications_count: "Publications",
      snapshots_count: "Versions capturées",
    },
  },
  evidence: {
    label: "Preuves",
    metrics: {
      observations_count: "Observations",
      claims_count: "Déclarations",
      judgments_count: "Jugements",
      missing_count: "Sources manquantes",
    },
  },
  uncertainties: {
    label: "Incertitudes",
    metrics: {
      blocking_alerts_count: "Alertes bloquantes",
      unknown_actions_count: "Actions au résultat inconnu",
      missing_sources_count: "Sources manquantes",
    },
  },
  discovery: {
    label: "Découverte",
    metrics: {
      uses_count: "Utilisations",
      distinct_receipts_count: "Reçus distincts",
    },
  },
  costs: {
    label: "Coûts",
    metrics: {
      reported_micros: "Coût déclaré (µUSD)",
      reserved_micros: "Budget réservé (µUSD)",
      unknown_count: "Coûts inconnus",
    },
  },
};

export type ReportChoice = ReportSummaryProjection & { readonly capturedAt: number | null };

export function decodeReportChoices(value: unknown): ReportChoice[] {
  const timestampById = new Map(
    decodeRecordList(value, ["items", "reports"]).map((record) => [
      readString(record, "report_id"),
      readOptionalNumber(record, "created_at_ms"),
    ]),
  );
  return decodeReportSummaryList(value).map((report) => ({
    ...report,
    capturedAt: timestampById.get(report.reportId) ?? null,
  }));
}

export function reportTitle(title: string, scope: string, id: string, projectName: string | null) {
  const prefix = `${scope} `;
  if (title !== id && !(title.startsWith(prefix) && isValidUuid(title.slice(prefix.length)))) {
    return title;
  }
  const fallback = scopes[scope]?.report ?? "Rapport";
  return scope === "project" && projectName ? `${fallback} ${projectName}` : fallback;
}

export function reportScopeLabel(scope: string): string {
  return scopes[scope]?.label ?? "Rapport";
}

export function reportStatusLabel(status: string): string {
  if (status === "complete") return "Complet";
  if (status.includes("unknown")) return "Résultat incertain";
  if (status === "partial") return "Partiel";
  return "État non renseigné";
}

export function reportDate(timestamp: number | null): string | undefined {
  if (timestamp === null) return undefined;
  const date = new Date(timestamp);
  if (!Number.isFinite(date.getTime())) return undefined;
  return new Intl.DateTimeFormat("fr-FR", { dateStyle: "medium", timeStyle: "medium" }).format(
    date,
  );
}

export function reportReference(id: string): string {
  return `#${id.slice(-12)}`;
}

export function reportChoiceLabel(
  report: Pick<ReportChoice, "reportId" | "title" | "scope" | "capturedAt">,
  projectName: string | null,
): string {
  return [
    reportReference(report.reportId),
    reportTitle(report.title, report.scope, report.reportId, projectName),
    reportDate(report.capturedAt),
  ]
    .filter(Boolean)
    .join(" · ");
}

export function reportSectionLabel(key: string): string {
  return sections[key]?.label ?? key;
}

function decodeSections(value: Record<string, unknown> | null) {
  return Object.entries(value ?? {})
    .filter(([key]) => key !== "requested")
    .map(([key, value]) => {
      const record = asOptionalRecord(value);
      const measures = Object.entries(sections[key]?.metrics ?? {}).flatMap(([path, label]) => {
        const [field, child] = path.split(".");
        if (!record || !field) return [];
        const parent = child ? asOptionalRecord(record[field]) : record;
        const number = parent ? readOptionalNumber(parent, child ?? field) : null;
        if (number === null) return [];
        // The JSON amount may already have rounded to a neighbouring integer.
        const cost = key === "costs" && (path === "reported_micros" || path === "reserved_micros");
        const value = cost && !Number.isSafeInteger(number) ? "Précision insuffisante" : number;
        return [{ key: path, label, value }];
      });
      return {
        key,
        label: reportSectionLabel(key),
        status: record ? readOptionalString(record, "status") : null,
        measures,
      };
    });
}

export type ReportSection = ReturnType<typeof decodeSections>[number];

export function decodeReportSnapshot(value: unknown) {
  const record = asRecord(value);
  const missing = Array.isArray(record.missing_sources)
    ? record.missing_sources.filter((source): source is string => typeof source === "string")
    : [];
  const rows = Array.isArray(record.rows)
    ? record.rows.flatMap((item, index) => {
        const row = asOptionalRecord(item);
        if (!row) return [];
        const key = readString(row, "key", "Ligne");
        const isReference = isValidUuid(key);
        return [
          {
            label: isReference ? `Action ${String(index + 1)}` : key,
            actionRef: isReference ? key : null,
            verdict: readString(row, "verdict", "unknown"),
            evidenceRef: readOptionalString(row, "evidence_ref"),
          },
        ];
      })
    : [];
  const sectionProjection = asOptionalRecord(record.sections);
  const requested = sectionProjection?.requested;
  const unavailableSections = Array.isArray(requested)
    ? requested.filter((name): name is string => typeof name === "string")
    : [];
  return {
    id: readString(record, "report_id"),
    title: readString(record, "title", "Rapport"),
    scope: readString(record, "scope", "project"),
    status: readString(record, "status"),
    capturedAt: readOptionalNumber(record, "created_at_ms"),
    sequence: readOptionalNumber(record, "as_of_sequence"),
    subject: readOptionalString(record, "subject_id"),
    contentHash: readOptionalString(record, "content_hash"),
    rows,
    missing,
    sections: decodeSections(sectionProjection),
    unavailableSections,
  };
}

export type ReportSnapshot = ReturnType<typeof decodeReportSnapshot>;

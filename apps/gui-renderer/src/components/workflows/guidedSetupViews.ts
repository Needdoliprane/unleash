// SPDX-License-Identifier: Apache-2.0

import type { GuidedPolicyModeChoice } from "../../ipc/guidedSetupSession";
import type { CommandReceipt } from "../../ipc/types";
import {
  asOptionalRecord,
  asRecord,
  decodeProjectList,
  decodeRecordList,
  readNumber,
  readOptionalNumber,
  readOptionalString,
  readString,
} from "../../spaces/shared";

export type GuidedResumeTarget = {
  readonly draftId: string;
  readonly name?: string;
  readonly templateVersionId?: string;
  readonly revision?: number;
  readonly state?: string;
  readonly nonce: number;
};

export type TemplateRow = {
  readonly id: string;
  readonly version: number;
  readonly mode: string | null;
  readonly status: string;
  readonly label: string;
  readonly summary: string;
  readonly prerequisites: readonly string[];
  readonly requiredSources: readonly string[];
  readonly recommended: boolean;
};

type ValidationStatusKind = "valid" | "invalid" | "needs_prerequisites" | "unknown";

type ValidationDiagnosticItem = {
  readonly code: string;
  readonly path: string;
  readonly severity: string;
  readonly message: string;
};

export type ValidationReportSummary = {
  readonly status: ValidationStatusKind;
  readonly diagnostics: readonly ValidationDiagnosticItem[];
  readonly missingPrerequisites: readonly string[];
};

const Q20_TEMPLATE_META: Readonly<
  Record<string, { label: string; summary: string; recommended?: boolean }>
> = {
  "template.reconcile-csv": {
    label: "Rapprocher deux fichiers CSV",
    summary: "Sans dépôt ni agent · complétion mécanique",
    recommended: true,
  },
  "template.replay-rows": {
    label: "Rejouer une procédure publiée ligne par ligne",
    summary: "Traitement ligne par ligne · navigateur requis si l’action l’exige",
  },
  "template.supervised-report": {
    label: "Rapport avec supervision par blocs",
    summary: "Max 1 appel / 1 USD · fournisseur actif requis",
  },
  "template.learn-browser": {
    label: "Apprendre une procédure navigateur",
    summary: "Mandat de conception 2 USD · runtime navigateur requis",
  },
  "template.dev-merge-only": {
    label: "Développer puis intégrer (merge-only)",
    summary: "Workflow de développement sans test ni audit imposé · dépôt enregistré requis",
  },
  "template.dev-feature": {
    label: "Feature parallèle et intégration décidée",
    summary: "Workflow de développement parallèle · dépôt enregistré requis",
  },
};

export function decodeTemplates(value: unknown): TemplateRow[] {
  const rows = decodeRecordList(value, ["templates", "items"]);
  return rows.map((row) => {
    const id = readOptionalString(row, "template_id") ?? readOptionalString(row, "id");
    if (!id) {
      throw new Error("template_id absent");
    }
    const meta = Q20_TEMPLATE_META[id];
    const mode = readOptionalString(row, "mode") ?? readOptionalString(row, "model_policy");
    const prerequisites = Array.isArray(row.prerequisites)
      ? row.prerequisites.filter((item): item is string => typeof item === "string")
      : [];
    return {
      id,
      version: readNumber(row, "version", 1),
      mode,
      status: readString(row, "status", "ready"),
      label: readOptionalString(row, "label") ?? meta?.label ?? id,
      summary: meta?.summary ?? readOptionalString(row, "description") ?? "Préparation guidée",
      prerequisites,
      requiredSources: readStringArray(row, "required_sources"),
      recommended: row.recommended === true || meta?.recommended === true,
    };
  });
}

export function splitNonEmptyLines(raw: string): string[] {
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

export function parseParametersObject(
  raw: string,
): { ok: true; value: Record<string, unknown> } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: true, value: {} };
  }
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      return { ok: false, error: "Les paramètres doivent être un objet JSON (ex: {})." };
    }
    return { ok: true, value: parsed as Record<string, unknown> };
  } catch {
    return { ok: false, error: "JSON des paramètres invalide." };
  }
}

export function parseOptionalMicros(
  raw: string,
): { ok: true; value: number | null } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: true, value: null };
  }
  const num = /^\d+$/u.test(trimmed) ? Number(trimmed) : Number.NaN;
  if (!Number.isSafeInteger(num)) {
    return { ok: false, error: "Le budget maximal doit être un entier >= 0 (micro-USD)." };
  }
  return { ok: true, value: num };
}

export function mapModeToModelPolicy(mode: string | null): "forbidden" | "allowed_bounded" | null {
  if (mode === "forbidden" || mode === "replay_forbidden" || mode === "replay") {
    return "forbidden";
  }
  if (
    mode === "supervised" ||
    mode === "allowed_bounded" ||
    mode === "dev_workflow" ||
    mode === "development"
  ) {
    return "allowed_bounded";
  }
  return null;
}

export function normalizePolicyChoice(raw: string | null): GuidedPolicyModeChoice {
  if (raw === "forbidden" || raw === "supervised" || raw === "dev_workflow") {
    return raw;
  }
  if (raw === "allowed_bounded") {
    return "supervised";
  }
  return "";
}

export function extractValidationIdFromReceipt(receipt: CommandReceipt | null): string | null {
  if (!receipt?.result_ref) {
    return null;
  }
  const prefix = "guided-validation:";
  if (receipt.result_ref.startsWith(prefix)) {
    const id = receipt.result_ref.slice(prefix.length).trim();
    return id.length > 0 ? id : null;
  }
  return null;
}

export function extractPreviewRevision(data: Record<string, unknown>): number | null {
  const direct = readOptionalNumber(data, "draft_revision");
  if (direct !== null && direct > 0) {
    return direct;
  }
  const inputRefs = Array.isArray(data.input_refs) ? data.input_refs : [];
  for (const entry of inputRefs) {
    const rec = asOptionalRecord(entry);
    if (rec && readOptionalString(rec, "kind") === "guided_setup_draft") {
      const verStr = readOptionalString(rec, "version");
      if (verStr) {
        const parsed = Number(verStr);
        if (Number.isSafeInteger(parsed) && parsed > 0) {
          return parsed;
        }
      }
    }
  }
  return null;
}

export function stringListField(rec: Record<string, unknown>, key: string): string | null {
  const val = rec[key];
  if (!Array.isArray(val)) {
    return null;
  }
  const items = val.filter((entry): entry is string => typeof entry === "string");
  return items.join("\n");
}

export function readStringArray(rec: Record<string, unknown>, key: string): string[] {
  const raw = rec[key];
  if (!Array.isArray(raw)) {
    return [];
  }
  return raw.filter((v): v is string => typeof v === "string" && v.length > 0);
}

type DecodedGuidedValidation = {
  readonly validationId: string | null;
  readonly draftRevision: number | null;
  readonly contentHash: string | null;
  readonly previewDigest: string | null;
  readonly report: ValidationReportSummary;
};

export function defaultFieldsForTemplate(templateId: string): {
  readonly goalText: string;
  readonly completionCriteriaText: string;
  readonly sourcesText: string;
  readonly parametersJson: string;
  readonly policyMode: GuidedPolicyModeChoice;
  readonly providerProfileRef: string;
  readonly budgetMicrosText: string;
  readonly policyRefsText: string;
} {
  if (templateId === "template.reconcile-csv") {
    return {
      goalText: "Rapprocher deux fichiers CSV sans appel modèle",
      completionCriteriaText: "Écarts rapprochés sans anomalie bloquante",
      sourcesText: "",
      parametersJson: "{}",
      policyMode: "",
      providerProfileRef: "",
      budgetMicrosText: "",
      policyRefsText: "",
    };
  }
  return {
    goalText: "",
    completionCriteriaText: "",
    sourcesText: "",
    parametersJson: "{}",
    policyMode: "",
    providerProfileRef: "",
    budgetMicrosText: "",
    policyRefsText: "",
  };
}

export function decodeGuidedValidationResult(
  result: unknown,
  fallbackValidationId: string | null = null,
): DecodedGuidedValidation {
  const valRec = asRecord(result);
  const validationId = readOptionalString(valRec, "validation_id") ?? fallbackValidationId;
  const rawStatus = readOptionalString(valRec, "status");
  const status: ValidationStatusKind =
    rawStatus === "valid" || rawStatus === "invalid" || rawStatus === "needs_prerequisites"
      ? rawStatus
      : "unknown";
  const parsedDiagnostics = Array.isArray(valRec.diagnostics)
    ? valRec.diagnostics.flatMap((entry) => {
        const d = asOptionalRecord(entry);
        if (!d) {
          return [];
        }
        return [
          {
            code: readString(d, "code", "DIAGNOSTIC"),
            path: readString(d, "path", ""),
            severity: readString(d, "severity", "info"),
            message: readString(d, "message", ""),
          },
        ];
      })
    : [];
  const diagnostics =
    status === "unknown" && parsedDiagnostics.length === 0
      ? [
          {
            code: "VALIDATION_STATUS_UNKNOWN",
            path: "status",
            severity: "error",
            message: `Statut de validation absent ou inconnu (${rawStatus ?? "absent"}) — application bloquée.`,
          },
        ]
      : parsedDiagnostics;
  const missingPrerequisites = Array.isArray(valRec.missing_prerequisites)
    ? valRec.missing_prerequisites.filter((p): p is string => typeof p === "string")
    : [];
  return {
    validationId,
    draftRevision: readOptionalNumber(valRec, "draft_revision"),
    contentHash: readOptionalString(valRec, "content_hash"),
    previewDigest: readOptionalString(valRec, "preview_digest"),
    report: { status, diagnostics, missingPrerequisites },
  };
}

export function decodeSourceOptions(value: unknown) {
  const sources = decodeProjectList([value])[0]?.sources ?? [];
  return sources
    .filter((source) => Boolean(source.pathOrUri.trim()))
    .map((source) => ({
      value: source.pathOrUri,
      label: source.label || source.pathOrUri,
      keywords: [source.pathOrUri],
    }));
}

// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useRef, useState } from "react";
import { Button, Dialog, Heading, Modal, ModalOverlay } from "react-aria-components";
import { Check, ChevronRight, Clock, Copy, FileCode2, X } from "lucide-react";
import { HumanTime } from "./HumanTime";
import { looksLikeMachineId } from "./humanIdentity";
import { useToast } from "./ToastProvider";

export type StructuredBadge = {
  readonly label: string;
  readonly tone?: "default" | "success" | "attention" | "danger" | "info";
};

export type StructuredField = {
  readonly label: string;
  readonly value: string | number | boolean | null | undefined;
  readonly timestamp?: string | number | null | undefined;
  readonly mono?: boolean;
};

export type StructuredTimelineStep = {
  readonly id: string;
  readonly title: string;
  readonly detail?: string | null | undefined;
  readonly timestamp?: string | number | null | undefined;
  readonly tone?: "default" | "success" | "attention" | "danger";
};

export type StructuredDiffBlock = {
  readonly before: string;
  readonly after: string;
  readonly beforeLabel?: string;
  readonly afterLabel?: string;
};

const HUMAN_KEY_LABELS: Readonly<Record<string, string>> = {
  status: "Statut",
  state: "État",
  mode: "Mode",
  name: "Nom",
  title: "Titre",
  description: "Description",
  reason: "Motif",
  phase: "Étape",
  outcome: "Résultat",
  model: "Modèle",
  provider_kind: "Fournisseur",
  data_locality: "Localité des données",
  placement_class: "Hébergement",
  model_policy: "Politique IA",
  workflow_id: "Procédure",
  version: "Version",
  revision: "Révision",
  scope: "Portée",
  scope_kind: "Portée",
  classification: "Catégorie",
  decision: "Décision",
  verdict: "Verdict",
  duration_ms: "Durée (ms)",
  latency_ms: "Latence (ms)",
  count: "Nombre",
  total: "Total",
  step_count: "Étapes",
  steps: "Étapes",
  nodes: "Étapes",
  actions: "Actions",
  warnings: "Avertissements",
  errors: "Erreurs",
  diagnostics: "Diagnostics",
};

function humanizeKey(key: string): string {
  const mapped = HUMAN_KEY_LABELS[key];
  if (mapped) return mapped;
  const cleaned = key.replace(/[_-]+/g, " ").trim();
  return cleaned.length > 0 ? cleaned.charAt(0).toUpperCase() + cleaned.slice(1) : key;
}

function summarizeScalar(value: unknown, includeIdentifiers = false): string {
  if (value === null || value === undefined) return "Non renseigné";
  if (typeof value === "boolean") return value ? "Oui" : "Non";
  if (typeof value === "number") return value.toLocaleString("fr-FR");
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (trimmed === "") return "Vide";
    if (!includeIdentifiers && looksLikeMachineId(trimmed)) {
      return "Référence interne (voir source technique)";
    }
    return trimmed.length > 140 ? `${trimmed.slice(0, 137)}…` : trimmed;
  }
  if (Array.isArray(value)) {
    return `${String(value.length)} ${value.length > 1 ? "éléments" : "élément"}`;
  }
  if (typeof value === "object") {
    const count = Object.keys(value).length;
    return `${String(count)} ${count > 1 ? "propriétés" : "propriété"}`;
  }
  return "Donnée structurée";
}

export function extractStructuredFields(
  data: unknown,
  maxFields = 14,
  includeIdentifiers = false,
): StructuredField[] {
  if (data === null || data === undefined) return [];
  const fields: StructuredField[] = [];
  const pushEntry = (label: string, val: unknown, depth: number) => {
    if (val === null || val === undefined || fields.length >= maxFields) return;
    if (Array.isArray(val)) {
      if (depth < 2 && val.length > 0 && val.length <= 4) {
        val.forEach((item, idx) => {
          pushEntry(`${label} #${String(idx + 1)}`, item, depth + 1);
        });
        return;
      }
      fields.push({ label, value: summarizeScalar(val, includeIdentifiers) });
      return;
    }
    if (typeof val === "object") {
      const entries = Object.entries(val as Record<string, unknown>).filter(
        ([, v]) => v !== null && v !== undefined,
      );
      if (depth < 2 && entries.length > 0 && entries.length <= 6) {
        for (const [subKey, subVal] of entries) {
          if (
            !includeIdentifiers &&
            /(?:^|_)(?:uuid|id|digest|hash|sha256|sub|token|secret)$/i.test(subKey) &&
            typeof subVal === "string" &&
            looksLikeMachineId(subVal)
          ) {
            continue;
          }
          pushEntry(`${label} · ${humanizeKey(subKey)}`, subVal, depth + 1);
          if (fields.length >= maxFields) break;
        }
        return;
      }
      fields.push({ label, value: summarizeScalar(val, includeIdentifiers) });
      return;
    }
    fields.push({
      label,
      value: summarizeScalar(val, includeIdentifiers),
      mono: includeIdentifiers && typeof val === "string" && looksLikeMachineId(val),
    });
  };

  if (Array.isArray(data)) {
    data.slice(0, 4).forEach((item, idx) => {
      pushEntry(`Entrée ${String(idx + 1)}`, item, 1);
    });
    return fields;
  }
  if (typeof data !== "object") {
    return [{ label: "Valeur", value: summarizeScalar(data, includeIdentifiers) }];
  }
  for (const [key, val] of Object.entries(data as Record<string, unknown>)) {
    if (val === null || val === undefined) continue;
    if (
      !includeIdentifiers &&
      /(?:^|_)(?:uuid|id|digest|hash|sha256|sub|token|secret)$/i.test(key) &&
      typeof val === "string" &&
      looksLikeMachineId(val)
    ) {
      continue;
    }
    pushEntry(humanizeKey(key), val, 0);
    if (fields.length >= maxFields) break;
  }
  return fields;
}

export function computeSimpleLineDiff(
  before: string,
  after: string,
): readonly { readonly kind: "same" | "remove" | "add"; readonly line: string }[] {
  const a = before.split("\n");
  const b = after.split("\n");
  const bSet = new Set(b);
  const aSet = new Set(a);
  const rows: { readonly kind: "same" | "remove" | "add"; readonly line: string }[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length || j < b.length) {
    const la = a[i];
    const lb = b[j];
    if (la !== undefined && lb !== undefined && la === lb) {
      rows.push({ kind: "same", line: la });
      i += 1;
      j += 1;
    } else if (la !== undefined && !bSet.has(la)) {
      rows.push({ kind: "remove", line: la });
      i += 1;
    } else if (lb !== undefined && !aSet.has(lb)) {
      rows.push({ kind: "add", line: lb });
      j += 1;
    } else {
      if (la !== undefined) {
        rows.push({ kind: "remove", line: la });
        i += 1;
      }
      if (lb !== undefined) {
        rows.push({ kind: "add", line: lb });
        j += 1;
      }
    }
  }
  return rows;
}

export function VisualDiffView({ diff }: { readonly diff: StructuredDiffBlock }) {
  const rows = computeSimpleLineDiff(diff.before, diff.after);
  return (
    <div className="ui-diff-view" role="region" aria-label="Comparaison avant et après">
      <div className="ui-diff-header">
        <span className="ui-diff-pill ui-diff-pill-remove">{diff.beforeLabel ?? "Avant"}</span>
        <span className="ui-diff-pill ui-diff-pill-add">{diff.afterLabel ?? "Après"}</span>
      </div>
      <div className="ui-diff-lines">
        {rows.map((row, idx) => (
          <div key={idx} className={`ui-diff-line ui-diff-line-${row.kind}`}>
            <span className="ui-diff-gutter" aria-hidden="true">
              {row.kind === "add" ? "+" : row.kind === "remove" ? "−" : " "}
            </span>
            <code className="ui-diff-text">{row.line || " "}</code>
          </div>
        ))}
      </div>
    </div>
  );
}

/**
 * Vue structurée en ligne (cartes clé-valeur + source technique repliée par défaut).
 * Remplace tout affichage brut `<pre>{JSON.stringify(...)}</pre>`.
 */
export function StructuredDataView({
  title,
  data,
  fields,
  badges,
  timeline,
  diff,
  rawLabel = "Source technique",
  rawTestId,
  copyTestId,
  compact = false,
  includeIdentifiers = false,
}: {
  readonly title?: string | undefined;
  readonly data?: unknown;
  readonly fields?: readonly StructuredField[] | undefined;
  readonly badges?: readonly StructuredBadge[] | undefined;
  readonly timeline?: readonly StructuredTimelineStep[] | undefined;
  readonly diff?: StructuredDiffBlock | undefined;
  readonly rawLabel?: string;
  readonly rawTestId?: string;
  readonly copyTestId?: string;
  readonly compact?: boolean;
  readonly includeIdentifiers?: boolean;
}) {
  const [copied, setCopied] = useState(false);
  const [rawOpen, setRawOpen] = useState(false);
  const timerRef = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    },
    [],
  );

  const resolvedFields =
    fields && fields.length > 0 ? fields : extractStructuredFields(data, 14, includeIdentifiers);
  const rawText =
    typeof data === "string"
      ? data
      : data !== undefined && data !== null
        ? JSON.stringify(data, null, 2)
        : null;

  const { notify } = useToast();
  const copyRaw = useCallback(() => {
    const textToCopy =
      rawText ??
      resolvedFields
        .filter((f) => f.value !== null && f.value !== undefined)
        .map((f) => `${f.label}: ${String(f.value)}`)
        .join("\n");
    if (!textToCopy) return;
    const notifyFailure = () => {
      notify({
        title: "Copie indisponible",
        description: "Le presse-papiers requiert une connexion sécurisée (HTTPS ou localhost).",
        tone: "attention",
      });
    };
    try {
      const clipboard = typeof navigator !== "undefined" ? navigator.clipboard : undefined;
      if (!clipboard?.writeText) {
        notifyFailure();
        return;
      }
      void clipboard.writeText(textToCopy).then(() => {
        setCopied(true);
        notify({ title: "Détails copiés", tone: "success", durationMs: 2200 });
        if (timerRef.current !== null) window.clearTimeout(timerRef.current);
        timerRef.current = window.setTimeout(() => {
          setCopied(false);
        }, 1600);
      }, notifyFailure);
    } catch {
      notifyFailure();
    }
  }, [notify, rawText, resolvedFields]);

  return (
    <div className={compact ? "ui-struct-card ui-struct-card-compact" : "ui-struct-card"}>
      {title || (badges && badges.length > 0) || rawText ? (
        <div className="ui-struct-head">
          <div className="ui-struct-head-main">
            {title ? <strong className="ui-struct-title">{title}</strong> : null}
            {badges && badges.length > 0 ? (
              <div className="ui-struct-badges">
                {badges.map((badge) => (
                  <span
                    key={badge.label}
                    className={`badge ${
                      badge.tone === "success"
                        ? "badge-success"
                        : badge.tone === "attention"
                          ? "badge-attention"
                          : badge.tone === "danger"
                            ? "badge-danger"
                            : ""
                    }`}
                  >
                    {badge.label}
                  </span>
                ))}
              </div>
            ) : null}
          </div>
          {rawText || resolvedFields.length > 0 ? (
            <button
              type="button"
              className="ui-copy-id-btn ui-copy-id-btn-compact"
              data-testid={copyTestId}
              aria-label="Copier les informations"
              onClick={copyRaw}
            >
              {copied ? (
                <Check size={13} strokeWidth={2.2} aria-hidden="true" />
              ) : (
                <Copy size={13} strokeWidth={1.85} aria-hidden="true" />
              )}
              <span>{copied ? "Copié" : "Copier"}</span>
            </button>
          ) : null}
        </div>
      ) : null}

      {resolvedFields.length > 0 ? (
        <dl className="ui-struct-kv-grid">
          {resolvedFields.map((field) => {
            if (
              (field.value === null || field.value === undefined || String(field.value) === "") &&
              !field.timestamp
            ) {
              return null;
            }
            return (
              <div key={field.label} className="ui-struct-kv-item">
                <dt>{field.label}</dt>
                <dd className={field.mono ? "mono" : undefined}>
                  {field.timestamp ? (
                    <HumanTime value={field.timestamp} />
                  ) : typeof field.value === "boolean" ? (
                    field.value ? (
                      "Oui"
                    ) : (
                      "Non"
                    )
                  ) : (
                    String(field.value)
                  )}
                </dd>
              </div>
            );
          })}
        </dl>
      ) : null}

      {timeline && timeline.length > 0 ? (
        <ol className="ui-struct-timeline" aria-label="Chronologie">
          {timeline.map((step) => (
            <li
              key={step.id}
              className="ui-struct-timeline-item"
              data-tone={step.tone ?? "default"}
            >
              <span className="ui-struct-timeline-dot" aria-hidden="true" />
              <div className="ui-struct-timeline-body">
                <div className="ui-struct-timeline-top">
                  <strong>{step.title}</strong>
                  {step.timestamp ? (
                    <span className="ui-struct-timeline-time">
                      <Clock size={11} strokeWidth={2} aria-hidden="true" />
                      <HumanTime value={step.timestamp} />
                    </span>
                  ) : null}
                </div>
                {step.detail ? <p>{step.detail}</p> : null}
              </div>
            </li>
          ))}
        </ol>
      ) : null}

      {diff ? <VisualDiffView diff={diff} /> : null}

      {rawText ? (
        <div className="ui-tech-details ui-struct-raw">
          <button
            type="button"
            className="ui-tech-details-summary ui-struct-raw-btn"
            aria-expanded={rawOpen}
            data-testid={rawTestId}
            onClick={() => {
              setRawOpen((prev) => !prev);
            }}
          >
            <ChevronRight
              size={14}
              strokeWidth={2}
              className={rawOpen ? "ui-tech-chevron ui-tech-chevron-open" : "ui-tech-chevron"}
              aria-hidden="true"
            />
            <FileCode2 size={13} strokeWidth={1.85} aria-hidden="true" />
            <span>{rawLabel}</span>
          </button>
          {rawOpen ? (
            <div className="ui-tech-details-body" data-testid="structured-detail-raw">
              <code className="ui-struct-raw-code">{rawText}</code>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

export function StructuredDetailModal({
  isOpen,
  onClose,
  title,
  subtitle,
  badges,
  fields,
  timeline,
  diff,
  rawData,
}: {
  readonly isOpen: boolean;
  readonly onClose: () => void;
  readonly title: string;
  readonly subtitle?: string | undefined;
  readonly badges?: readonly StructuredBadge[] | undefined;
  readonly fields?: readonly StructuredField[] | undefined;
  readonly timeline?: readonly StructuredTimelineStep[] | undefined;
  readonly diff?: StructuredDiffBlock | undefined;
  readonly rawData?: unknown;
}) {
  if (!isOpen) return null;

  return (
    <ModalOverlay
      className="ui-modal-backdrop"
      isOpen={isOpen}
      isDismissable
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <Modal className="ui-modal-shell ui-modal-lg">
        <Dialog
          className="ui-modal-dialog"
          aria-label={title}
          data-testid="structured-detail-modal"
        >
          <div className="ui-modal-header">
            <div className="ui-modal-heading">
              <Heading slot="title" className="ui-modal-title">
                {title}
              </Heading>
              {subtitle ? <p className="ui-modal-subtitle">{subtitle}</p> : null}
            </div>
            <Button
              className="shell-icon-button ui-modal-close"
              data-testid="structured-detail-close"
              aria-label="Fermer la fenêtre de détail"
              onPress={onClose}
            >
              <X size={16} strokeWidth={1.85} aria-hidden="true" />
            </Button>
          </div>
          <div className="ui-modal-body">
            <StructuredDataView
              badges={badges}
              fields={fields}
              timeline={timeline}
              diff={diff}
              data={rawData}
              copyTestId="structured-detail-copy"
              rawTestId="structured-detail-raw-toggle"
            />
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}

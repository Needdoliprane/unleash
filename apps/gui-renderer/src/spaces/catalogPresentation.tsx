// SPDX-License-Identifier: Apache-2.0

import type { ReactNode } from "react";
import "./catalogPresentation.css";

export function CatalogHeader({
  id,
  title,
  description,
  actions,
}: {
  id: string;
  title: string;
  description: string;
  actions?: ReactNode;
}) {
  return (
    <header className="catalog-header">
      <div>
        <h2 id={id}>{title}</h2>
        <p>{description}</p>
      </div>
      {actions ? <div className="space-actions">{actions}</div> : null}
    </header>
  );
}

export function CatalogDetails({
  title,
  children,
  action = false,
}: {
  title: string;
  children: ReactNode;
  action?: boolean;
}) {
  return (
    <details className={action ? "catalog-details catalog-action" : "catalog-details"}>
      <summary>{title}</summary>
      <div className="catalog-details-body">{children}</div>
    </details>
  );
}

export function CatalogMeta({ rows }: { rows: ReadonlyArray<readonly [string, ReactNode]> }) {
  return (
    <dl className="catalog-meta">
      {rows.map(([label, value]) => (
        <div key={label}>
          <dt>{label}</dt>
          <dd>{value ?? "Non renseigné"}</dd>
        </div>
      ))}
    </dl>
  );
}

export function CatalogStatus({
  label,
  tone = "neutral",
}: {
  label: string;
  tone?: "neutral" | "success" | "attention" | "danger";
}) {
  return (
    <span className="catalog-status" data-tone={tone}>
      {label}
    </span>
  );
}

export function CatalogSteps({
  labels,
  activeStep,
  label,
}: {
  labels: readonly string[];
  activeStep?: number;
  label: string;
}) {
  return (
    <ol className="catalog-steps" aria-label={label}>
      {labels.map((step, index) => (
        <li
          key={`${String(index)}-${step}`}
          aria-current={activeStep === index ? "step" : undefined}
        >
          {step}
        </li>
      ))}
    </ol>
  );
}

export function fileLabel(path: string): string {
  return (
    path
      .split(/[\\/]+/)
      .filter(Boolean)
      .at(-1) ?? path
  );
}

export function branchLabel(branch: string): string {
  return branch.replace(/^refs\/heads\//, "");
}

export function dateLabel(timestamp: number): string | null {
  const date = new Date(timestamp);
  if (!Number.isFinite(date.getTime())) return null;
  return new Intl.DateTimeFormat("fr-FR", { dateStyle: "medium", timeStyle: "short" }).format(date);
}

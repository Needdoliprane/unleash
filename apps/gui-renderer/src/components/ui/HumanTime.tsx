// SPDX-License-Identifier: Apache-2.0

import { civilDayIndex } from "../../utils/civilDay";

const EXACT_DATE_FORMAT = new Intl.DateTimeFormat("fr-FR", {
  dateStyle: "medium",
  timeStyle: "medium",
});

const SHORT_DATE_FORMAT = new Intl.DateTimeFormat("fr-FR", {
  day: "numeric",
  month: "short",
  year: "numeric",
});

function toDate(value: string | number | Date): Date | null {
  const date = value instanceof Date ? value : new Date(value);
  return Number.isNaN(date.getTime()) ? null : date;
}

export function formatRelativeTimeFr(value: string | number | Date, nowMs = Date.now()): string {
  const date = toDate(value);
  if (!date) {
    return typeof value === "string" ? value : "Date inconnue";
  }
  const diffSeconds = Math.round((nowMs - date.getTime()) / 1000);
  if (diffSeconds < 0) {
    const aheadMin = Math.round(Math.abs(diffSeconds) / 60);
    if (aheadMin < 1) return "dans quelques secondes";
    if (aheadMin < 60) return `dans ${String(aheadMin)} min`;
    return SHORT_DATE_FORMAT.format(date);
  }
  if (diffSeconds < 45) return "à l’instant";
  const diffMin = Math.round(diffSeconds / 60);
  if (diffMin < 60) return `il y a ${String(diffMin)} min`;
  const diffHours = Math.round(diffMin / 60);
  if (diffHours < 24) return `il y a ${String(diffHours)} h`;
  const diffDays = civilDayIndex(nowMs) - civilDayIndex(date.getTime());
  if (diffDays === 0) return "aujourd’hui";
  if (diffDays === 1) return "hier";
  if (diffDays === 2) return "avant-hier";
  if (diffDays < 30) return `il y a ${String(diffDays)} j`;
  return SHORT_DATE_FORMAT.format(date);
}

export function formatExactTimeFr(value: string | number | Date): string {
  const date = toDate(value);
  if (!date) return typeof value === "string" ? value : "";
  return EXACT_DATE_FORMAT.format(date);
}

export function HumanTime({
  value,
  className,
  prefix,
}: {
  readonly value: string | number | Date;
  readonly className?: string;
  readonly prefix?: string;
}) {
  const date = toDate(value);
  if (!date) {
    return <span className={className}>{typeof value === "string" ? value : "Date inconnue"}</span>;
  }
  const iso = date.toISOString();
  const exact = EXACT_DATE_FORMAT.format(date);
  const relative = formatRelativeTimeFr(date);
  return (
    <time
      dateTime={iso}
      title={`${exact} (${iso})`}
      className={className ? `human-time ${className}` : "human-time"}
    >
      {prefix ? `${prefix} ${relative}` : relative}
    </time>
  );
}

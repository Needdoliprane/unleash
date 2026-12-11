// SPDX-License-Identifier: Apache-2.0

import { Bar, BarChart, Tooltip, XAxis, YAxis } from "recharts";
import { CheckCircle2, Circle, Clock, PauseCircle, XCircle } from "lucide-react";
import { ChartFrame } from "./ChartFrame";
import {
  CHART_TOOLTIP_ITEM_STYLE,
  CHART_TOOLTIP_LABEL_STYLE,
  CHART_TOOLTIP_STYLE,
  prefersReducedMotion,
} from "./chartHelpers";

const STAGE_ORDER = [
  { key: "prepared", label: "Préparation" },
  { key: "running", label: "Exécution" },
  { key: "completed", label: "Terminé" },
] as const;

function resolveStageIndex(state: string): number {
  const s = state.toLowerCase();
  if (s === "completed" || s === "succeeded" || s === "réussi" || s === "terminé") return 2;
  if (
    s === "running" ||
    s === "active" ||
    s === "paused" ||
    s === "waiting_approval" ||
    s === "blocked" ||
    s === "en cours" ||
    s === "en pause" ||
    s === "bloqué" ||
    s === "en attente d’approbation"
  )
    return 1;
  if (
    s === "failed" ||
    s === "cancelled" ||
    s === "aborted" ||
    s === "en erreur" ||
    s === "échec" ||
    s === "annulé"
  )
    return 1;
  return 0;
}

export function WorkflowRunFlowChart({
  state,
  stepCount,
  batchCompleted,
  batchFailed,
  batchTotal,
}: {
  readonly state: string;
  readonly stepCount?: number;
  readonly batchCompleted?: number;
  readonly batchFailed?: number;
  readonly batchTotal?: number;
}) {
  const animate = !prefersReducedMotion();
  const normalized = state.toLowerCase();
  const currentIdx = resolveStageIndex(normalized);
  const isTerminalFailure =
    normalized === "failed" ||
    normalized === "cancelled" ||
    normalized === "aborted" ||
    normalized === "en erreur" ||
    normalized === "échec" ||
    normalized === "annulé";
  const isPaused =
    normalized === "paused" ||
    normalized === "waiting_approval" ||
    normalized === "blocked" ||
    normalized === "en pause" ||
    normalized === "bloqué" ||
    normalized === "en attente d’approbation";

  const hasBatch = typeof batchTotal === "number" && batchTotal > 0;
  const completed = batchCompleted ?? 0;
  const failed = batchFailed ?? 0;
  const remaining = hasBatch ? Math.max(0, batchTotal - completed - failed) : 0;

  const batchData = hasBatch
    ? [
        { label: "Réussis", count: completed, fill: "var(--color-success)" },
        { label: "Échoués", count: failed, fill: "var(--color-danger)" },
        { label: "Restants", count: remaining, fill: "var(--color-text-secondary)" },
      ]
    : [];

  return (
    <figure
      className="ui-chart-card ui-chart-card-compact"
      data-testid="workflow-run-flow-chart"
      aria-label={`Progression du workflow : état ${state}`}
    >
      <div className="ui-chart-header">
        <div>
          <span className="ui-chart-kicker">Chronologie d’exécution</span>
          {typeof stepCount === "number" && stepCount > 0 ? (
            <span className="ui-chart-metric-unit">
              {stepCount} étape{stepCount > 1 ? "s" : ""} dans le flux
            </span>
          ) : null}
        </div>
      </div>

      <ol className="ui-flow-steps">
        {STAGE_ORDER.map((stage, index) => {
          const isDone =
            index < currentIdx ||
            (index === 2 &&
              (normalized === "completed" ||
                normalized === "succeeded" ||
                normalized === "réussi" ||
                normalized === "terminé"));
          const isCurrent = index === currentIdx && !isDone;
          const status = isDone
            ? "done"
            : isCurrent
              ? isTerminalFailure
                ? "failed"
                : isPaused
                  ? "paused"
                  : "active"
              : "upcoming";
          return (
            <li key={stage.key} className="ui-flow-step" data-status={status}>
              <span className="ui-flow-step-icon" aria-hidden="true">
                {status === "done" ? (
                  <CheckCircle2 size={16} strokeWidth={2} />
                ) : status === "failed" ? (
                  <XCircle size={16} strokeWidth={2} />
                ) : status === "paused" ? (
                  <PauseCircle size={16} strokeWidth={2} />
                ) : status === "active" ? (
                  <Clock size={16} strokeWidth={2} />
                ) : (
                  <Circle size={16} strokeWidth={1.75} />
                )}
              </span>
              <span className="ui-flow-step-label">{stage.label}</span>
            </li>
          );
        })}
      </ol>

      {hasBatch ? (
        <ChartFrame height={110} defaultWidth={320}>
          {({ width, height }) => (
            <BarChart
              width={width}
              height={height}
              data={batchData}
              layout="vertical"
              margin={{ top: 4, right: 14, left: 0, bottom: 0 }}
            >
              <XAxis
                type="number"
                allowDecimals={false}
                tick={{ fill: "var(--color-text-secondary)", fontSize: 11 }}
                axisLine={false}
                tickLine={false}
              />
              <YAxis
                type="category"
                dataKey="label"
                width={76}
                tick={{ fill: "var(--color-text-secondary)", fontSize: 11.5 }}
                axisLine={false}
                tickLine={false}
              />
              <Tooltip
                cursor={{ fill: "var(--color-surface-subtle)", opacity: 0.5 }}
                formatter={(val) => [String(val ?? 0), "Éléments"]}
                contentStyle={CHART_TOOLTIP_STYLE}
                labelStyle={CHART_TOOLTIP_LABEL_STYLE}
                itemStyle={CHART_TOOLTIP_ITEM_STYLE}
              />
              <Bar dataKey="count" radius={[0, 6, 6, 0]} barSize={16} isAnimationActive={animate} />
            </BarChart>
          )}
        </ChartFrame>
      ) : null}
    </figure>
  );
}

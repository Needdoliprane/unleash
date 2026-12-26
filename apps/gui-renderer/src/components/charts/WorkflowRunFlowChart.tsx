// SPDX-License-Identifier: Apache-2.0

import { useEffect, useRef, useState } from "react";
import { Bar, BarChart, Tooltip, XAxis, YAxis } from "recharts";
import { CheckCircle2, Circle, Clock, PauseCircle, ShieldAlert, XCircle } from "lucide-react";
import { workflowStateLabel } from "../workflows/workflowGraphModel";
import { ChartFrame } from "./ChartFrame";
import {
  CHART_TOOLTIP_ITEM_STYLE,
  CHART_TOOLTIP_LABEL_STYLE,
  CHART_TOOLTIP_STYLE,
  prefersReducedMotion,
} from "./chartHelpers";

export type LiveWorkflowStepState =
  | "pending"
  | "running"
  | "awaiting_approval"
  | "succeeded"
  | "failed"
  | "awaiting_decision"
  | "waiting_evidence"
  | "blocked"
  | "paused"
  | "outcome_unknown";

export function isLiveStepWaiting(state: LiveWorkflowStepState): boolean {
  return state !== "running" && state !== "succeeded" && state !== "failed" && state !== "pending";
}

export type LiveWorkflowStepProgress = {
  readonly id: string;
  readonly label: string;
  readonly state: LiveWorkflowStepState;
  readonly detail?: string;
};

const LIVE_STEP_STATE_LABELS: Readonly<Record<LiveWorkflowStepState, string>> = {
  pending: "En attente",
  running: "En cours",
  awaiting_approval: "Approbation requise",
  awaiting_decision: workflowStateLabel("awaiting_decision"),
  waiting_evidence: workflowStateLabel("waiting_evidence"),
  blocked: workflowStateLabel("blocked"),
  paused: workflowStateLabel("paused"),
  outcome_unknown: workflowStateLabel("outcome_unknown"),
  succeeded: "Terminé",
  failed: "Échec",
};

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
    s === "cancelling" ||
    s === "annulation en cours" ||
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
  runId,
  state,
  stepCount,
  batchCompleted,
  batchFailed,
  batchTotal,
  liveSteps = [],
}: {
  readonly runId?: string;
  readonly state: string;
  readonly stepCount?: number;
  readonly batchCompleted?: number;
  readonly batchFailed?: number;
  readonly batchTotal?: number;
  readonly liveSteps?: readonly LiveWorkflowStepProgress[];
}) {
  const animate = !prefersReducedMotion();
  const activePillRef = useRef<HTMLLIElement>(null);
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

  const hasLiveSteps = liveSteps.length > 0;
  const totalLiveSteps = Math.max(liveSteps.length, typeof stepCount === "number" ? stepCount : 0);
  const completedLiveSteps = liveSteps.filter((step) => step.state === "succeeded").length;
  const activeLiveStep =
    liveSteps.find((step) => step.state === "running" || isLiveStepWaiting(step.state)) ??
    liveSteps.find((step) => step.state === "failed") ??
    null;
  const isTerminalSuccess =
    normalized === "completed" ||
    normalized === "succeeded" ||
    normalized === "réussi" ||
    normalized === "terminé";
  const rawProgressPercent = isTerminalSuccess
    ? 100
    : hasLiveSteps
      ? Math.min(95, Math.round((completedLiveSteps / Math.max(1, totalLiveSteps)) * 100))
      : hasBatch
        ? Math.min(95, Math.round((completed / Math.max(1, batchTotal)) * 100))
        : currentIdx === 1
          ? 5
          : 0;

  const [monotoneFloor, setMonotoneFloor] = useState<{
    readonly runId: string;
    readonly percent: number;
  } | null>(null);

  const sameRunFloor =
    runId !== undefined && monotoneFloor?.runId === runId && currentIdx > 0
      ? monotoneFloor.percent
      : 0;
  const progressPercent = isTerminalSuccess
    ? 100
    : runId !== undefined && currentIdx > 0
      ? Math.min(95, Math.max(rawProgressPercent, sameRunFloor))
      : rawProgressPercent;

  if (runId !== undefined) {
    if (currentIdx === 0) {
      if (
        monotoneFloor !== null &&
        (monotoneFloor.runId !== runId || monotoneFloor.percent !== 0)
      ) {
        setMonotoneFloor({ runId, percent: 0 });
      }
    } else if (
      !isTerminalSuccess &&
      (monotoneFloor?.runId !== runId || progressPercent > monotoneFloor.percent)
    ) {
      setMonotoneFloor({ runId, percent: progressPercent });
    }
  }

  useEffect(() => {
    const el = activePillRef.current;
    if (el && typeof el.scrollIntoView === "function") {
      el.scrollIntoView({
        behavior: animate ? "smooth" : "auto",
        block: "nearest",
        inline: "center",
      });
    }
  }, [activeLiveStep?.id, animate]);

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
          {totalLiveSteps > 0 ? (
            <span className="ui-chart-metric-unit">
              {hasLiveSteps
                ? `${String(completedLiveSteps)} / ${String(totalLiveSteps)} étape${totalLiveSteps > 1 ? "s" : ""} terminée${completedLiveSteps > 1 ? "s" : ""}`
                : `${String(totalLiveSteps)} étape${totalLiveSteps > 1 ? "s" : ""} dans le flux`}
            </span>
          ) : null}
        </div>
        <span className="ui-flow-progress-pct" aria-hidden="true">
          {String(progressPercent)} %
        </span>
      </div>

      <div
        className="ui-flow-progress-track"
        role="progressbar"
        data-testid="workflow-run-progress-bar"
        aria-label="Avancement global du workflow"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={progressPercent}
      >
        <div
          className="ui-flow-progress-fill"
          data-status={
            isTerminalFailure
              ? "failed"
              : isPaused
                ? "paused"
                : progressPercent >= 100
                  ? "done"
                  : "active"
          }
          style={{ width: `${String(progressPercent)}%` }}
        />
      </div>

      {activeLiveStep ? (
        <div
          className="ui-flow-active-callout"
          data-testid="workflow-active-step-callout"
          data-step-state={activeLiveStep.state}
          data-step-waiting={isLiveStepWaiting(activeLiveStep.state)}
          role="status"
          aria-live="polite"
        >
          <span className="ui-flow-active-dot" aria-hidden="true" />
          <strong>{activeLiveStep.label}</strong>
          <span className="ui-flow-active-state-label">
            {LIVE_STEP_STATE_LABELS[activeLiveStep.state]}
            {activeLiveStep.detail ? ` · ${activeLiveStep.detail}` : ""}
          </span>
        </div>
      ) : null}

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

      {hasLiveSteps ? (
        <ol
          className="ui-flow-live-strip"
          data-testid="workflow-live-steps-strip"
          aria-label="Étapes détaillées en cours d’exécution"
        >
          {liveSteps.map((step, idx) => {
            const isActiveTarget = activeLiveStep?.id === step.id;
            return (
              <li
                key={step.id}
                ref={isActiveTarget ? activePillRef : undefined}
                className="ui-flow-live-pill"
                data-step-id={step.id}
                data-step-state={step.state}
                data-step-waiting={isLiveStepWaiting(step.state)}
                title={LIVE_STEP_STATE_LABELS[step.state]}
                aria-current={step.state === "running" ? "step" : undefined}
              >
                <span className="ui-flow-live-pill-icon" aria-hidden="true">
                  {step.state === "succeeded" ? (
                    <CheckCircle2 size={14} strokeWidth={2} />
                  ) : step.state === "failed" ? (
                    <XCircle size={14} strokeWidth={2} />
                  ) : step.state === "awaiting_approval" ? (
                    <ShieldAlert size={14} strokeWidth={2} />
                  ) : isLiveStepWaiting(step.state) ? (
                    <PauseCircle size={14} strokeWidth={2} />
                  ) : step.state === "running" ? (
                    <Clock size={14} strokeWidth={2} />
                  ) : (
                    <Circle size={14} strokeWidth={1.75} />
                  )}
                </span>
                <span className="ui-flow-live-pill-index">{String(idx + 1)}</span>
                <span className="ui-flow-live-pill-label">{step.label}</span>
              </li>
            );
          })}
        </ol>
      ) : null}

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
                domain={[0, batchTotal]}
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
              <Bar dataKey="count" radius={[0, 6, 6, 0]} barSize={16} isAnimationActive={false} />
            </BarChart>
          )}
        </ChartFrame>
      ) : null}
    </figure>
  );
}

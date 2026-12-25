// SPDX-License-Identifier: Apache-2.0
import {
  type SubmitEvent,
  useCallback,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Button } from "react-aria-components";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import { ProjectContext } from "../ipc/projectContext";
import { useRuntimeContext } from "../ipc/runtimeContext";
import { list, number, record, text } from "../ipc/projections";
import type { GuiCommandInput, GuiQueryInput, TransportAdapter } from "../ipc/types";
import { type Reading, useIpcRead } from "../ipc/useIpcRead";
import { newUuid, UUID_PATTERN } from "../ipc/uuid";
import {
  RunControlFeedbackBanner,
  type RunControlFeedbackState,
  executeRunControlWithRetry,
  decodeRecordList,
  asOptionalRecord,
  readString,
  readNumber,
  formatEnumLabel,
  inspectRunControlReceipt,
  isValidUuid,
  useProjectDirectory,
} from "../spaces/shared";
import { GitBranch } from "lucide-react";
import { SmartField } from "./SmartField";
import {
  WorkflowRunFlowChart,
  type LiveWorkflowStepProgress,
  type LiveWorkflowStepState,
} from "./charts/WorkflowRunFlowChart";
import { EmptyState } from "./ui/EmptyState";
import { StructuredDataView, StructuredDetailModal } from "./ui/StructuredDetailModal";
import { PublishedWorkflowGraph } from "./workflows/PublishedWorkflowGraph";
import { workflowLabel } from "./workflows/workflowGraphModel";
import { WorkflowRunCreateForm } from "./WorkflowRunCreateForm";
import "./WorkflowRunPanel.css";

const RUN_STATES = new Map([
  ["prepared", "Préparé"],
  ["running", "En cours"],
  ["paused", "En pause"],
  ["blocked", "Bloqué"],
  ["cancelling", "Annulation en cours"],
  ["cancelled", "Annulé"],
  ["succeeded", "Réussi"],
  ["failed", "Échec"],
]);
const RUN_PURPOSES = new Map([
  ["operational", "Opérationnel"],
  ["evaluation", "Évaluation"],
]);
const AUTOMATION_MODES = new Map([
  ["replay", "Rejeu déterministe"],
  ["supervised", "Supervisé par blocs"],
  ["review", "Revue contrôlée"],
]);
const OPAQUE_SEAL_ID_PATTERN = /^(?:av|dr)-[0-9a-f]{24,}$/i;

function formatAutomationMode(raw: string): string {
  return AUTOMATION_MODES.get(raw.toLowerCase()) ?? formatEnumLabel(raw);
}

type ForEachCursorView = {
  readonly key: string;
  readonly loopId: string;
  readonly stepId: string;
  readonly nextIndex: number;
  readonly itemCount: number;
  readonly phase: string;
};

function focusedBatch(cursors: readonly ForEachCursorView[]) {
  if (cursors.length === 1) return cursors[0];
  const pending = cursors.filter((c) => c.phase === "after_batch" || c.nextIndex < c.itemCount);
  return pending.length === 1 ? pending[0] : undefined;
}

function normalizeLiveStepState(raw: string, approvalRequired = false): LiveWorkflowStepState {
  if (approvalRequired) return "awaiting_approval";
  const value = raw.toLowerCase();
  if (
    value === "succeeded" ||
    value === "completed" ||
    value === "observed_success" ||
    value === "done"
  ) {
    return "succeeded";
  }
  if (
    value === "failed" ||
    value === "observed_failure" ||
    value === "cancelled" ||
    value === "revoked"
  ) {
    return "failed";
  }
  if (
    value === "approval_required" ||
    value === "awaiting_approval" ||
    value === "approval_pending"
  ) {
    return "awaiting_approval";
  }
  if (
    value === "awaiting_decision" ||
    value === "waiting_evidence" ||
    value === "blocked" ||
    value === "paused" ||
    value === "outcome_unknown"
  ) {
    return value;
  }
  if (
    value === "running" ||
    value === "dispatching" ||
    value === "dispatched" ||
    value === "in_flight" ||
    value === "awaiting_observation"
  ) {
    return "running";
  }
  return "pending";
}

// Active work takes precedence. A node is complete only when all its iterations succeeded.
function iterationPriority(state: LiveWorkflowStepState): number {
  if (state === "succeeded") return 0;
  if (state === "pending") return 1;
  if (state === "failed") return 2;
  return 3;
}

function extractLiveSteps(
  fields: Record<string, unknown>,
  forEachCursors: readonly ForEachCursorView[],
): LiveWorkflowStepProgress[] {
  const byId = new Map<string, LiveWorkflowStepProgress>();
  const stepIdToNodeId = new Map<string, string>();
  const rawSteps = Array.isArray(fields.steps) ? fields.steps : [];
  // Keep history in the graph, and show the latest attempt for each iteration in the strip.
  const latestAttempts = new Map<string, Record<string, unknown>>();
  for (const entry of rawSteps) {
    const rec = asOptionalRecord(entry);
    if (!rec) continue;
    const id = readString(rec, "definition_node_id") || readString(rec, "step_id");
    const key = JSON.stringify([id, rec.iteration_vector ?? rec.iteration_id ?? null]);
    const previous = latestAttempts.get(key);
    if (!previous || readNumber(rec, "step_attempt", 0) >= readNumber(previous, "step_attempt", 0))
      latestAttempts.set(key, rec);
  }
  for (const rec of latestAttempts.values()) {
    const rawStepId = readString(rec, "step_id");
    const defNodeId = readString(rec, "definition_node_id");
    if (rawStepId && defNodeId) {
      stepIdToNodeId.set(rawStepId, defNodeId);
    }
    const nodeId = defNodeId || rawStepId;
    if (!nodeId) continue;
    const state = normalizeLiveStepState(
      readString(rec, "state", "pending"),
      rec.approval_required === true,
    );
    const prev = byId.get(nodeId);
    if (!prev || iterationPriority(state) >= iterationPriority(prev.state)) {
      byId.set(nodeId, {
        id: nodeId,
        label: isValidUuid(nodeId) ? "Étape d’exécution" : workflowLabel(nodeId),
        state,
      });
    }
  }
  const stepNodes = new Set(byId.keys());
  const rawActions = Array.isArray(fields.replay_actions) ? fields.replay_actions : [];
  for (const entry of rawActions) {
    const rec = asOptionalRecord(entry);
    if (!rec) continue;
    const nodeId = readString(
      rec,
      "definition_node_id",
      readString(rec, "action_type", readString(rec, "action_id")),
    );
    // Replay actions arrive in recorded order. A previous action on the same node is not a step projection.
    if (!nodeId || stepNodes.has(nodeId)) continue;
    byId.set(nodeId, {
      id: nodeId,
      label: workflowLabel(nodeId),
      state: normalizeLiveStepState(readString(rec, "state", "pending")),
    });
  }
  const runTerminalSucceeded =
    readString(fields, "state").toLowerCase() === "succeeded" ||
    readString(fields, "state").toLowerCase() === "completed";
  const byOwner = new Map<string, ForEachCursorView[]>();
  for (const cursor of forEachCursors) {
    const owner = stepIdToNodeId.get(cursor.stepId) ?? cursor.stepId;
    const group = byOwner.get(owner) ?? [];
    group.push(cursor);
    byOwner.set(owner, group);
  }
  for (const [resolvedKey, group] of byOwner) {
    const cursor = focusedBatch(group);
    if (!cursor) continue;
    const existing = byId.get(resolvedKey);
    const detail = [cursor.loopId, `${String(cursor.nextIndex)} / ${String(cursor.itemCount)}`]
      .filter(Boolean)
      .join(" · ");
    // next_index only counts consumed items. The final after_batch work
    // can still be active or have failed at this exact position.
    const cursorDone =
      runTerminalSucceeded ||
      (!existing &&
        cursor.phase === "body" &&
        cursor.itemCount > 0 &&
        cursor.nextIndex >= cursor.itemCount);
    const humanLabel =
      existing?.label ??
      (isValidUuid(resolvedKey) ? "Traitement par lot" : workflowLabel(resolvedKey));
    byId.set(resolvedKey, {
      id: resolvedKey,
      label: humanLabel,
      state: cursorDone ? "succeeded" : (existing?.state ?? normalizeLiveStepState(cursor.phase)),
      detail,
    });
  }
  return Array.from(byId.values());
}

type RunTarget = { projectId: string; runId: string; navigationNonce?: number | undefined };

function runDetails(value: unknown, target: RunTarget | null) {
  const fields = record(value);
  if (target === null || fields.project_id !== target.projectId || fields.run_id !== target.runId) {
    throw new Error("Projection du run hors de la cible demandée");
  }
  const state = text(fields.state);
  const purpose = text(fields.purpose);
  const isPrepared = state === "prepared";
  const forEachCursors: ForEachCursorView[] = Array.isArray(fields.for_each_cursors)
    ? fields.for_each_cursors.flatMap((entry) => {
        if (typeof entry !== "object" || entry === null || Array.isArray(entry)) {
          return [];
        }
        const cur = entry as Record<string, unknown>;
        const stepId = typeof cur.step_id === "string" ? cur.step_id : "étape";
        const loopId = typeof cur.loop_id === "string" ? cur.loop_id : "";
        return [
          {
            stepId,
            loopId,
            key: JSON.stringify([target.runId, stepId, loopId]),
            nextIndex: typeof cur.next_index === "number" ? cur.next_index : 0,
            itemCount: typeof cur.item_count === "number" ? cur.item_count : 0,
            phase: typeof cur.phase === "string" ? cur.phase : "running",
          },
        ];
      })
    : [];
  const replayWorkersCount = Array.isArray(fields.replay_workers)
    ? fields.replay_workers.length
    : 0;
  const previewDigest =
    typeof fields.preview_digest === "string" && fields.preview_digest.length > 0
      ? fields.preview_digest
      : null;
  return {
    runId: target.runId,
    rawState: state,
    state: RUN_STATES.get(state) ?? state,
    isPrepared,
    purpose: RUN_PURPOSES.get(purpose) ?? purpose,
    revision: number(fields.revision),
    missionId: text(fields.mission_id),
    workflowVersion: text(fields.workflow_version_id),
    definitionHash: text(fields.definition_hash),
    bundleHash: text(fields.effective_bundle_hash),
    previewDigest,
    forEachCursors,
    liveSteps: extractLiveSteps(fields, forEachCursors),
    replayWorkersCount,
    snapshot: fields,
    offersStart:
      isPrepared &&
      purpose === "operational" &&
      ((typeof fields.plan === "object" && fields.plan !== null && !Array.isArray(fields.plan)) ||
        (typeof fields.automation === "object" &&
          fields.automation !== null &&
          !Array.isArray(fields.automation))),
  };
}

type StartFeedback =
  | { kind: "submitting" }
  | { kind: "observing"; previousRevision: number }
  | { kind: "retryable"; command: GuiCommandInput }
  | { kind: "conflict" | "refreshing" }
  | { kind: "stale" }
  | { kind: "outcome_unknown"; commandId: string; reason: string }
  | { kind: "refused"; explanation: string | null };

function ObservedCsvReports({ snapshot }: { snapshot: Record<string, unknown> }) {
  const reports = (Array.isArray(snapshot.replay_actions) ? snapshot.replay_actions : []).flatMap(
    (entry) => {
      const action = asOptionalRecord(entry);
      const outputs = asOptionalRecord(action?.outputs);
      const summary = asOptionalRecord(outputs?.summary);
      return action &&
        outputs &&
        summary &&
        typeof outputs.report_complete === "boolean" &&
        typeof outputs.all_matched === "boolean"
        ? [{ action, outputs, summary }]
        : [];
    },
  );
  const count = (value: unknown) =>
    typeof value === "number" && Number.isFinite(value)
      ? String(value)
      : typeof value === "string" && /^-?\d+$/.test(value)
        ? value
        : "Non observé";
  return reports.map(({ action, outputs, summary }, index) => (
    <section
      key={typeof action.action_id === "string" ? action.action_id : index}
      className="workflow-run-csv-report"
      aria-label="Résultat du rapprochement CSV"
      data-testid="csv-run-report"
    >
      <h4>Résultat du rapprochement CSV</h4>
      <p>
        {outputs.report_complete === true
          ? "Rapport complet"
          : outputs.report_complete === false
            ? "Rapport incomplet"
            : "Fin du rapport non observée"}
      </p>
      <p>
        {outputs.all_matched === true
          ? "Toutes les lignes concordent"
          : outputs.all_matched === false
            ? "Écarts détectés"
            : "Concordance non observée"}
      </p>
      <dl>
        <dt>Lignes à gauche</dt>
        <dd>{count(summary.left_row_count)}</dd>
        <dt>Lignes à droite</dt>
        <dd>{count(summary.right_row_count)}</dd>
        <dt>Lignes concordantes</dt>
        <dd>{count(summary.matched_count)}</dd>
        <dt>Absentes à gauche</dt>
        <dd>{count(summary.missing_left_count)}</dd>
        <dt>Absentes à droite</dt>
        <dd>{count(summary.missing_right_count)}</dd>
        <dt>Écarts de colonnes ou de montants</dt>
        <dd>{count(summary.mismatch_count)}</dd>
        <dt>Groupes de clés en doublon</dt>
        <dd>{count(summary.duplicate_count)}</dd>
        <dt>Mutations appliquées</dt>
        <dd>{count(outputs.mutation_count)}</dd>
      </dl>
      {Array.isArray(summary.amount_totals)
        ? summary.amount_totals.map((entry, totalIndex) => {
            const total = asOptionalRecord(entry);
            return total ? (
              <div key={totalIndex}>
                <h5>
                  Totaux ·{" "}
                  {typeof total.column === "string" ? total.column : "Colonne non observée"}
                </h5>
                <p>Valeurs en unités mineures.</p>
                <dl>
                  <dt>Total à gauche</dt>
                  <dd>{count(total.left_total_minor)}</dd>
                  <dt>Total à droite</dt>
                  <dd>{count(total.right_total_minor)}</dd>
                  <dt>Écart observé</dt>
                  <dd>{count(total.delta_minor)}</dd>
                </dl>
              </div>
            ) : null;
          })
        : null}
      <details className="workflow-run-expert">
        <summary>Références du rapport observé</summary>
        <dl>
          {[
            ["Révision des données", "data_revision_id"],
            ["Empreinte de la source gauche", "left_source_digest"],
            ["Empreinte de la source droite", "right_source_digest"],
            ["Empreinte du rapport", "report_digest"],
            ["Contenu conservé", "report_content_hash"],
          ].map(([label, key]) =>
            typeof outputs[key ?? ""] === "string" ? (
              <div key={key}>
                <dt>{label}</dt>
                <dd>
                  <code>{String(outputs[key ?? ""])}</code>
                </dd>
              </div>
            ) : null,
          )}
        </dl>
      </details>
    </section>
  ));
}

function RunDetail({
  headingId,
  read,
  target,
  refresh,
  onConfirmed,
  transport,
  daemonReady = false,
  onMutation,
}: {
  headingId: string;
  read: Reading<ReturnType<typeof runDetails>>;
  target: RunTarget;
  refresh: () => void;
  onConfirmed: () => void;
  transport: TransportAdapter;
  daemonReady?: boolean;
  onMutation?: (() => void) | undefined;
}) {
  const { remoteSession } = useRuntimeContext();
  const readOnlySession = remoteSession?.read_only === true;
  const [feedback, setFeedback] = useState<StartFeedback | null>(null);
  const [controlStatus, setControlStatus] = useState<RunControlFeedbackState | null>(null);
  const [controlling, setControlling] = useState(false);
  const [batchKey, setBatchKey] = useState("");
  const controlLockRef = useRef(false);
  const [inspectingRun, setInspectingRun] = useState(false);
  const [plannedSteps, setPlannedSteps] = useState<{
    readonly versionId: string;
    readonly count: number;
  } | null>(null);
  const sending = useRef(false);
  const lastConfirmedStart = useRef<number | null>(null);
  const controls = useRef<HTMLDivElement>(null);
  const verified = read.state === "ready" ? read.data : null;
  const previous = read.state === "ready" ? undefined : read.previousData;
  const detail = verified ?? (previous?.runId === target.runId ? previous : null);
  // Keep run controls interactive across background SSE refreshes while detail matches this run;
  // executeRunControlWithRetry reconciles the latest revision cleanly on the server.
  const controllable = verified ?? (read.state === "loading" ? detail : null);
  const waiting =
    feedback?.kind === "observing" &&
    (verified === null || verified.isPrepared || verified.revision <= feedback.previousRevision);
  const confirmedStart =
    feedback?.kind === "observing" && !waiting ? feedback.previousRevision : null;
  const canStart = verified?.offersStart === true && !waiting && feedback?.kind !== "refused";
  const retry =
    feedback?.kind === "retryable" &&
    detail !== null &&
    feedback.command.expected_revision === detail.revision &&
    (feedback.command.payload.expected_preview_digest ?? null) === detail.previewDigest
      ? feedback.command
      : null;
  const submitting = feedback?.kind === "submitting";
  const rawState = detail?.rawState ?? null;
  const readPending = useRef(read.state === "loading");
  useLayoutEffect(() => {
    readPending.current = read.state === "loading";
  }, [read.state]);

  useEffect(() => {
    if (confirmedStart === null || lastConfirmedStart.current === confirmedStart) return;
    lastConfirmedStart.current = confirmedStart;
    onConfirmed();
  }, [confirmedStart, onConfirmed]);

  useEffect(() => {
    const watchable =
      rawState === "prepared" ||
      rawState === "running" ||
      rawState === "paused" ||
      rawState === "blocked" ||
      rawState === "cancelling";
    if (!daemonReady || !watchable) {
      return;
    }
    let active = true;
    let sub: { close: () => void } | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const scheduleRefresh = () => {
      if (!active || timer !== null) {
        return;
      }
      timer = setTimeout(() => {
        timer = null;
        // A new attempt invalidates the response still in flight. Let it settle
        // before polling again, even if several events arrived in the meantime.
        if (active && !readPending.current) {
          refresh();
        }
      }, 40);
    };
    void transport
      .subscribeEvents(
        { project_id: target.projectId, aggregate_id: null, batch_limit: 20 },
        (notif) => {
          if (
            active &&
            notif.kind === "events" &&
            notif.events.some(
              (event) =>
                event.aggregate_id === target.runId ||
                asOptionalRecord(event.payload)?.run_id === target.runId,
            )
          ) {
            scheduleRefresh();
          }
        },
      )
      .then((created) => {
        if (active) {
          sub = created;
        } else {
          created.close();
        }
      })
      .catch(() => {
        // The bounded polling below keeps observations current while the stream reconnects.
      });
    const pollingMs = rawState === "running" || rawState === "cancelling" ? 400 : 1500;
    const polling = setInterval(scheduleRefresh, pollingMs);
    return () => {
      clearInterval(polling);
      active = false;
      if (timer !== null) {
        clearTimeout(timer);
      }
      sub?.close();
    };
  }, [daemonReady, rawState, refresh, target.projectId, target.runId, transport]);

  async function sendRunControl(op: "PauseRun" | "ResumeRun" | "CancelRun") {
    // AUD-P5-UNLEASH-015 : verrou useRef synchrone contre le double-clic same-tick.
    if (readOnlySession || !controllable || controlLockRef.current) {
      return;
    }
    controlLockRef.current = true;
    setControlling(true);
    try {
      await executeRunControlWithRetry(transport, {
        op,
        projectId: target.projectId,
        runId: target.runId,
        initialRevision: controllable.revision,
        reason:
          op === "CancelRun"
            ? "Annulation demandée depuis la fiche du run"
            : op === "PauseRun"
              ? "Pause demandée depuis la fiche du run"
              : "Reprise demandée depuis la fiche du run",
        setFeedback: setControlStatus,
        onSuccess: () => {
          refresh();
          onConfirmed();
          onMutation?.();
        },
      });
    } finally {
      controlLockRef.current = false;
      setControlling(false);
    }
  }

  async function start() {
    if (readOnlySession || !verified || !canStart || sending.current) return;
    const command = retry ?? {
      command_id: newUuid(),
      project_id: target.projectId,
      aggregate_id: target.runId,
      expected_revision: verified.revision,
      payload: verified.previewDigest ? { expected_preview_digest: verified.previewDigest } : {},
    };
    sending.current = true;
    setFeedback({ kind: "submitting" });
    try {
      const receipt = await transport.submitCommand("StartRun", command);
      if (
        receipt.command_id === command.command_id &&
        receipt.aggregate_id === command.aggregate_id &&
        (receipt.state === "blocked" || receipt.state === "rejected")
      ) {
        setFeedback({ kind: "refused", explanation: null });
        return;
      }
    } catch (error) {
      if (typeof error === "object" && error !== null) {
        const code = "code" in error ? error.code : null;
        const reasonCode = "reason_code" in error ? error.reason_code : null;
        const retryClass = "retry_class" in error ? error.retry_class : null;
        if (
          code === "ContractViolation" &&
          reasonCode === "STALE_EVIDENCE" &&
          retryClass === "after_refresh"
        ) {
          setFeedback({ kind: "stale" });
          refresh();
          return;
        }
        if (code === "RevisionConflict") {
          setFeedback({ kind: "conflict" });
          refresh();
          return;
        }
        if (retryClass === "after_backoff") {
          setFeedback({ kind: "retryable", command });
          return;
        }
        if (retryClass === "never" || retryClass === "after_human_decision") {
          const explanation =
            code === "BudgetExceeded"
              ? "Budget d’activation épuisé."
              : retryClass === "after_human_decision"
                ? "Une décision est requise."
                : null;
          setFeedback({ kind: "refused", explanation });
          return;
        }
        // AUD-P5-UNLEASH-016 + T-F005-009 : préserver l'observation de démarrage non confirmé
        // tout en exposant explicitement l'issue inconnue (`OutcomeUnknown`) et l'inspection du reçu.
        if (code === "OutcomeUnknown" || retryClass === "after_reconciliation") {
          const msg =
            "message" in error &&
            typeof error.message === "string" &&
            error.message.trim().length > 0
              ? error.message.trim()
              : "Issue inconnue : inspectez le reçu avant toute nouvelle tentative.";
          setControlStatus({
            kind: "outcome_unknown",
            operation: "StartRun",
            commandId: command.command_id,
            projectId: target.projectId,
            expectedRevision: verified.revision,
            reason: msg,
            inspectedReceipt: null,
          });
          setFeedback({ kind: "observing", previousRevision: verified.revision });
          refresh();
          return;
        }
      }
    } finally {
      sending.current = false;
    }
    setFeedback({ kind: "observing", previousRevision: verified.revision });
    refresh();
  }

  if (detail === null && feedback === null) return null;
  const batches = detail?.forEachCursors ?? [];
  const sameName = new Set(batches.map((c) => c.loopId)).size !== batches.length;
  const batchLabel = (c: ForEachCursorView) =>
    sameName && c.loopId ? c.loopId + " · " + c.stepId : c.loopId || c.stepId;
  const automatic = focusedBatch(batches);
  const selected = batches.find((c) => c.key === batchKey);
  const batch = selected ?? automatic;
  const startingAction = canStart || submitting;
  const label = waiting
    ? "Relire le résultat du démarrage"
    : startingAction
      ? retry === null
        ? "Démarrer le run"
        : "Reprendre le démarrage"
      : "Actualiser le run";

  return (
    <section className="workflow-run-detail" aria-labelledby={headingId}>
      <div className="workflow-run-detail-head">
        <h3 id={headingId}>Détail du run</h3>
        {detail ? (
          <span className="badge" data-testid="workflow-run-state">
            {detail.state}
          </span>
        ) : null}
        {detail && !verified ? <span className="space-muted">Dernière observation</span> : null}
      </div>
      {batches.length > 1 ? (
        <label>
          Lot du diagramme
          <select
            value={selected?.key ?? ""}
            onChange={(event) => {
              setBatchKey(event.currentTarget.value);
            }}
          >
            <option value="">
              {automatic ? "Automatique · " + batchLabel(automatic) : "Choisir un lot"}
            </option>
            {batches.map((c) => (
              <option key={c.key} value={c.key}>
                {batchLabel(c)}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      {detail !== null ? (
        <WorkflowRunFlowChart
          runId={detail.runId}
          state={detail.rawState}
          stepCount={Math.max(
            plannedSteps !== null && plannedSteps.versionId === detail.workflowVersion
              ? plannedSteps.count
              : 0,
            detail.liveSteps.length,
            detail.forEachCursors.length,
          )}
          liveSteps={detail.liveSteps}
          {...(batch
            ? {
                batchCompleted: batch.nextIndex,
                batchTotal: batch.itemCount,
              }
            : {})}
        />
      ) : null}
      {detail === null ? null : (
        <details className="workflow-run-expert">
          <summary>Informations techniques du run</summary>
          <dl>
            <dt>Identifiant</dt>
            <dd>
              <code>{target.runId}</code>
            </dd>
            <dt>Version engagée</dt>
            <dd>
              <code>{detail.workflowVersion}</code>
            </dd>
            <dt>Révision du run</dt>
            <dd>{detail.revision}</dd>
            <dt>Usage</dt>
            <dd>{detail.purpose}</dd>
            <dt>Mission</dt>
            <dd>
              <code>{detail.missionId}</code>
            </dd>
            <dt>Empreinte de la définition</dt>
            <dd>
              <code>{detail.definitionHash}</code>
            </dd>
            <dt>Empreinte du plan effectif</dt>
            <dd>
              <code>{detail.bundleHash}</code>
            </dd>
            {detail.forEachCursors.length > 0 ? (
              <>
                <dt>Progression par élément</dt>
                <dd data-testid="run-foreach-progress">
                  {detail.forEachCursors.map((c) => (
                    <div key={c.key} aria-current={c === batch ? "true" : undefined}>
                      {batches.length > 1 && c === batch ? (
                        <strong>Lot sélectionné · </strong>
                      ) : null}
                      <code>{c.stepId}</code>
                      {c.loopId ? " · " + c.loopId : ""} : {String(c.nextIndex)} /{" "}
                      {String(c.itemCount)} ({formatEnumLabel(c.phase)})
                    </div>
                  ))}
                </dd>
              </>
            ) : null}
            {detail.replayWorkersCount > 0 ? (
              <>
                <dt>Workers de replay observés</dt>
                <dd>{String(detail.replayWorkersCount)}</dd>
              </>
            ) : null}
          </dl>
        </details>
      )}
      {detail &&
      typeof detail.snapshot.automation === "object" &&
      detail.snapshot.automation !== null &&
      !Array.isArray(detail.snapshot.automation)
        ? (() => {
            const automation = record(detail.snapshot.automation);
            const versionId = text(automation.automation_version_id);
            const revisionId = text(automation.data_revision_id);
            const modeLabel = formatAutomationMode(text(automation.automation_mode));
            const versionOpaque = OPAQUE_SEAL_ID_PATTERN.test(versionId);
            const revisionOpaque = OPAQUE_SEAL_ID_PATTERN.test(revisionId);
            return (
              <section aria-label="Données engagées du run">
                <h4>Données engagées du run</h4>
                <dl>
                  <dt>Version de la procédure</dt>
                  <dd>
                    {versionOpaque ? "Procédure scellée (vérifiée)" : <code>{versionId}</code>}
                  </dd>
                  <dt>Révision des données</dt>
                  <dd>
                    {revisionOpaque ? "Révision validée (scellée)" : <code>{revisionId}</code>}
                  </dd>
                  <dt>Mode engagé</dt>
                  <dd>{modeLabel}</dd>
                </dl>
                {versionOpaque || revisionOpaque ? (
                  <details className="workflow-run-expert">
                    <summary>Empreintes techniques de scellement</summary>
                    <dl>
                      {versionOpaque ? (
                        <>
                          <dt>Empreinte procédure</dt>
                          <dd>
                            <code>{versionId}</code>
                          </dd>
                        </>
                      ) : null}
                      {revisionOpaque ? (
                        <>
                          <dt>Empreinte révision</dt>
                          <dd>
                            <code>{revisionId}</code>
                          </dd>
                        </>
                      ) : null}
                    </dl>
                  </details>
                ) : null}
              </section>
            );
          })()
        : null}
      {detail ? <ObservedCsvReports snapshot={detail.snapshot} /> : null}
      {detail &&
      typeof detail.snapshot.plan === "object" &&
      detail.snapshot.plan !== null &&
      !Array.isArray(detail.snapshot.plan) ? (
        <details className="workflow-run-expert">
          <summary>Plan engagé relu</summary>
          <div data-testid="run-committed-plan">
            <StructuredDataView compact includeIdentifiers data={detail.snapshot.plan} />
          </div>
        </details>
      ) : null}
      <div
        ref={controls}
        className="workflow-run-controls"
        tabIndex={-1}
        aria-label="Commandes de l’exécution"
      >
        {canStart || feedback !== null ? (
          <Button
            className={startingAction ? "control-button control-button-primary" : "control-button"}
            isDisabled={readOnlySession && canStart}
            isPending={submitting || read.state === "loading"}
            onPress={() => {
              if (canStart) {
                void start();
              } else {
                if (feedback?.kind === "refused") setFeedback({ kind: "refreshing" });
                refresh();
              }
            }}
          >
            {label}
          </Button>
        ) : null}
        {detail ? (
          <Button
            className="control-button"
            data-testid="structured-detail-open-run"
            onPress={() => {
              setInspectingRun(true);
            }}
          >
            Inspecter la fiche
          </Button>
        ) : null}
        {detail && (detail.rawState === "running" || detail.rawState === "paused") ? (
          <div className="space-actions space-mt-2">
            {detail.rawState === "running" ? (
              <Button
                className="control-button"
                isDisabled={readOnlySession || controlling || !controllable}
                onPress={() => {
                  void sendRunControl("PauseRun");
                }}
              >
                Mettre en pause
              </Button>
            ) : (
              <Button
                className="control-button"
                isDisabled={readOnlySession || controlling || !controllable}
                onPress={() => {
                  void sendRunControl("ResumeRun");
                }}
              >
                Reprendre l’exécution
              </Button>
            )}
            <Button
              className="control-button"
              isDisabled={readOnlySession || controlling || !controllable}
              onPress={() => {
                void sendRunControl("CancelRun");
              }}
            >
              Annuler l’exécution
            </Button>
          </div>
        ) : null}
      </div>
      <RunControlFeedbackBanner
        feedback={controlStatus}
        onInspectReceipt={() => {
          if (controlStatus?.kind === "outcome_unknown") {
            void inspectRunControlReceipt(transport, controlStatus, setControlStatus);
          }
        }}
      />
      {submitting ? <p role="status">Demande de démarrage en cours…</p> : null}
      {waiting && read.state !== "loading" ? <p role="alert">Démarrage non confirmé.</p> : null}
      {feedback?.kind === "stale" ? (
        <p role="alert">
          L’aperçu préparé du run a changé. Vérifiez la version relue puis relancez le démarrage.
        </p>
      ) : null}
      {feedback?.kind === "conflict" ? (
        <p role="alert">
          Les données du run ont changé. Une dépendance de portée ou la révision a pu évoluer :
          vérifiez la version relue.
        </p>
      ) : null}
      {feedback?.kind === "refused" ? (
        <p role="alert">Démarrage refusé. {feedback.explanation}</p>
      ) : null}
      {feedback?.kind === "outcome_unknown" ? (
        <p role="alert" data-testid="run-start-outcome-unknown">
          Issue inconnue (réconciliation requise) : {feedback.reason}
        </p>
      ) : null}
      {retry !== null ? <p role="alert">Démarrage temporairement indisponible.</p> : null}
      {detail ? (
        <div className="workflow-run-detail-graphs">
          <PublishedWorkflowGraph
            transport={transport}
            projectId={target.projectId}
            versionId={detail.workflowVersion}
            digest={detail.definitionHash}
            title="Graphe de l’exécution"
            runSnapshot={detail.snapshot}
            onPlannedStepCount={(count) => {
              setPlannedSteps((prev) =>
                prev?.versionId === detail.workflowVersion && prev.count === count
                  ? prev
                  : { versionId: detail.workflowVersion, count },
              );
            }}
            actionsForNode={(node) =>
              (node.kind === "run" || node.kind === "input") &&
              (canStart || detail.rawState === "running" || detail.rawState === "paused") ? (
                <Button
                  className="control-button"
                  onPress={() => {
                    controls.current?.focus();
                    controls.current?.scrollIntoView({ block: "nearest" });
                  }}
                >
                  Afficher les commandes de l’exécution
                </Button>
              ) : null
            }
          />
        </div>
      ) : null}
      {detail ? (
        <StructuredDetailModal
          isOpen={inspectingRun}
          onClose={() => {
            setInspectingRun(false);
          }}
          title="Détail de l’exécution"
          subtitle={`Usage : ${detail.purpose} · Révision ${String(detail.revision)}`}
          badges={[
            {
              label: detail.state,
              tone:
                detail.rawState === "succeeded"
                  ? "success"
                  : detail.rawState === "failed" || detail.rawState === "blocked"
                    ? "danger"
                    : detail.rawState === "running"
                      ? "info"
                      : "default",
            },
            { label: detail.purpose, tone: "default" },
          ]}
          fields={[
            { label: "État", value: detail.state },
            { label: "Usage", value: detail.purpose },
            { label: "Révision", value: String(detail.revision) },
            { label: "Étapes suivies", value: String(detail.liveSteps.length) },
            { label: "Workers de replay observés", value: String(detail.replayWorkersCount) },
          ]}
          rawData={detail.snapshot}
        />
      ) : null}
    </section>
  );
}

function runPage(value: unknown, projectId: string) {
  const fields = record(value);
  if (fields.project_id !== projectId || record(fields.coverage).status !== "complete") {
    throw new Error("Page de runs hors de la portée demandée");
  }
  return {
    nextCursor: fields.next_cursor === null ? null : text(fields.next_cursor),
    items: list(fields.items).map((item) => {
      const run = record(item);
      const state = text(run.state);
      return {
        id: text(run.run_id),
        version: text(run.workflow_version_id),
        state: RUN_STATES.get(state) ?? state,
        rawState: state,
      };
    }),
  };
}

function decodeVersionNames(value: unknown): Map<string, string> {
  const items = decodeRecordList(value, ["items", "workflows"]);
  return new Map(
    items.flatMap((item) => {
      const logicalId = readString(item, "workflow_id");
      const id = readString(item, "workflow_version_id");
      const version = readNumber(item, "version", 0);
      if (!logicalId || !id || isValidUuid(logicalId) || !version) return [];
      return [[id, `${workflowLabel(logicalId)} · v${String(version)}`]];
    }),
  );
}

function WorkflowRunList({
  id,
  projectId,
  onOpen,
  onCreateWorkflow,
  attempt,
  refresh,
  transport,
  activeOnly = false,
}: {
  id: string;
  activeOnly?: boolean;
  projectId: string;
  onOpen: (runId: string) => void;
  onCreateWorkflow?: (() => void) | undefined;
  attempt: number;
  refresh: () => void;
  transport: TransportAdapter;
}) {
  const [cursor, setCursor] = useState<string | null>(null);
  const [showActive, setShowActive] = useState(activeOnly);
  const request = useMemo<GuiQueryInput>(
    () => ({
      project_id: projectId,
      payload: cursor === null ? { page_size: 20 } : { page_size: 20, opaque_cursor: cursor },
    }),
    [cursor, projectId],
  );
  const decode = useCallback((value: unknown) => runPage(value, projectId), [projectId]);
  const read = useIpcRead(transport, "ListRuns", request, decode, attempt);
  const page = read.state === "ready" ? read.data : null;
  const hasRows = Boolean(
    (page ?? (read.state !== "ready" ? read.previousData : undefined))?.items.length,
  );
  const versionNamesRequest = useMemo<GuiQueryInput | null>(
    () => (hasRows ? { project_id: projectId, payload: { page_size: 50 } } : null),
    [hasRows, projectId],
  );
  const versionNames = useIpcRead(
    transport,
    "ListWorkflows",
    versionNamesRequest,
    decodeVersionNames,
    attempt,
  );
  const names = versionNames.state === "ready" ? versionNames.data : versionNames.previousData;
  const nextCursor = page?.nextCursor ?? null;
  const expired = read.state === "error" && read.code === "ResyncRequired" && cursor !== null;
  const rows =
    page?.items.filter(
      (run) => !showActive || !["succeeded", "failed", "cancelled"].includes(run.rawState),
    ) ?? [];

  return (
    <section className="workflow-run-list" id={id} aria-label="Runs du projet">
      {read.state === "loading" ? <p role="status">Lecture des runs…</p> : null}
      {read.state === "error" ? (
        <div>
          <p role="alert">
            {expired
              ? "La liste des runs doit être relue depuis le début."
              : "Impossible de lire les runs de ce projet."}
          </p>
          {expired ? null : (
            <Button className="control-button" onPress={refresh}>
              Relire la page
            </Button>
          )}
        </div>
      ) : null}
      <label className="space-checkbox">
        <input
          type="checkbox"
          checked={showActive}
          onChange={(event) => {
            setShowActive(event.target.checked);
          }}
        />{" "}
        Exécutions non terminées
      </label>
      {showActive ? <p className="space-muted">Exécutions non terminées de cette page.</p> : null}
      {page && rows.length === 0 ? (
        <EmptyState
          compact
          icon={<GitBranch size={18} strokeWidth={1.75} />}
          title={
            showActive
              ? "Aucune exécution active sur cette page."
              : "Aucune exécution sur cette page."
          }
          description="Décrivez un workflow à automatiser ou lancez une procédure préparée pour suivre ses étapes ici."
          {...(onCreateWorkflow
            ? {
                action: (
                  <Button className="control-button" onPress={onCreateWorkflow}>
                    Créer un workflow guidé
                  </Button>
                ),
              }
            : {})}
        />
      ) : null}
      {page && rows.length > 0 ? (
        // eslint-disable-next-line jsx-a11y/no-redundant-roles -- WebKit omet les listes sans puces de l’arbre d’accessibilité.
        <ul className="workflow-run-rows" role="list">
          {rows.map((run, index) => (
            <li key={run.id}>
              <div className="workflow-run-row">
                <div className="workflow-run-row-text">
                  <details className="workflow-run-identity">
                    <summary>
                      <span className="workflow-run-identity-marker" aria-hidden="true" />
                      <strong>
                        {names?.get(run.version) ??
                          (isValidUuid(run.version)
                            ? `Exécution ${String(index + 1)}`
                            : workflowLabel(run.version))}
                      </strong>
                    </summary>
                    <dl>
                      <dt>Identifiant du run</dt>
                      <dd>
                        <code>{run.id}</code>
                      </dd>
                      <dt>Référence de la version</dt>
                      <dd>
                        <code>{run.version}</code>
                      </dd>
                    </dl>
                  </details>
                  <span className="space-muted">
                    Exécution {String(index + 1)} · <span>{run.state}</span>
                  </span>
                </div>
                <Button
                  className="control-button"
                  aria-label={`Ouvrir le run ${run.id}`}
                  onPress={() => {
                    onOpen(run.id);
                  }}
                >
                  Ouvrir
                </Button>
              </div>
            </li>
          ))}
        </ul>
      ) : null}
      {cursor !== null || nextCursor !== null ? (
        <div className="workflow-run-actions" role="group" aria-label="Pages de runs">
          <Button
            className="control-button"
            isDisabled={cursor === null}
            isPending={read.state === "loading"}
            onPress={() => {
              setCursor(null);
            }}
          >
            Première page
          </Button>
          <Button
            className="control-button"
            isDisabled={nextCursor === null}
            isPending={read.state === "loading"}
            onPress={() => {
              setCursor(nextCursor);
            }}
          >
            Page suivante
          </Button>
        </div>
      ) : null}
    </section>
  );
}

export function WorkflowRunPanel({
  transport,
  daemonReady = false,
  onMutation,
  onOpenMissions,
  onPublishWorkflow,
  onCreateWorkflow,
}: {
  transport: TransportAdapter;
  daemonReady?: boolean;
  onOpenMissions?: () => void;
  onPublishWorkflow?: () => void;
  onCreateWorkflow?: () => void;
  onMutation?: (() => void) | undefined;
}) {
  const formId = useId();
  const selectionView = useRef<HTMLDivElement>(null);
  const requestedFocus = useRef<RunTarget | null>(null);
  const listId = `${formId}-runs`;
  const navigation = useContext(NavigationTargetContext);
  const [targetValue, setTarget] = useState<RunTarget | null>(null);
  const [projectsAttempt, setProjectsAttempt] = useState(0);
  const [runsAttempt, setRunsAttempt] = useState(0);
  const [detailAttempt, setDetailAttempt] = useState(0);
  const useLocalContext = useContext(ProjectContext) === null;
  const { projects, projectsRead, selectedProjectId, setSelectedProjectId } = useProjectDirectory(
    transport,
    null,
    projectsAttempt,
    useLocalContext,
  );
  const projectId = selectedProjectId ?? "";
  const requestedTarget = useMemo<RunTarget | null>(
    () =>
      navigation?.kind === "run" &&
      navigation.id &&
      (!navigation.projectId || navigation.projectId === projectId) &&
      navigation.nonce !== targetValue?.navigationNonce
        ? { projectId, runId: navigation.id, navigationNonce: navigation.nonce }
        : null,
    [navigation, projectId, targetValue?.navigationNonce],
  );
  const target = requestedTarget ?? (targetValue?.projectId === projectId ? targetValue : null);
  const refreshRuns = useCallback(() => {
    setRunsAttempt((attempt) => attempt + 1);
  }, []);
  const request = useMemo<GuiQueryInput | null>(
    () =>
      target === null ? null : { project_id: target.projectId, payload: { run_id: target.runId } },
    [target],
  );
  const decode = useCallback((value: unknown) => runDetails(value, target), [target]);
  const read = useIpcRead(transport, "GetRun", request, decode, detailAttempt);
  useLayoutEffect(() => {
    const shouldFocus = target !== null && target === requestedFocus.current;
    requestedFocus.current = null;
    if (!shouldFocus) return;
    selectionView.current?.focus({ preventScroll: true });
    selectionView.current?.scrollIntoView({ block: "start" });
  }, [target]);

  const readingRun = target !== null && read.state === "loading";
  const hasProject = projectId !== "";

  const refreshDetail = useCallback(() => {
    setDetailAttempt((attempt) => attempt + 1);
  }, []);

  function submit(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    const id = new FormData(event.currentTarget).get("runId");
    if (projectId && typeof id === "string" && id && !readingRun) {
      setTarget({ projectId, runId: id.trim().toLowerCase(), navigationNonce: navigation?.nonce });
    }
  }

  return (
    <section className="workflow-run-panel" aria-labelledby={`${formId}-title`}>
      <div className="workflow-run-panel-head">
        <h2 id={`${formId}-title`}>Exécutions de workflow</h2>
      </div>
      {useLocalContext && projectsRead.state === "loading" ? (
        <p role="status">Lecture des projets…</p>
      ) : null}
      {useLocalContext && projectsRead.state === "error" ? (
        <div>
          <p role="alert">Impossible de lire les projets.</p>
          <Button
            className="control-button"
            onPress={() => {
              setProjectsAttempt((attempt) => attempt + 1);
            }}
          >
            Relire les projets
          </Button>
        </div>
      ) : null}
      {useLocalContext && projects.length ? (
        <SmartField
          label="Projet"
          options={projects.map((p) => ({ value: p.id, label: p.name, keywords: [p.id] }))}
          value={projectId}
          onValueChange={(id) => {
            setSelectedProjectId(id);
            setTarget(null);
          }}
        />
      ) : null}
      {hasProject ? (
        <>
          <div className="workflow-run-entry-actions">
            <WorkflowRunCreateForm
              {...(onOpenMissions ? { onOpenMissions } : {})}
              {...(onPublishWorkflow ? { onPublishWorkflow } : {})}
              projectId={projectId}
              transport={transport}
              onConfirmed={refreshRuns}
              onConsult={(createdRunId) => {
                setTarget({ projectId, runId: createdRunId, navigationNonce: navigation?.nonce });
              }}
            />
            <details key={`${projectId}-lookup`} className="workflow-run-expert">
              <summary>Ouvrir par identifiant</summary>
              <form className="workflow-run-form" onSubmit={submit}>
                <label className="workflow-run-field" htmlFor={`${formId}-run`}>
                  Identifiant du run
                  <input
                    id={`${formId}-run`}
                    name="runId"
                    className="control-input"
                    autoComplete="off"
                    autoCapitalize="none"
                    spellCheck={false}
                    pattern={UUID_PATTERN}
                    required
                  />
                </label>
                <Button className="control-button" type="submit" isPending={readingRun}>
                  Consulter le run
                </Button>
              </form>
            </details>
          </div>
        </>
      ) : (
        <p className="space-empty-note">Choisissez un projet pour afficher ses exécutions.</p>
      )}
      <div
        className="workflow-run-selection"
        aria-live="polite"
        role="group"
        aria-label="Exécution sélectionnée"
        hidden={target === null}
        ref={selectionView}
        tabIndex={-1}
      >
        {readingRun ? <p>Lecture du run…</p> : null}
        {target !== null ? (
          <RunDetail
            key={`${target.projectId}/${target.runId}`}
            headingId={`${formId}-detail`}
            read={read}
            target={target}
            onConfirmed={refreshRuns}
            transport={transport}
            daemonReady={daemonReady}
            onMutation={onMutation}
            refresh={refreshDetail}
          />
        ) : null}
        {target !== null && read.state === "error" ? (
          <p role="alert">
            {read.code === "NotFoundOrHidden" || read.code === "ScopeDenied"
              ? "Run introuvable ou inaccessible dans ce projet."
              : "Impossible de lire ce run."}
          </p>
        ) : null}
      </div>
      {hasProject ? (
        <WorkflowRunList
          key={projectId + ":" + String(navigation?.nonce ?? 0)}
          id={listId}
          projectId={projectId}
          activeOnly={navigation?.kind === "run" && navigation.filter === "active"}
          attempt={runsAttempt}
          refresh={refreshRuns}
          transport={transport}
          {...(onCreateWorkflow ? { onCreateWorkflow } : {})}
          onOpen={(selectedRun) => {
            const selection = { projectId, runId: selectedRun, navigationNonce: navigation?.nonce };
            requestedFocus.current = selection;
            setTarget(selection);
          }}
        />
      ) : null}
    </section>
  );
}

/** A focused read/control surface shared by workflows and prepared CSV procedures. */
export function WorkflowRunViewer({
  transport,
  projectId,
  runId,
  daemonReady = false,
  onMutation,
}: {
  transport: TransportAdapter;
  projectId: string;
  runId: string;
  daemonReady?: boolean;
  onMutation?: (() => void) | undefined;
}) {
  const heading = useId();
  const target = useMemo<RunTarget>(() => ({ projectId, runId }), [projectId, runId]);
  const [attempt, setAttempt] = useState(0);
  const request = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: { run_id: runId } }),
    [projectId, runId],
  );
  const decode = useCallback((value: unknown) => runDetails(value, target), [target]);
  const read = useIpcRead(transport, "GetRun", request, decode, attempt);
  const refresh = useCallback(() => {
    setAttempt((value) => value + 1);
  }, []);
  const confirmed = useCallback(() => {
    onMutation?.();
  }, [onMutation]);
  return (
    <>
      {read.state === "loading" && !read.previousData ? <p role="status">Lecture du run…</p> : null}
      <RunDetail
        headingId={heading}
        read={read}
        target={target}
        refresh={refresh}
        onConfirmed={confirmed}
        transport={transport}
        daemonReady={daemonReady}
      />
      {read.state === "error" ? (
        <div>
          <p role="alert">{read.message ?? "Impossible de lire ce run."}</p>
          <Button className="control-button" onPress={refresh}>
            Relire le run
          </Button>
        </div>
      ) : null}
    </>
  );
}

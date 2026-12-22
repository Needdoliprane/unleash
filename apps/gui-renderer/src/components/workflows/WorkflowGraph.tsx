// SPDX-License-Identifier: Apache-2.0

import {
  type PointerEvent,
  type ReactNode,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { Button } from "react-aria-components";
import { StructuredDataView } from "../ui/StructuredDetailModal";
import {
  asOptionalRecord,
  decodeRecordList,
  readOptionalNumber,
  readOptionalString,
  readString,
} from "../../spaces/shared";
import {
  type WorkflowGraphData,
  type WorkflowGraphEdge,
  type WorkflowGraphNode,
  type WorkflowNodeKind,
  workflowNodeKinds,
  workflowStateLabel,
} from "./workflowGraphModel";
import "./workflowGraph.css";

const NODE_WIDTH = 200;
const NODE_HEIGHT = 88;
const COLUMN_GAP = 112;
const ROW_GAP = 32;
const PAD = 26;
const DATA_PORT_OFFSET = 23;

const icons: Record<WorkflowNodeKind, string> = {
  input: "M3 9h10m-3-3 3 3-3 3M5 4H3v10h2",
  task: "M9 8a3 3 0 1 0 0-6 3 3 0 0 0 0 6ZM3 16v-2a6 6 0 0 1 12 0v2",
  action: "m10 2-6 8h5l-1 6 6-8H9z",
  sequence: "M3 5h12M3 9h12M3 13h12",
  parallel: "M3 9h4m0 0V4h8m-8 5v5h8",
  choice: "m9 2 7 7-7 7-7-7 7-7Zm0 5v4",
  loop: "M14 6V3l3 3-3 3V6H6a3 3 0 1 0 0 6h6",
  decision: "M3 9h3l2 3 5-6m2-2v10H3V4z",
  output: "M5 9h10m-3-3 3 3-3 3M13 4h3v10h-3",
  fail: "M9 2 2 15h14L9 2Zm0 5v4m0 2v.1",
  run: "m6 3 9 6-9 6V3Z",
  unknown: "M4 4h10v10H4z",
};

export function WorkflowIcon({ kind }: { kind: WorkflowNodeKind }) {
  return (
    <svg viewBox="0 0 18 18" width={18} height={18} aria-hidden="true">
      <path
        d={icons[kind]}
        fill="none"
        stroke="currentColor"
        strokeWidth="1.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function position(node: WorkflowGraphNode, scale = 1) {
  return {
    x: (PAD + node.column * (NODE_WIDTH + COLUMN_GAP)) * scale,
    y: (PAD + node.row * (NODE_HEIGHT + ROW_GAP)) * scale,
  };
}

function edgePlacement(from: WorkflowGraphNode, to: WorkflowGraphNode, edge: WorkflowGraphEdge) {
  const start = position(from);
  const end = position(to);
  const labelX = (start.x + NODE_WIDTH + end.x) / 2;
  const labelY = (start.y + end.y) / 2 + NODE_HEIGHT / 2;
  if (edge.loop) {
    return {
      d: `M${String(start.x + NODE_WIDTH / 2)} ${String(start.y + NODE_HEIGHT)} C${String(start.x + NODE_WIDTH / 2)} ${String(start.y + NODE_HEIGHT + 35)}, ${String(end.x + NODE_WIDTH / 2)} ${String(end.y + NODE_HEIGHT + 35)}, ${String(end.x + NODE_WIDTH / 2)} ${String(end.y + NODE_HEIGHT)}`,
      labelX,
      labelY: labelY + 33,
    };
  }
  const x = start.x + NODE_WIDTH;
  const portOffset = edge.bindings ? DATA_PORT_OFFSET : 0;
  const y = start.y + NODE_HEIGHT / 2 + portOffset;
  const endY = end.y + NODE_HEIGHT / 2 + portOffset;
  if (edge.bindings && to.column > from.column + 1) {
    // Keep long data links in the gaps so intermediate nodes do not cover the link.
    const laneY = end.y + NODE_HEIGHT + ROW_GAP / 2;
    const bend = COLUMN_GAP / 2;
    return {
      d: `M${String(x)} ${String(y)} C${String(x + bend / 2)} ${String(y)}, ${String(x + bend / 2)} ${String(laneY)}, ${String(x + bend)} ${String(laneY)} H${String(end.x - bend)} C${String(end.x - bend / 2)} ${String(laneY)}, ${String(end.x - bend / 2)} ${String(endY)}, ${String(end.x)} ${String(endY)}`,
      labelX,
      labelY: laneY - 3,
    };
  }
  return {
    d: `M${String(x)} ${String(y)} C${String(labelX)} ${String(y)}, ${String(labelX)} ${String(endY)}, ${String(end.x)} ${String(endY)}`,
    labelX,
    labelY: labelY + portOffset - 8,
  };
}

function valueLabel(value: unknown): string {
  if (typeof value === "string") return value;
  if (value === undefined || value === null) return "—";
  if (typeof value === "object" && !Array.isArray(value)) {
    const source = value as Record<string, unknown>;
    if (source.source === "path" && typeof source.path === "string") {
      return source.path.startsWith("/input/")
        ? "Données fournies au lancement"
        : "Résultat d’une étape précédente";
    }
    if (source.source === "literal") return valueLabel(source.value);
  }
  if (Array.isArray(value) && value.every((item: unknown) => typeof item === "string")) {
    return value.join(", ") || "Aucune";
  }
  return JSON.stringify(value);
}

function observedValueLabel(value: unknown): string {
  return typeof value === "string" ? value : JSON.stringify(value);
}

function NodeValues({
  title,
  values,
  formatValue = valueLabel,
}: {
  title?: string;
  values: Record<string, unknown>;
  formatValue?: (value: unknown) => string;
}) {
  const entries = Object.entries(values);
  return (
    <div>
      {title ? <h5>{title}</h5> : null}
      {entries.length === 0 ? (
        <p className="space-muted">Aucune information disponible.</p>
      ) : (
        <dl className="workflow-graph-values">
          {entries.map(([key, value]) => (
            <div key={key}>
              <dt>{key}</dt>
              <dd>{formatValue(value)}</dd>
            </div>
          ))}
        </dl>
      )}
    </div>
  );
}

function nodeActivity(node: WorkflowGraphNode) {
  const technical = node.technical;
  const attempts =
    node.observation && Array.isArray(technical?.instances)
      ? decodeRecordList(technical.instances)
      : [];
  const actions =
    node.observation && Array.isArray(technical?.actions)
      ? decodeRecordList(technical.actions)
      : node.kind === "action" && typeof technical?.action_id === "string"
        ? [technical]
        : [];
  return { attempts, actions };
}

function durationLabel(observation: Record<string, unknown> | undefined): string | undefined {
  const milliseconds = observation?.duration_ms;
  return typeof milliseconds === "number" && Number.isSafeInteger(milliseconds) && milliseconds >= 0
    ? `${String(milliseconds)} ms`
    : undefined;
}

function attemptLabel(attempt: Record<string, unknown>): string {
  const number = readOptionalNumber(attempt, "step_attempt");
  return number === null ? "Tentative" : `Tentative ${String(number)}`;
}

function activitySummary({ attempts, actions }: ReturnType<typeof nodeActivity>) {
  if (attempts.length > 1) return `${String(attempts.length)} tentatives`;
  const attempt = attempts[0];
  if (attempt) return [attemptLabel(attempt), durationLabel(attempt)].filter(Boolean).join(" · ");
  if (actions.length > 1) return `${String(actions.length)} actions`;
  return durationLabel(actions[0]);
}

function ObservedActionOutputs({
  action,
  node,
}: {
  action: Record<string, unknown>;
  node: WorkflowGraphNode;
}) {
  const definitionId = node.technical?.id;
  if (
    node.kind !== "action" ||
    typeof definitionId !== "string" ||
    action.definition_node_id !== definitionId ||
    action.state !== "observed_success"
  ) {
    return null;
  }
  const outputs = asOptionalRecord(action.outputs);
  if (!outputs || Object.keys(outputs).length === 0) {
    return <p className="space-muted">Aucune sortie disponible dans cette observation.</p>;
  }
  return (
    <details className="q20-tech-details">
      <summary>Sorties observées</summary>
      <NodeValues values={outputs} formatValue={observedValueLabel} />
    </details>
  );
}

function ObservedActivity({ node }: { node: WorkflowGraphNode }) {
  const terminal = asOptionalRecord(node.technical?.terminal_observation);
  const terminalState = terminal ? readOptionalString(terminal, "state") : null;
  const terminalMessage = terminal ? readOptionalString(terminal, "message") : null;
  const { attempts, actions } = nodeActivity(node);
  return (
    <>
      {node.observation ? (
        <NodeValues
          title="Activité observée"
          values={{
            Instances: node.observation.instances,
            Traitements: node.observation.workers,
            Actions: node.observation.actions,
          }}
        />
      ) : null}
      {node.progress ? <NodeValues title="Avancement observé" values={node.progress} /> : null}
      {attempts.length ? (
        <div className="workflow-graph-activity">
          <h5>Tentatives observées</h5>
          <ul aria-label="Tentatives observées">
            {attempts.map((attempt) => {
              const iteration = Array.isArray(attempt.iteration_vector)
                ? attempt.iteration_vector.join(".")
                : "";
              const failure = readOptionalString(attempt, "failure_code");
              const state = readOptionalString(attempt, "state");
              return (
                <li key={readString(attempt, "step_id")} className="workflow-graph-attempt">
                  <strong>
                    {attemptLabel(attempt)}
                    {iteration ? ` · Itération ${iteration}` : null}
                  </strong>
                  <span>
                    {state ? (
                      <>
                        <span className="workflow-graph-node-state" data-state={state}>
                          {workflowStateLabel(state)}
                        </span>
                        {" · "}
                      </>
                    ) : null}
                    {durationLabel(attempt) ?? "Durée non observée"}
                  </span>
                  {attempt.approval_required === true ? (
                    <span className="workflow-graph-approval">
                      {workflowStateLabel("approval_required")}
                    </span>
                  ) : null}
                  {failure ? <code>{failure}</code> : null}
                </li>
              );
            })}
          </ul>
        </div>
      ) : null}
      {actions.length ? (
        <div className="workflow-graph-activity">
          <h5>Actions enregistrées</h5>
          <ul>
            {actions.map((action) => (
              <li key={readString(action, "action_id")}>
                {readString(action, "action_type")} ·{" "}
                {workflowStateLabel(readString(action, "state"))} ·{" "}
                {durationLabel(action) ?? "Durée non observée"}
                <ObservedActionOutputs action={action} node={node} />
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {terminal && terminalState ? (
        <div role={terminalState === "failed" ? "note" : undefined}>
          <h5>Issue observée</h5>
          <p className="workflow-graph-node-state" data-state={terminalState}>
            {workflowStateLabel(terminalState)}
          </p>
          {terminalMessage ? <p>{terminalMessage}</p> : null}
          {typeof terminal.code === "string" ? <code>{terminal.code}</code> : null}
        </div>
      ) : null}
    </>
  );
}

function GraphLinkLabel({
  label,
  x,
  y,
  readable,
  renderedFontSize,
}: {
  label: string;
  x: number;
  y: number;
  readable: boolean;
  renderedFontSize: number;
}) {
  const text = useRef<SVGTextElement>(null);
  const [bounds, setBounds] = useState<{
    x: number;
    y: number;
    width: number;
    height: number;
  } | null>(null);
  useLayoutEffect(() => {
    const node = text.current;
    if (!node || typeof node.getBBox !== "function") return;
    const box = node.getBBox();
    if (
      [box.x, box.y, box.width, box.height].every(Number.isFinite) &&
      box.width > 0 &&
      box.height > 0
    )
      setBounds({ x: box.x, y: box.y, width: box.width, height: box.height });
  }, [label, x, y, readable]);
  return (
    <g
      className="workflow-graph-link-label-group"
      style={{ display: readable ? "inline" : "none" }}
      data-readable={readable}
      data-rendered-font-size={renderedFontSize}
    >
      {bounds ? (
        <rect
          className="workflow-graph-link-label-background"
          aria-hidden="true"
          rx={4}
          x={bounds.x - 3}
          y={bounds.y - 3}
          width={bounds.width + 6}
          height={bounds.height + 6}
        />
      ) : null}
      <text className="workflow-graph-link-label" ref={text} x={x} y={y} textAnchor="middle">
        {label}
      </text>
    </g>
  );
}

type Selection = { kind: "node"; id: string } | { kind: "edge"; edge: WorkflowGraphEdge };

const ACTIVE_NODE_STATES = new Set([
  "running",
  "dispatching",
  "dispatched",
  "in_flight",
  "queued",
  "ready",
  "waiting_evidence",
  "awaiting_observation",
  "approval_required",
  "awaiting_approval",
  "approval_pending",
  "awaiting_decision",
]);

const DONE_NODE_STATES = new Set(["succeeded", "completed", "observed_success"]);
const FAILED_NODE_STATES = new Set(["failed", "observed_failure", "outcome_unknown", "revoked"]);

function resolveEdgeRuntimeState(
  from: WorkflowGraphNode,
  to: WorkflowGraphNode,
): "active" | "done" | "failed" | "idle" {
  const toState = to.state ?? "";
  const fromState = from.state ?? "";
  if (FAILED_NODE_STATES.has(toState)) return "failed";
  if (ACTIVE_NODE_STATES.has(toState)) return "active";
  if (
    DONE_NODE_STATES.has(toState) &&
    (from.kind === "input" || from.kind === "run" || DONE_NODE_STATES.has(fromState))
  ) {
    return "done";
  }
  return "idle";
}

export function WorkflowGraph({
  graph,
  title,
  description,
  actionsForNode,
  toolbarActions,
  onSelectNode,
  selectedNodeId,
  onSelectionChange,
}: {
  graph: WorkflowGraphData;
  title: string;
  description?: string;
  actionsForNode?: (node: WorkflowGraphNode) => ReactNode;
  toolbarActions?: ReactNode;
  onSelectNode?: (node: WorkflowGraphNode) => void;
  selectedNodeId?: string | null;
  onSelectionChange?: (id: string | null) => void;
}) {
  const id = useId();
  const marker = `${id}-arrow`;
  const section = useRef<HTMLElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const inspector = useRef<HTMLElement>(null);
  const textMeter = useRef<HTMLSpanElement>(null);
  const [textScale, setTextScale] = useState(1);
  const origin = useRef<HTMLElement | SVGElement | null>(null);
  const drag = useRef<{ id: number; x: number; y: number; left: number; top: number } | null>(null);
  const [zoom, setZoom] = useState(1);
  const [hintEdge, setHintEdge] = useState<WorkflowGraphEdge | null>(null);
  const renderedLabelSize = 12 * textScale * zoom;
  const labelsReadable = renderedLabelSize >= 10.8 - 0.0001;
  const [fitLimit, setFitLimit] = useState<string | null>(null);
  const [fitAnchor, setFitAnchor] = useState<{ left: number; top: number } | null>(null);
  const [followActive, setFollowActive] = useState(true);
  const lastFollowedNodeId = useRef<string | null>(null);
  const [selection, setSelection] = useState<Selection | null>(null);
  const byId = new Map(graph.nodes.map((node) => [node.id, node]));
  const liveActiveNode = graph.nodes.find(
    (node) =>
      node.kind !== "input" &&
      node.kind !== "output" &&
      (ACTIVE_NODE_STATES.has(node.state ?? "") ||
        nodeActivity(node).attempts.some((attempt) => attempt.state === "running")),
  );
  const hasRuntimeStates = graph.nodes.some(
    (node) => node.kind !== "input" && node.kind !== "output" && Boolean(node.state),
  );
  const selectedId =
    selectedNodeId !== undefined
      ? selectedNodeId
      : selection?.kind === "node"
        ? selection.id
        : null;
  const edgeSelection = selection?.kind === "edge" ? selection.edge : undefined;
  const selectedEdge = edgeSelection
    ? graph.edges.find(
        (edge) =>
          edge.from === edgeSelection.from &&
          edge.to === edgeSelection.to &&
          edge.label === edgeSelection.label,
      )
    : undefined;
  const selectedNode = selectedId && !selectedEdge ? byId.get(selectedId) : undefined;
  const inspectorOpen = Boolean(selectedEdge || (!onSelectNode && selectedNode));
  useEffect(() => {
    const meter = textMeter.current;
    if (!meter) return;
    const measure = () => {
      const size = meter.getBoundingClientRect().height;
      if (size > 0) setTextScale(size / 16);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(meter);
    return () => {
      observer.disconnect();
    };
  }, []);

  useLayoutEffect(() => {
    const surface = scroller.current;
    if (!surface || !fitAnchor) return;
    surface.scrollLeft = fitAnchor.left;
    surface.scrollTop = fitAnchor.top;
  }, [fitAnchor]);

  useEffect(() => {
    const surface = scroller.current;
    if (!surface || !followActive || !liveActiveNode || drag.current) return;
    if (lastFollowedNodeId.current === liveActiveNode.id) return;
    lastFollowedNodeId.current = liveActiveNode.id;
    const pt = position(liveActiveNode, textScale);
    const targetLeft = Math.max(
      0,
      pt.x * zoom - Math.max(0, (surface.clientWidth - NODE_WIDTH * textScale * zoom) / 2),
    );
    const targetTop = Math.max(
      0,
      pt.y * zoom - Math.max(0, (surface.clientHeight - NODE_HEIGHT * textScale * zoom) / 2),
    );
    const reduced =
      typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (typeof surface.scrollTo === "function") {
      surface.scrollTo({
        left: targetLeft,
        top: targetTop,
        behavior: reduced ? "auto" : "smooth",
      });
    } else {
      surface.scrollLeft = targetLeft;
      surface.scrollTop = targetTop;
    }
  }, [followActive, liveActiveNode, textScale, zoom]);

  useEffect(() => {
    const graphRegion = section.current;
    if (!inspectorOpen || !graphRegion) return;
    inspector.current?.focus({ preventScroll: true });
    const handleEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.stopPropagation();
      setSelection(null);
      onSelectionChange?.(null);
      origin.current?.focus();
    };
    graphRegion.addEventListener("keydown", handleEscape);
    return () => {
      graphRegion.removeEventListener("keydown", handleEscape);
    };
  }, [inspectorOpen, onSelectionChange, selection]);
  const maxColumn = graph.nodes.reduce((maximum, node) => Math.max(node.column, maximum), 0);
  const maxRow = graph.nodes.reduce((maximum, node) => Math.max(node.row, maximum), 0);
  const width = (PAD * 2 + NODE_WIDTH + maxColumn * (NODE_WIDTH + COLUMN_GAP)) * textScale;
  const height =
    (PAD * 2 +
      NODE_HEIGHT +
      maxRow * (NODE_HEIGHT + ROW_GAP) +
      (graph.edges.some((edge) => edge.loop) ? 45 : 0)) *
    textScale;

  function closeInspector() {
    setSelection(null);
    onSelectionChange?.(null);
    origin.current?.focus();
  }

  function selectNode(node: WorkflowGraphNode, target: HTMLElement) {
    origin.current = target;
    setSelection({ kind: "node", id: node.id });
    onSelectionChange?.(node.id);
    onSelectNode?.(node);
  }

  function selectEdge(edge: WorkflowGraphEdge, target: SVGElement) {
    origin.current = target;
    onSelectionChange?.(null);
    setSelection({ kind: "edge", edge });
  }

  function focusNeighbour(node: WorkflowGraphNode, key: string) {
    const direction = {
      ArrowRight: [1, 0],
      ArrowLeft: [-1, 0],
      ArrowDown: [0, 1],
      ArrowUp: [0, -1],
    }[key];
    if (!direction) return false;
    const [dx = 0, dy = 0] = direction;
    const candidates = graph.nodes.filter((other) =>
      dx ? (other.column - node.column) * dx > 0 : (other.row - node.row) * dy > 0,
    );
    candidates.sort((a, b) => {
      const distance = (other: WorkflowGraphNode) =>
        Math.abs(other.column - node.column) * (dx ? 1 : 3) +
        Math.abs(other.row - node.row) * (dy ? 1 : 3);
      return distance(a) - distance(b);
    });
    const target = candidates[0];
    const button = Array.from(
      section.current?.querySelectorAll<HTMLButtonElement>("[data-workflow-node]") ?? [],
    ).find((element) => element.dataset.workflowNode === target?.id);
    button?.focus({ preventScroll: true });
    button?.scrollIntoView({ block: "nearest", inline: "nearest" });
    return true;
  }

  function moveCanvas(event: PointerEvent<HTMLDivElement>) {
    const active = drag.current;
    if (active?.id !== event.pointerId) return;
    event.currentTarget.scrollLeft = active.left + active.x - event.clientX;
    event.currentTarget.scrollTop = active.top + active.y - event.clientY;
  }

  function beginPan(event: PointerEvent<HTMLDivElement>) {
    const target = event.target;
    if (
      event.pointerType !== "mouse" ||
      event.button !== 0 ||
      !(target instanceof Element) ||
      target.closest("button, [role=button]")
    )
      return;
    const surface = event.currentTarget;
    surface.setPointerCapture(event.pointerId);
    drag.current = {
      id: event.pointerId,
      x: event.clientX,
      y: event.clientY,
      left: surface.scrollLeft,
      top: surface.scrollTop,
    };
  }

  return (
    <section className="workflow-graph" aria-labelledby={`${id}-title`} ref={section}>
      <span ref={textMeter} className="workflow-graph-text-meter" aria-hidden="true" />
      <div className="workflow-graph-header">
        <div>
          <h3 id={`${id}-title`}>{title}</h3>
          {description ? <p className="space-muted">{description}</p> : null}
        </div>
        {toolbarActions ? (
          <div className="workflow-graph-header-actions">{toolbarActions}</div>
        ) : null}
      </div>
      <p className="workflow-graph-legend">
        Flèches pour parcourir · Entrée pour inspecter · Échap pour fermer
      </p>
      {!labelsReadable ? (
        <p id={`${id}-edge-label-help`} className="workflow-graph-label-help">
          Les libellés des liaisons restent disponibles au survol, au focus et dans le détail
          (Entrée).
        </p>
      ) : null}
      <div className="workflow-graph-edge-hint-slot">
        {hintEdge ? (
          <p className="workflow-graph-edge-hint" role="tooltip">
            {hintEdge.label}
          </p>
        ) : null}
      </div>
      {fitLimit ? (
        <p className="space-muted" role="status">
          Vue partielle à 20 %, centrée sur {fitLimit}. Le graphe est trop étendu pour tenir à
          l’écran ; faites défiler la surface ou utilisez les flèches pour parcourir les étapes.
        </p>
      ) : null}
      {graph.truncated ? (
        <p className="space-muted">
          Une partie du graphe est masquée car la définition dépasse la capacité de cette vue.
        </p>
      ) : null}
      <div className="workflow-graph-layout" data-inspecting={inspectorOpen}>
        <div className="workflow-graph-stage">
          {/* The scrollable canvas implements arrow-key and pointer panning. */}
          {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions */}
          <div
            className="workflow-graph-canvas"
            ref={scroller}
            // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- La surface défilable se parcourt avec les flèches.
            tabIndex={0}
            role="group"
            aria-label="Surface du graphe, défilement horizontal et vertical"
            onKeyDown={(event) => {
              if (event.target !== event.currentTarget) return;
              const offset = {
                ArrowLeft: [-80, 0],
                ArrowRight: [80, 0],
                ArrowUp: [0, -80],
                ArrowDown: [0, 80],
              }[event.key];
              if (!offset) return;
              event.preventDefault();
              event.currentTarget.scrollLeft += offset[0] ?? 0;
              event.currentTarget.scrollTop += offset[1] ?? 0;
            }}
            onPointerUp={(event) => {
              if (!drag.current) return;
              drag.current = null;
              const surface = event.currentTarget as Partial<
                Pick<HTMLDivElement, "hasPointerCapture" | "releasePointerCapture">
              >;
              if (surface.hasPointerCapture?.(event.pointerId))
                surface.releasePointerCapture?.(event.pointerId);
            }}
            onPointerDown={beginPan}
            onPointerMove={moveCanvas}
            onLostPointerCapture={() => {
              drag.current = null;
            }}
          >
            <div
              className="workflow-graph-zoom"
              style={{ width: width * zoom, height: height * zoom }}
            >
              <div
                className="workflow-graph-plane"
                style={{ width, height, transform: `scale(${String(zoom)})` }}
              >
                <svg
                  className="workflow-graph-edges"
                  width={width}
                  height={height}
                  aria-label="Liaisons du workflow"
                >
                  <defs>
                    <marker
                      id={marker}
                      viewBox="0 0 8 8"
                      refX={7}
                      refY={4}
                      markerWidth={6}
                      markerHeight={6}
                      orient="auto-start-reverse"
                    >
                      <path d="M0 0L8 4L0 8Z" fill="currentColor" />
                    </marker>
                  </defs>
                  <g transform={`scale(${String(textScale)})`}>
                    {graph.edges.map((edge) => {
                      const from = byId.get(edge.from);
                      const to = byId.get(edge.to);
                      if (!from || !to) return null;
                      const { d, labelX, labelY } = edgePlacement(from, to, edge);
                      const open = selectedEdge === edge;
                      const edgeState = resolveEdgeRuntimeState(from, to);
                      return (
                        <g
                          key={`${edge.from}>${edge.to}:${edge.label}`}
                          className="workflow-graph-link"
                          role="button"
                          data-edge-kind={edge.bindings ? "data" : "control"}
                          data-edge-state={edgeState}
                          tabIndex={0}
                          aria-label={`${from.label} → ${to.label} · ${edge.label}`}
                          aria-pressed={open}
                          aria-describedby={labelsReadable ? undefined : `${id}-edge-label-help`}
                          onMouseEnter={() => {
                            setHintEdge(edge);
                          }}
                          onMouseLeave={(event) => {
                            if (document.activeElement !== event.currentTarget) setHintEdge(null);
                          }}
                          onFocus={() => {
                            setHintEdge(edge);
                          }}
                          onBlur={() => {
                            setHintEdge(null);
                          }}
                          onClick={(event) => {
                            selectEdge(edge, event.currentTarget);
                          }}
                          onKeyDown={(event) => {
                            if (event.key !== "Enter" && event.key !== " ") return;
                            event.preventDefault();
                            selectEdge(edge, event.currentTarget);
                          }}
                        >
                          <path
                            className="workflow-graph-link-line"
                            d={d}
                            strokeDasharray={edge.bindings ? "3 3" : edge.loop ? "5 4" : undefined}
                            markerEnd={`url(#${marker})`}
                          />
                          <path className="workflow-graph-link-target" d={d} />
                          <GraphLinkLabel
                            label={edge.label}
                            readable={labelsReadable}
                            renderedFontSize={renderedLabelSize}
                            x={labelX}
                            y={labelY}
                          />
                        </g>
                      );
                    })}
                  </g>
                </svg>
                {graph.nodes.map((node) => {
                  const { x, y } = position(node, textScale);
                  const activity = nodeActivity(node);
                  const approvalRequired =
                    activity.attempts.some((attempt) => attempt.approval_required === true) ||
                    activity.actions.some((action) => action.state === "approval_required");
                  const showApproval = approvalRequired && node.state !== "approval_required";
                  const isActive =
                    node.kind !== "input" &&
                    node.kind !== "output" &&
                    (ACTIVE_NODE_STATES.has(node.state ?? "") ||
                      activity.attempts.some((attempt) => attempt.state === "running"));
                  const summary = showApproval
                    ? workflowStateLabel("approval_required")
                    : activitySummary(activity);
                  const summaryId = summary ? `${id}-activity-${node.id}` : undefined;
                  return (
                    <button
                      key={node.id}
                      className="workflow-graph-node"
                      data-workflow-node={node.id}
                      data-kind={node.kind}
                      data-state={node.state}
                      data-approval={
                        approvalRequired || node.state === "approval_required" || undefined
                      }
                      data-active={isActive || undefined}
                      type="button"
                      aria-label={`${node.label} · ${workflowNodeKinds[node.kind]}${node.state ? ` · ${workflowStateLabel(node.state)}` : ""}`}
                      aria-describedby={summaryId}
                      aria-pressed={selectedNode?.id === node.id}
                      style={{
                        left: x,
                        top: y,
                        width: NODE_WIDTH * textScale,
                        height: NODE_HEIGHT * textScale,
                      }}
                      onClick={(event) => {
                        selectNode(node, event.currentTarget);
                      }}
                      onKeyDown={(event) => {
                        if (focusNeighbour(node, event.key)) event.preventDefault();
                      }}
                    >
                      <span className="workflow-graph-node-icon" data-kind={node.kind}>
                        <WorkflowIcon kind={node.kind} />
                      </span>
                      <span className="workflow-graph-node-label">
                        <strong>{node.label}</strong>
                        <span className="workflow-graph-node-state" data-state={node.state}>
                          {node.state
                            ? workflowStateLabel(node.state)
                            : workflowNodeKinds[node.kind]}
                        </span>
                        {summaryId ? (
                          <span
                            id={summaryId}
                            className={
                              showApproval
                                ? "workflow-graph-observation workflow-graph-approval"
                                : "workflow-graph-observation"
                            }
                          >
                            {summary}
                          </span>
                        ) : null}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          </div>
          <div className="workflow-graph-toolbar" role="group" aria-label="Zoom du graphe">
            <Button
              className="control-button"
              isDisabled={zoom <= 0.2}
              aria-label="Réduire le graphe"
              onPress={() => {
                setFitLimit(null);
                setZoom((level) => Math.max(0.2, level - 0.2));
              }}
            >
              −
            </Button>
            <Button
              className="control-button"
              aria-label="Réinitialiser la vue du graphe"
              onPress={() => {
                setFitLimit(null);
                setZoom(1);
                if (scroller.current) {
                  scroller.current.scrollLeft = 0;
                  scroller.current.scrollTop = 0;
                }
              }}
            >
              {new Intl.NumberFormat("fr", { maximumFractionDigits: 2 }).format(zoom * 100)} %
            </Button>
            <Button
              className="control-button"
              isDisabled={zoom >= 2}
              aria-label="Agrandir le graphe"
              onPress={() => {
                setFitLimit(null);
                setZoom((level) => Math.min(2, level + 0.2));
              }}
            >
              +
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                const surface = scroller.current;
                if (!surface) return;
                const padBottom =
                  Number.parseFloat(window.getComputedStyle(surface).paddingBottom) || 0;
                const usableHeight = Math.max(1, surface.clientHeight - padBottom);
                const requested = Math.min(
                  1,
                  (surface.clientWidth - 8) / width,
                  (usableHeight - 8) / height,
                );
                const fitted = Math.max(0.2, requested);
                const active = graph.nodes.find(
                  (node) =>
                    node.kind !== "input" &&
                    node.kind !== "output" &&
                    [
                      "running",
                      "queued",
                      "ready",
                      "waiting_evidence",
                      "awaiting_decision",
                      "blocked",
                      "dispatched",
                      "awaiting_observation",
                      "outcome_unknown",
                    ].includes(node.state ?? ""),
                );
                const anchor = selectedNode ?? active ?? graph.nodes[0];
                const limited = requested < 0.2 && anchor !== undefined;
                setFitLimit(limited ? anchor.label : null);
                setZoom(fitted);
                const point = anchor ? position(anchor, textScale) : { x: 0, y: 0 };
                setFitAnchor({
                  left: limited
                    ? Math.max(
                        0,
                        point.x * fitted -
                          Math.max(0, (surface.clientWidth - NODE_WIDTH * textScale * fitted) / 2),
                      )
                    : 0,
                  top: limited
                    ? Math.max(
                        0,
                        point.y * fitted -
                          Math.max(0, (usableHeight - NODE_HEIGHT * textScale * fitted) / 2),
                      )
                    : 0,
                });
              }}
            >
              Ajuster à la vue
            </Button>
            {hasRuntimeStates ? (
              <Button
                className="control-button"
                data-testid="workflow-graph-follow-toggle"
                onPress={() => {
                  setFollowActive((prev) => !prev);
                }}
              >
                {followActive ? "Figer la vue" : "Suivre l’étape active"}
              </Button>
            ) : null}
          </div>
        </div>
        {inspectorOpen ? (
          <aside
            className="workflow-graph-inspector"
            aria-label="Détail du graphe"
            tabIndex={-1}
            ref={inspector}
            data-testid="workflow-graph-inspector"
          >
            <div className="workflow-graph-inspector-head">
              <div>
                <span className="space-muted">
                  {selectedNode ? workflowNodeKinds[selectedNode.kind] : "Liaison"}
                </span>
                <h4>{selectedNode?.label ?? selectedEdge?.label}</h4>
              </div>
              <Button
                className="control-button"
                aria-label="Fermer le détail du graphe"
                onPress={closeInspector}
              >
                Fermer
              </Button>
            </div>
            {selectedNode ? (
              <>
                {selectedNode.state ? (
                  <span className="workflow-graph-node-state" data-state={selectedNode.state}>
                    {workflowStateLabel(selectedNode.state)}
                  </span>
                ) : null}
                <ObservedActivity node={selectedNode} />
                <NodeValues
                  title={graph.fromDefinition ? "Entrées déclarées" : "Entrées"}
                  values={selectedNode.inputs ?? {}}
                />
                <NodeValues
                  title={graph.fromDefinition ? "Sorties déclarées" : "Sorties"}
                  values={selectedNode.outputs ?? {}}
                />
                {actionsForNode?.(selectedNode)}
                {selectedNode.technical ? (
                  <details className="q20-tech-details">
                    <summary>Détails techniques</summary>
                    <StructuredDataView
                      compact
                      fields={[
                        {
                          label: "Propriétés techniques",
                          value: String(Object.keys(selectedNode.technical).length),
                        },
                      ]}
                      data={selectedNode.technical}
                    />
                  </details>
                ) : null}
              </>
            ) : selectedEdge ? (
              <>
                <NodeValues
                  title={selectedEdge.bindings ? "Liaison déclarée" : "Parcours déclaré"}
                  values={{
                    Départ: byId.get(selectedEdge.from)?.label,
                    Destination: byId.get(selectedEdge.to)?.label,
                  }}
                />
                {selectedEdge.bindings ? (
                  <NodeValues
                    title="Entrées de l’action"
                    values={Object.fromEntries(
                      selectedEdge.bindings.map(({ input, path }) => [input, path]),
                    )}
                  />
                ) : null}
              </>
            ) : null}
          </aside>
        ) : null}
      </div>
    </section>
  );
}

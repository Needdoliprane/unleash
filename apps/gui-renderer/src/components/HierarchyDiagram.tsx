// SPDX-License-Identifier: Apache-2.0

import { useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import type { TimelineEventItem } from "../ipc/types";
import { formatEnumLabel } from "../spaces/shared";
import type { HierarchyMission } from "./HierarchyInspector";
import { Icon } from "./Icons";
import {
  HIERARCHY_LEVELS,
  LEVEL_ROLE,
  eventRelatesToAgent,
  type HierarchyAgent,
  type InvocationRow,
} from "./hierarchyData";
import { rolePolicyLabel, useRoleModelPolicy, type RolePolicyReader } from "./useRoleModelPolicy";

export type HierarchyTarget =
  { kind: "agent"; id: string } | { kind: "link"; id: string; parentId: string };

type Point = { x: number; y: number; width: number; height: number };

function CardModelPolicy({
  descriptionId,
  reader,
  projectId,
  roleVersionId,
}: {
  descriptionId: string;
  reader: RolePolicyReader | null;
  projectId: string | null;
  roleVersionId: string | null;
}) {
  const policy = useRoleModelPolicy(reader, projectId, roleVersionId);
  return (
    <>
      {roleVersionId ? (
        <span className="hierarchy-node-detail" title={roleVersionId}>
          {policy.roleName
            ? `Rôle · ${policy.roleName}${policy.roleVersion !== undefined ? ` v${String(policy.roleVersion)}` : ""}`
            : "Rôle publié"}
        </span>
      ) : null}
      <span className="hierarchy-node-detail" id={descriptionId}>
        {policy.kind === "ready" ? "Politique modèle · " : ""}
        {rolePolicyLabel(policy)}
      </span>
    </>
  );
}

export function HierarchyDiagram({
  agents,
  rolePolicyReader = null,
  selected,
  highlightedIds = [],
  events = null,
  invocations = null,
  mission = null,
  onSelect,
  onCreateAgent,
}: {
  agents: readonly HierarchyAgent[];
  rolePolicyReader?: RolePolicyReader | null;
  selected: HierarchyTarget | null;
  highlightedIds?: readonly string[];
  events?: readonly TimelineEventItem[] | null;
  invocations?: readonly InvocationRow[] | null;
  mission?: HierarchyMission | null;
  onSelect: (target: HierarchyTarget) => void;
  onCreateAgent?: ((level: HierarchyAgent["node"]["level"]) => void) | undefined;
}) {
  const arrowId = useId();
  const invocationCounts = new Map<string, number>();
  if (agents.length && invocations) {
    for (const { agentId } of invocations) {
      invocationCounts.set(agentId, (invocationCounts.get(agentId) ?? 0) + 1);
    }
  }
  const canvas = useRef<HTMLDivElement>(null);
  const [positions, setPositions] = useState<Record<string, Point>>({});

  useLayoutEffect(() => {
    const root = canvas.current;
    if (!root) return;
    const measure = () => {
      const bounds = root.getBoundingClientRect();
      const next: Record<string, Point> = {};
      root.querySelectorAll<HTMLButtonElement>("[data-agent-id]").forEach((el) => {
        const id = el.dataset.agentId;
        const rect = el.getBoundingClientRect();
        if (id)
          next[id] = {
            x: rect.left - bounds.left,
            y: rect.top - bounds.top,
            width: rect.width,
            height: rect.height,
          };
      });
      setPositions(next);
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(root);
    root.querySelectorAll("[data-agent-id]").forEach((el) => observer?.observe(el));
    return () => {
      observer?.disconnect();
    };
  }, [agents]);

  function navigate(event: KeyboardEvent<HTMLButtonElement>, id: string) {
    const keys = ["ArrowRight", "ArrowDown", "ArrowLeft", "ArrowUp", "Home", "End"];
    if (!keys.includes(event.key)) return;
    event.preventDefault();
    const nodes = [
      ...(canvas.current?.querySelectorAll<HTMLButtonElement>("[data-agent-id]") ?? []),
    ];
    const index = nodes.findIndex((node) => node.dataset.agentId === id);
    const target =
      event.key === "Home"
        ? 0
        : event.key === "End"
          ? nodes.length - 1
          : Math.max(
              0,
              Math.min(
                nodes.length - 1,
                index + (["ArrowRight", "ArrowDown"].includes(event.key) ? 1 : -1),
              ),
            );
    nodes[target]?.focus();
  }

  return (
    <div className="hierarchy-diagram" role="group" aria-label="Graphe des niveaux N+2, N+1 et N">
      <div className="hierarchy-canvas" ref={canvas} data-testid="agent-hierarchy-graph">
        <svg className="hierarchy-connections" aria-hidden="true">
          <defs>
            <marker
              id={arrowId}
              viewBox="0 0 8 8"
              refX="7"
              refY="4"
              markerWidth="5"
              markerHeight="5"
              orient="auto-start-reverse"
            >
              <path d="M 0 0 L 8 4 L 0 8 z" className="hierarchy-arrow" />
            </marker>
          </defs>
          {agents.map(({ node }) => {
            const from = node.parentId ? positions[node.parentId] : undefined;
            const to = positions[node.id];
            if (!from || !to) return null;
            const horizontal = to.x > from.x;
            const x1 = from.x + (horizontal ? from.width : from.width / 2);
            const y1 = from.y + (horizontal ? from.height / 2 : from.height);
            const x2 = to.x + (horizontal ? 0 : to.width / 2);
            const y2 = to.y + (horizontal ? to.height / 2 : 0);
            const d = horizontal
              ? ["M", x1, y1, "C", (x1 + x2) / 2, y1, (x1 + x2) / 2, y2, x2, y2].join(" ")
              : ["M", x1, y1, "C", x1, (y1 + y2) / 2, x2, (y1 + y2) / 2, x2, y2].join(" ");
            return (
              <path
                key={node.id}
                className="hierarchy-link-line"
                d={d}
                markerEnd={`url(#${arrowId})`}
                data-highlighted={highlightedIds.includes(node.id) || selected?.id === node.id}
              />
            );
          })}
        </svg>
        {HIERARCHY_LEVELS.map((level) => (
          <section
            key={level}
            className="hierarchy-tier-column"
            aria-label={`${level} · ${LEVEL_ROLE[level]}`}
          >
            <header>
              <span className="hierarchy-tier-mark">{level}</span>
              <h4>{LEVEL_ROLE[level]}</h4>
              <span className="space-muted">
                {agents.filter(({ node }) => node.level === level).length}
              </span>
            </header>
            <div className="hierarchy-tier-agents">
              {agents
                .filter(({ node }) => node.level === level)
                .map(({ node, name, governance, globalGovernance, roleVersionId, projectId }) => {
                  const policyId = `${arrowId}-policy-${encodeURIComponent(node.id)}`;
                  const parent = agents.find((agent) => agent.node.id === node.parentId);
                  const relatedEvents =
                    events?.filter((item) => eventRelatesToAgent(item, node.id)) ?? [];
                  const invocationCount = invocations
                    ? (invocationCounts.get(node.id) ?? 0)
                    : undefined;
                  const invocationLabel =
                    invocationCount === 1 ? "exécution chargée" : "exécutions chargées";
                  const linkEvents = parent
                    ? relatedEvents.filter((item) => eventRelatesToAgent(item, parent.node.id))
                    : [];
                  const linkActivityLabel =
                    linkEvents.length > 0
                      ? `${String(linkEvents.length)} événement${linkEvents.length === 1 ? "" : "s"}`
                      : null;
                  const assignedMission =
                    mission &&
                    (mission.leaderAgentId === node.id ||
                      mission.ownerAgentId === node.id ||
                      relatedEvents.some(
                        ({ envelope }) => envelope.payload.mission_id === mission.id,
                      ))
                      ? mission
                      : null;
                  const highlighted = selected?.id === node.id || highlightedIds.includes(node.id);
                  const governanceState =
                    globalGovernance && globalGovernance.status !== "active"
                      ? globalGovernance.status
                      : governance?.status;
                  const state =
                    governanceState && governanceState !== "active"
                      ? governanceState
                      : node.logicalState;
                  return (
                    <article className="hierarchy-agent-card" key={node.id}>
                      <button
                        type="button"
                        className="hierarchy-node"
                        aria-label={`Inspecter ${name} — ${level}`}
                        aria-describedby={policyId}
                        aria-pressed={highlighted}
                        data-agent-id={node.id}
                        data-agent-level={level}
                        data-state={state}
                        onClick={() => {
                          onSelect({ kind: "agent", id: node.id });
                        }}
                        onKeyDown={(event) => {
                          navigate(event, node.id);
                        }}
                      >
                        <span className="hierarchy-node-top">
                          <span className="hierarchy-node-symbol" aria-hidden="true">
                            <Icon
                              name={
                                level === "N+2"
                                  ? "diamond"
                                  : level === "N+1"
                                    ? "command"
                                    : "terminal"
                              }
                            />
                          </span>
                          <span className="hierarchy-node-state">
                            <span aria-hidden="true" />
                            {state === "suspended"
                              ? "Suspendu"
                              : state === "revoked"
                                ? "Révoqué"
                                : formatEnumLabel(state)}
                          </span>
                        </span>
                        <strong>{name}</strong>
                        {assignedMission ? (
                          <span className="hierarchy-node-detail">{assignedMission.title}</span>
                        ) : null}
                        {!roleVersionId && node.role && node.role !== "non renseigné" ? (
                          <span className="hierarchy-node-detail">{node.role}</span>
                        ) : null}
                        {node.model && node.model !== "non renseigné" ? (
                          <span className="hierarchy-node-detail">Modèle · {node.model}</span>
                        ) : null}
                        <CardModelPolicy
                          descriptionId={policyId}
                          reader={rolePolicyReader}
                          projectId={projectId}
                          roleVersionId={roleVersionId ?? null}
                        />
                        {events ? (
                          <span className="hierarchy-node-detail">
                            {relatedEvents.length === 0
                              ? "Aucun événement récent"
                              : `${String(relatedEvents.length)} événement${relatedEvents.length === 1 ? "" : "s"} récent${relatedEvents.length === 1 ? "" : "s"}`}
                          </span>
                        ) : null}
                        {invocationCount !== undefined ? (
                          <span
                            className="hierarchy-node-detail"
                            title="Exécutions visibles parmi les 100 entrées chargées"
                          >
                            {invocationCount === 0
                              ? "Aucune exécution chargée"
                              : `${String(invocationCount)} ${invocationLabel}`}
                          </span>
                        ) : null}
                        {node.blockedReason ? (
                          <span className="hierarchy-node-detail">{node.blockedReason}</span>
                        ) : null}
                      </button>
                      {parent ? (
                        <button
                          type="button"
                          className="hierarchy-link-badge"
                          data-hierarchy-link={node.id}
                          aria-pressed={selected?.kind === "link" && selected.id === node.id}
                          aria-label={`Lien de ${parent.name} à ${name}${linkActivityLabel ? ` · ${linkActivityLabel}` : ""}`}
                          onClick={() => {
                            onSelect({ kind: "link", id: node.id, parentId: parent.node.id });
                          }}
                        >
                          <Icon name="corner-down-right" /> {parent.name}
                          {linkActivityLabel ? (
                            <span title="Événements récents qui concernent les deux agents">
                              {" "}
                              · {linkActivityLabel}
                            </span>
                          ) : null}
                        </button>
                      ) : null}
                    </article>
                  );
                })}
              {agents.every(({ node }) => node.level !== level) ? (
                <div className="hierarchy-empty-tier">
                  <p>Aucun agent affiché</p>
                  {onCreateAgent ? (
                    <button
                      type="button"
                      className="control-button"
                      onClick={() => {
                        onCreateAgent(level);
                      }}
                    >
                      Ajouter un agent {level}
                    </button>
                  ) : null}
                </div>
              ) : null}
            </div>
          </section>
        ))}
      </div>
    </div>
  );
}

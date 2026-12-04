// SPDX-License-Identifier: Apache-2.0

import { useId, useState, type KeyboardEvent } from "react";
import { formatEnumLabel } from "../spaces/shared";
import { HIERARCHY_LEVELS, LEVEL_ROLE, type HierarchyAgent } from "./hierarchyData";

const NODE_WIDTH = 174;
const NODE_HEIGHT = 64;
const CELL_WIDTH = 194;
const ROW_HEIGHT = 128;
const INSET = 14;
const LINK_ANCHOR = NODE_WIDTH - 26;

type Node = HierarchyAgent & { x: number; y: number };

export type HierarchyTarget =
  { kind: "agent"; id: string } | { kind: "link"; id: string; parentId: string };

export function HierarchyDiagram({
  agents,
  selected,
  onSelect,
}: {
  agents: readonly HierarchyAgent[];
  selected: HierarchyTarget | null;
  onSelect: (target: HierarchyTarget) => void;
}) {
  const arrowId = useId();
  const graphId = useId();
  const [zoomed, setZoomed] = useState(false);
  const tiers = HIERARCHY_LEVELS.map((level, index) => {
    const y = index * ROW_HEIGHT;
    const nodes = agents
      .filter(({ node }) => node.level === level)
      .map((agent, column): Node => ({
        ...agent,
        x: INSET + CELL_WIDTH * column,
        y: y + 28,
      }));
    return { level, y, nodes };
  });
  const nodes = tiers.flatMap((tier) => tier.nodes);
  const byId = new Map(nodes.map((agent) => [agent.node.id, agent]));
  const width = Math.max(1, ...tiers.map((tier) => tier.nodes.length)) * CELL_WIDTH + INSET;
  const height = ROW_HEIGHT * tiers.length - 22;
  const scale = zoomed ? 1.35 : 1;

  return (
    <div className="hierarchy-diagram" role="group" aria-label="Graphe des niveaux N+2, N+1 et N">
      <div id={graphId} className="hierarchy-scroll">
        <svg
          className="hierarchy-svg"
          width={Math.round(width * scale)}
          height={Math.round(height * scale)}
          viewBox={`0 0 ${String(width)} ${String(height)}`}
          data-testid="agent-hierarchy-graph"
        >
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

          {tiers.map(({ level, y, nodes: tierNodes }) => (
            <g key={level} aria-hidden="true">
              <text x={INSET} y={y + 17} className="hierarchy-tier">
                {level} · {LEVEL_ROLE[level]}
              </text>
              {tierNodes.length === 0 ? (
                <text x={INSET} y={y + 58} className="hierarchy-empty-tier">
                  Aucun agent affiché
                </text>
              ) : null}
            </g>
          ))}

          {nodes.map(({ node, x, y, name }) => {
            const parent = node.parentId ? byId.get(node.parentId) : undefined;
            if (!parent || parent.node.id === node.id) {
              return null;
            }
            const target: HierarchyTarget = { kind: "link", id: node.id, parentId: parent.node.id };
            const isSelected = selected?.kind === "link" && selected.id === node.id;
            const fromX = parent.x + LINK_ANCHOR;
            const fromY = parent.y + NODE_HEIGHT;
            const toX = x + LINK_ANCHOR;
            const toY = y;
            const midY = (fromY + toY) / 2;
            const curve =
              parent.y < y
                ? `M ${String(fromX)} ${String(fromY)} C ${String(fromX)} ${String(midY)}, ${String(toX)} ${String(midY)}, ${String(toX)} ${String(toY)}`
                : `M ${String(fromX)} ${String(fromY)} Q ${String((fromX + toX) / 2)} ${String(fromY + 34)} ${String(toX)} ${String(y + NODE_HEIGHT)}`;

            return (
              <g
                role="button"
                tabIndex={0}
                key={node.id}
                className="hierarchy-link"
                data-selected={isSelected}
                data-hierarchy-link={node.id}
                aria-pressed={isSelected}
                aria-label={`Lien de ${parent.name} à ${name}`}
                onClick={() => {
                  onSelect(target);
                }}
                onKeyDown={(event: KeyboardEvent<SVGGElement>) => {
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    onSelect(target);
                  }
                }}
              >
                <path className="hierarchy-link-hit" d={curve} />
                <path className="hierarchy-link-line" d={curve} markerEnd={`url(#${arrowId})`} />
              </g>
            );
          })}

          {nodes.map(({ node, x, y, name }) => (
            <foreignObject
              key={node.id}
              x={x}
              y={y}
              width={NODE_WIDTH}
              height={NODE_HEIGHT}
              className="hierarchy-node-slot"
            >
              <button
                type="button"
                className="hierarchy-node"
                aria-label={`Inspecter ${name} — ${node.level}`}
                aria-pressed={selected?.kind === "agent" && selected.id === node.id}
                data-agent-id={node.id}
                data-agent-level={node.level}
                data-state={node.logicalState}
                onClick={() => {
                  onSelect({ kind: "agent", id: node.id });
                }}
              >
                <svg
                  aria-hidden="true"
                  className="hierarchy-node-icon"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                >
                  {node.level === "N+2" ? (
                    <path d="m12 3 8 9-8 9-8-9zM8 12h8" strokeWidth="1.5" strokeLinejoin="round" />
                  ) : node.level === "N+1" ? (
                    <path
                      d="M9 4h6v6H9zM4 16h6v4H4zM14 16h6v4h-6zM12 10v3m-5 3v-3h10v3"
                      strokeWidth="1.5"
                      strokeLinejoin="round"
                    />
                  ) : (
                    <path
                      d="M4 5h16v14H4zM7 9l3 3-3 3m5 0h5"
                      strokeWidth="1.5"
                      strokeLinejoin="round"
                    />
                  )}
                </svg>
                <span className="hierarchy-node-label">
                  <strong title={name}>{name}</strong>
                  <span>{formatEnumLabel(node.logicalState)}</span>
                </span>
              </button>
            </foreignObject>
          ))}
        </svg>
      </div>
      <button
        type="button"
        className="control-button hierarchy-zoom"
        aria-controls={graphId}
        onClick={() => {
          setZoomed((value) => !value);
        }}
      >
        {zoomed ? "Rétablir la taille du graphe" : "Agrandir le graphe"}
      </button>
    </div>
  );
}

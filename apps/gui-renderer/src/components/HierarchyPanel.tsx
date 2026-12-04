// SPDX-License-Identifier: Apache-2.0

import { useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import type { AgentNode, GuiQueryInput, TimelineEventItem, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { CommandFeedbackBox, QueryStateView, formatEnumLabel } from "../spaces/shared";
import { useOrchestrationCommand } from "../spaces/useOrchestrationCommand";
import { HierarchyDiagram, type HierarchyTarget } from "./HierarchyDiagram";
import { HierarchyInspector, type HierarchyMission } from "./HierarchyInspector";
import { SmartField } from "./SmartField";
import {
  HIERARCHY_LEVELS,
  LEVEL_ROLE,
  decodeHierarchyAgentPage,
  eventDate,
  eventLabel,
  eventRelatesToAgent,
  toHierarchyAgents,
  withVisibleAncestors,
} from "./hierarchyData";
import { useHierarchyActivity } from "./useHierarchyActivity";
import "./HierarchyPanel.css";

const PAGE_SIZE = 100;
const GRAPH_AGENTS_PER_LEVEL = 3;

type Selection = HierarchyTarget | { kind: "event"; item: TimelineEventItem };

type Props = {
  transport: TransportAdapter;
  projectId: string | null;
  enabled: boolean;
  attempt: number;
  demoAgents?: readonly AgentNode[];
  mission?: HierarchyMission | null;
  onRefresh: () => void;
  onOpenActivity?: () => void;
  onOpenDecision?: () => void;
};

export function HierarchyPanel(props: Props) {
  return <ScopedHierarchyPanel key={props.projectId ?? "global"} {...props} />;
}

function ScopedHierarchyPanel({
  transport,
  projectId,
  enabled,
  attempt,
  demoAgents,
  mission = null,
  onRefresh,
  onOpenActivity,
  onOpenDecision,
}: Props) {
  const titleId = useId();
  const timelineTitleId = useId();
  const [selection, setSelection] = useState<Selection | null>(null);
  const [focusedAgentId, setFocusedAgentId] = useState("");
  const [cursorHistory, setCursorHistory] = useState<(string | null)[]>([]);
  const cursor = cursorHistory.at(-1) ?? null;
  const graphTrigger = useRef<HTMLElement | SVGElement | null>(null);
  const inspectorArea = useRef<HTMLDivElement>(null);
  const demo = demoAgents !== undefined;
  const activity = useHierarchyActivity(transport, projectId, enabled, demo, attempt);
  const effectiveAttempt = attempt + activity.agentChanges;
  const command = useOrchestrationCommand(transport, onRefresh);

  const request = useMemo<GuiQueryInput | null>(
    () =>
      enabled && !demo
        ? {
            project_id: projectId,
            payload: { page_size: PAGE_SIZE, ...(cursor ? { opaque_cursor: cursor } : {}) },
          }
        : null,
    [cursor, demo, enabled, projectId],
  );
  const decodePage = useMemo(
    () => (value: unknown) => ({
      ...decodeHierarchyAgentPage(value),
      requestedCursor: cursor,
    }),
    [cursor],
  );
  const agentsRead = useIpcRead(transport, "ListAgents", request, decodePage, effectiveAttempt);
  const snapshot = agentsRead.state === "ready" ? agentsRead.data : agentsRead.previousData;
  const page = request && snapshot?.requestedCursor === cursor ? snapshot : null;
  const hasMissingParents = useMemo(() => {
    if (!page || projectId === null) return false;
    const ids = new Set(page.items.map(({ node }) => node.id));
    return page.items.some(({ node }) => node.parentId && !ids.has(node.parentId));
  }, [page, projectId]);
  // The graph uses the authorized unscoped projection solely to resolve explicitly linked ancestors.
  const globalRequest = useMemo<GuiQueryInput | null>(
    () => (hasMissingParents ? { project_id: null, payload: { page_size: PAGE_SIZE } } : null),
    [hasMissingParents],
  );
  const ancestorsRead = useIpcRead(
    transport,
    "ListAgents",
    globalRequest,
    decodeHierarchyAgentPage,
    effectiveAttempt,
  );

  const allAgents = useMemo(() => {
    if (demoAgents) return toHierarchyAgents(demoAgents);
    if (!page) return [];
    const ancestors =
      ancestorsRead.state === "ready" ? ancestorsRead.data : ancestorsRead.previousData;
    return globalRequest && ancestors
      ? withVisibleAncestors(page.items, ancestors.items)
      : page.items;
  }, [ancestorsRead, demoAgents, globalRequest, page]);

  const focusedAgent = allAgents.find(({ node }) => node.id === focusedAgentId);
  const visibleAgents = focusedAgent
    ? withVisibleAncestors(
        [
          focusedAgent,
          ...allAgents
            .filter(({ node }) => node.parentId === focusedAgent.node.id)
            .slice(0, GRAPH_AGENTS_PER_LEVEL),
        ],
        allAgents,
      )
    : withVisibleAncestors(
        HIERARCHY_LEVELS.flatMap((level) =>
          allAgents.filter(({ node }) => node.level === level).slice(0, GRAPH_AGENTS_PER_LEVEL),
        ),
        allAgents,
      );
  const event =
    selection?.kind === "event" &&
    (!activity.streamId || selection.item.envelope.stream_id === activity.streamId)
      ? selection.item
      : null;
  const agent =
    selection?.kind === "event"
      ? event && (allAgents.find(({ node }) => eventRelatesToAgent(event, node.id)) ?? null)
      : (allAgents.find(({ node }) => node.id === selection?.id) ?? null);
  const inspecting = selection !== null && (agent !== null || event !== null);
  const parent =
    selection?.kind === "link"
      ? (allAgents.find(({ node }) => node.id === selection.parentId) ?? null)
      : null;

  function activate(target: Selection) {
    const current = document.activeElement;
    if (
      (current instanceof HTMLElement || current instanceof SVGElement) &&
      !inspectorArea.current?.contains(current)
    ) {
      graphTrigger.current = current;
    }
    setSelection(target);
  }

  function closeInspector() {
    setSelection(null);
    const trigger = graphTrigger.current;
    if (trigger?.isConnected) trigger.focus({ preventScroll: true });
  }

  function setPage(next: (previous: (string | null)[]) => (string | null)[]) {
    setCursorHistory(next);
    setFocusedAgentId("");
    setSelection(null);
  }

  const graph =
    allAgents.length > 0 ? (
      <>
        {allAgents.length > GRAPH_AGENTS_PER_LEVEL ? (
          <SmartField
            label="Rechercher un agent"
            placeholder="Nom, rôle ou état"
            value={focusedAgentId}
            onValueChange={(id) => {
              setFocusedAgentId(id);
              if (id) activate({ kind: "agent", id });
            }}
            options={allAgents.map(({ node, name }) => ({
              value: node.id,
              label: name,
              description: `${node.level} · ${LEVEL_ROLE[node.level]}`,
              keywords: [node.id, formatEnumLabel(node.logicalState)],
            }))}
          />
        ) : null}
        <HierarchyDiagram
          agents={visibleAgents}
          selected={selection?.kind === "event" ? null : selection}
          onSelect={activate}
        />
        {visibleAgents.length < allAgents.length ? (
          <div className="hierarchy-graph-footer">
            <span>
              {visibleAgents.length} agents affichés sur {allAgents.length}
            </span>
            {focusedAgent ? (
              <Button
                className="control-button"
                onPress={() => {
                  setFocusedAgentId("");
                  setSelection(null);
                }}
              >
                Revoir l’organisation
              </Button>
            ) : null}
          </div>
        ) : null}
      </>
    ) : null;
  const feedback = (
    <CommandFeedbackBox
      state={command.state}
      testId="hierarchy-command-feedback"
      onRetryPreserved={() => {
        void command.retryPreserved();
      }}
      onInspectReceipt={() => {
        void command.inspectReceipt();
      }}
    />
  );

  return (
    <section className="hierarchy-section" aria-labelledby={titleId}>
      <div className="hierarchy-heading">
        <h3 id={titleId}>Organisation des agents</h3>
        {enabled ? (
          <Button className="control-button" onPress={onRefresh}>
            Actualiser
          </Button>
        ) : null}
      </div>
      <div className="hierarchy-grid" data-inspecting={inspecting}>
        <div className="hierarchy-graph">
          {demo ? (
            graph
          ) : !enabled ? (
            <p className="space-empty-note">Connectez le service pour voir les agents.</p>
          ) : (
            <QueryStateView
              reading={agentsRead}
              emptyCheck={(data) => data.items.length === 0}
              emptyLabel={
                projectId ? "Aucun agent enregistré dans ce projet." : "Aucun agent enregistré."
              }
              errorLabel="Impossible de charger les agents."
              loadingLabel="Chargement des agents…"
              onRetry={onRefresh}
            >
              {() => null}
            </QueryStateView>
          )}
          {demo ? null : graph}
          {agentsRead.state === "ready" && (page?.nextCursor || cursorHistory.length > 0) ? (
            <div className="space-actions">
              <Button
                className="control-button"
                isDisabled={cursorHistory.length === 0}
                onPress={() => {
                  setPage((history) => history.slice(0, -1));
                }}
              >
                Agents précédents
              </Button>
              <Button
                className="control-button"
                isDisabled={!page?.nextCursor}
                onPress={() => {
                  if (page?.nextCursor) setPage((history) => [...history, page.nextCursor]);
                }}
              >
                Agents suivants
              </Button>
            </div>
          ) : null}
        </div>
        <div ref={inspectorArea} className="hierarchy-inspector-slot" hidden={!inspecting}>
          {selection && (agent || event) ? (
            <HierarchyInspector
              key={event?.envelope.event_id ?? agent?.node.id}
              transport={transport}
              agent={agent}
              parent={parent}
              event={event}
              recentEvents={activity.events}
              mission={mission}
              attempt={effectiveAttempt}
              demo={demo}
              command={command}
              freshAgents={agentsRead.state === "ready"}
              feedback={feedback}
              onRefresh={onRefresh}
              onClose={closeInspector}
              onOpenActivity={onOpenActivity}
              onOpenDecision={onOpenDecision}
              onSelectEvent={(item) => {
                activate({ kind: "event", item });
              }}
            />
          ) : null}
        </div>

        <section className="hierarchy-timeline" aria-labelledby={timelineTitleId}>
          <div className="hierarchy-timeline-heading">
            <h4 id={timelineTitleId}>Activité récente</h4>
            {onOpenActivity ? (
              <Button className="control-button" onPress={onOpenActivity}>
                Voir le journal
              </Button>
            ) : null}
          </div>
          {activity.events.length > 0 ? (
            <ol>
              {activity.events.map((item) => {
                const { envelope } = item;
                const date = eventDate(envelope.occurred_at);
                const involved = allAgents.find(({ node }) => eventRelatesToAgent(item, node.id));
                return (
                  <li key={envelope.event_id}>
                    <button
                      type="button"
                      className="hierarchy-event"
                      data-severity={item.severity}
                      data-event-id={envelope.event_id}
                      aria-pressed={event?.envelope.event_id === envelope.event_id}
                      onClick={() => {
                        activate({ kind: "event", item });
                      }}
                    >
                      <svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                        {item.severity === "info" ? (
                          <circle cx="12" cy="12" r="4" strokeWidth="2" />
                        ) : (
                          <path d="M12 5v8m0 4h.01" strokeWidth="2" strokeLinecap="round" />
                        )}
                      </svg>
                      <span>
                        <strong>{eventLabel(item)}</strong>
                        {involved ? <span className="space-muted">{involved.name}</span> : null}
                        {date ? (
                          <time dateTime={envelope.occurred_at} title={date.exact}>
                            {date.relative}
                          </time>
                        ) : null}
                      </span>
                    </button>
                  </li>
                );
              })}
            </ol>
          ) : (
            <p className="space-empty-note" role="status">
              {activity.state === "error" || activity.state === "idle"
                ? "Activité indisponible."
                : activity.state === "loading"
                  ? "Chargement de l’activité…"
                  : "Aucun événement récent."}
            </p>
          )}
          {activity.disconnected && activity.events.length > 0 ? (
            <p className="space-muted" role="status">
              Suivi en direct interrompu. Derniers événements lus.
            </p>
          ) : null}
        </section>
      </div>
      {inspecting ? null : feedback}
    </section>
  );
}

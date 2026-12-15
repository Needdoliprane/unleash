// SPDX-License-Identifier: Apache-2.0

import { useEffect, useMemo, useRef, type ReactNode } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TimelineEventItem, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import {
  QueryStateView,
  asRecord,
  decodeRecordList,
  formatEnumLabel,
  isValidUuid,
  readOptionalNumber,
  readOptionalString,
  readString,
  type useSpaceCommand,
} from "../spaces/shared";
import { isOrchestrationCommandLocked } from "../spaces/useOrchestrationCommand";
import { AgentReassignmentForm } from "./AgentReassignmentForm";
import { AgentGovernanceActions } from "./AgentGovernanceActions";
import {
  LEVEL_ROLE,
  decodeInvocations,
  decodeAgentGovernance,
  eventDate,
  eventDescription,
  eventLabel,
  eventRelatesToAgent,
  type HierarchyAgent,
} from "./hierarchyData";
import { rolePolicyLabel, useRoleModelPolicy, type RolePolicyReader } from "./useRoleModelPolicy";

export type HierarchyMission = {
  id: string;
  projectId: string;
  title: string;
  revision: number;
  leaderAgentId: string | null;
  ownerAgentId: string | null;
};

function decodeTerminals(value: unknown) {
  return decodeRecordList(value, ["items"]).flatMap((row) => {
    const id = readOptionalString(row, "terminal_id");
    const missionId = readOptionalString(row, "mission_id");
    return id && missionId
      ? [
          {
            id,
            ownerAgentId: readOptionalString(row, "owner_agent_id"),
            missionId,
            name: readString(row, "purpose_key", "Terminal"),
            state: readString(row, "state", "unknown"),
          },
        ]
      : [];
  });
}

function decodeAgentDetail(value: unknown) {
  const row = asRecord(value);
  return {
    agentId: readOptionalString(row, "agent_id"),
    projectId: readOptionalString(row, "project_id"),
    sessionId: readOptionalString(row, "session_id"),
    revision: readOptionalNumber(row, "revision"),
    roleVersionId: readOptionalString(row, "role_version_id"),
    governance: decodeAgentGovernance(row.governance),
    globalGovernance: decodeAgentGovernance(row.global_governance),
  };
}

export function HierarchyInspector({
  transport,
  agent,
  parent,
  event,
  recentEvents,
  mission,
  attempt,
  demo,
  rolePolicyReader,
  command,
  freshAgents,
  feedback,
  onClose,
  onRefresh,
  onOpenActivity,
  onOpenTerminal,
  onOpenRun,
  onOpenDecision,
  onSelectEvent,
}: {
  transport: TransportAdapter;
  agent: HierarchyAgent | null;
  parent: HierarchyAgent | null;
  event: TimelineEventItem | null;
  recentEvents: readonly TimelineEventItem[];
  mission: HierarchyMission | null;
  attempt: number;
  demo: boolean;
  rolePolicyReader: RolePolicyReader | null;
  command: ReturnType<typeof useSpaceCommand>;
  freshAgents: boolean;
  feedback: ReactNode;
  onClose: () => void;
  onRefresh: () => void;
  onOpenActivity: (() => void) | undefined;
  onOpenTerminal: ((terminalId: string) => void) | undefined;
  onOpenRun: ((runId: string) => void) | undefined;
  onOpenDecision: (() => void) | undefined;
  onSelectEvent: (item: TimelineEventItem) => void;
}) {
  const closeRef = useRef<HTMLButtonElement>(null);
  const inspectorRef = useRef<HTMLElement>(null);
  useEffect(() => {
    closeRef.current?.focus();
  }, [agent?.node.id, event?.envelope.event_id, parent?.node.id]);
  useEffect(() => {
    const inspector = inspectorRef.current;
    if (!inspector) return;
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.preventDefault();
      event.stopPropagation();
      onClose();
    };
    inspector.addEventListener("keydown", onEscape);
    return () => {
      inspector.removeEventListener("keydown", onEscape);
    };
  }, [onClose]);

  const agentId = agent?.node.id ?? null;
  const projectId = agent?.projectId ?? null;
  const agentReq = useMemo<GuiQueryInput | null>(
    () =>
      !demo && agentId && isValidUuid(agentId)
        ? { project_id: projectId, payload: { agent_id: agentId } }
        : null,
    [agentId, demo, projectId],
  );
  const invokeReq = useMemo<GuiQueryInput | null>(
    () =>
      agentReq ? { project_id: projectId, payload: { agent_id: agentId, page_size: 6 } } : null,
    [agentId, agentReq, projectId],
  );
  const terminalsReq = useMemo<GuiQueryInput | null>(
    () =>
      agentReq && projectId
        ? { project_id: projectId, payload: { agent_id: agentId, page_size: 50 } }
        : null,
    [agentId, agentReq, projectId],
  );
  const agentRead = useIpcRead(transport, "GetAgent", agentReq, decodeAgentDetail, attempt);
  const invocationsRead = useIpcRead(
    transport,
    "ListInvocations",
    invokeReq,
    decodeInvocations,
    attempt,
  );
  const terminalsRead = useIpcRead(
    transport,
    "DiscoverTerminals",
    terminalsReq,
    decodeTerminals,
    attempt,
  );
  const detail =
    agentRead.state === "ready" &&
    agentRead.data.agentId === agentId &&
    agentRead.data.projectId === projectId
      ? agentRead.data
      : null;
  const revision = detail?.revision ?? null;
  const sessionId = detail?.sessionId ?? null;
  const roleVersionId = detail ? detail.roleVersionId : agent?.roleVersionId;
  const policy = useRoleModelPolicy(
    detail ? rolePolicyReader : null,
    projectId,
    detail?.roleVersionId ?? null,
  );
  const policyLabel =
    rolePolicyReader && agentReq && !detail
      ? rolePolicyLabel({ kind: agentRead.state === "loading" ? "loading" : "unavailable" })
      : rolePolicyLabel(policy);
  const mutationBlocked = isOrchestrationCommandLocked(command.state);
  const terminals = terminalsRead.state === "ready" ? terminalsRead.data : [];
  const relatedEvents = agentId
    ? recentEvents.filter((item) => eventRelatesToAgent(item, agentId))
    : [];
  const selectedEventDate = event ? eventDate(event.envelope.occurred_at) : null;
  const linkedMission =
    mission &&
    agentId &&
    (mission.leaderAgentId === agentId ||
      mission.ownerAgentId === agentId ||
      terminals.some((terminal) => terminal.missionId === mission.id) ||
      relatedEvents.some(({ envelope }) => envelope.payload.mission_id === mission.id))
      ? mission
      : null;
  const eventMission =
    event &&
    mission &&
    (event.envelope.aggregate_id === mission.id || event.envelope.payload.mission_id === mission.id)
      ? mission
      : null;
  const actionMission = linkedMission ?? eventMission;
  const detailTitle = event
    ? eventLabel(event)
    : parent && agent
      ? `${parent.name} → ${agent.name}`
      : (agent?.name ?? "Sélection");
  const eventText = event ? eventDescription(event) : null;

  return (
    <aside
      ref={inspectorRef}
      className="hierarchy-inspector"
      aria-label="Détail de la sélection"
      data-testid="hierarchy-inspector"
    >
      <div className="hierarchy-inspector-header">
        <h4>{detailTitle}</h4>
        <Button ref={closeRef} className="control-button" onPress={onClose}>
          Fermer le détail
        </Button>
      </div>
      {event ? (
        <>
          {selectedEventDate ? (
            <time dateTime={event.envelope.occurred_at} title={selectedEventDate.exact}>
              {selectedEventDate.relative}
            </time>
          ) : null}
          {eventText ? <p>{eventText}</p> : null}
          {agent ? <p>Agent lié · {agent.name}</p> : null}
          {eventMission ? <p>Mission liée · {eventMission.title}</p> : null}
          <details className="space-muted">
            <summary>Détails techniques de l’événement</summary>
            <dl className="space-kv-list">
              <div>
                <dt>Type</dt>
                <dd>{event.envelope.event_type}</dd>
              </div>
              <div>
                <dt>Horodatage</dt>
                <dd>{selectedEventDate?.exact ?? "Non renseigné"}</dd>
              </div>
              <div>
                <dt>Identifiant</dt>
                <dd className="mono">{event.envelope.event_id}</dd>
              </div>
              <div>
                <dt>Agrégat</dt>
                <dd className="mono">{event.envelope.aggregate_id}</dd>
              </div>
              <div>
                <dt>Cause</dt>
                <dd className="mono">
                  {event.envelope.causation.kind} · {event.envelope.causation.id}
                </dd>
              </div>
            </dl>
          </details>
        </>
      ) : parent ? (
        <p>Rattachement organisationnel enregistré</p>
      ) : null}

      {agent ? (
        <dl className="space-kv-list">
          <div>
            <dt>Rôle</dt>
            <dd>
              {agent.node.level} · {LEVEL_ROLE[agent.node.level]}
            </dd>
          </div>
          <div>
            <dt>État d’activité</dt>
            <dd>{formatEnumLabel(agent.node.logicalState)}</dd>
          </div>
          {roleVersionId ? (
            <div>
              <dt>Rôle publié</dt>
              <dd title={roleVersionId}>
                {policy.roleName
                  ? `${policy.roleName}${policy.roleVersion !== undefined ? ` v${String(policy.roleVersion)}` : ""}`
                  : "Rôle publié"}
              </dd>
            </div>
          ) : null}
          <div>
            <dt>Politique modèle du rôle</dt>
            <dd>{policyLabel}</dd>
          </div>
          {linkedMission ? (
            <div>
              <dt>Mandat</dt>
              <dd>{linkedMission.title}</dd>
            </div>
          ) : null}
          {agent.node.model !== "non renseigné" ? (
            <div>
              <dt>Modèle</dt>
              <dd>{agent.node.model}</dd>
            </div>
          ) : null}
          {agent.node.blockedReason ? (
            <div>
              <dt>Blocage</dt>
              <dd>{agent.node.blockedReason}</dd>
            </div>
          ) : null}
        </dl>
      ) : null}

      {agent && invokeReq ? (
        <section aria-label="Exécutions liées">
          <h5>Exécutions</h5>
          <QueryStateView
            reading={invocationsRead}
            emptyCheck={(items) => items.every((item) => item.agentId !== agentId)}
            emptyLabel="Aucune exécution enregistrée pour cet agent."
            loadingLabel="Chargement des exécutions…"
            errorLabel="Exécutions indisponibles."
            onRetry={onRefresh}
          >
            {(items) => (
              <ul className="space-list">
                {items
                  .filter((item) => item.agentId === agentId)
                  .map((item) => (
                    <li key={item.id} className="space-list-row">
                      <div>
                        <strong>{formatEnumLabel(item.state)}</strong>
                        {item.waitReason ? (
                          <div className="space-muted">{formatEnumLabel(item.waitReason)}</div>
                        ) : null}
                      </div>
                      {onOpenRun && item.runId ? (
                        <Button
                          className="control-button"
                          onPress={() => {
                            if (item.runId) onOpenRun(item.runId);
                          }}
                        >
                          Ouvrir le run lié
                        </Button>
                      ) : null}
                      {item.revision !== null && projectId ? (
                        <Button
                          className="control-button"
                          isDisabled={mutationBlocked || !freshAgents}
                          onPress={() => {
                            if (mutationBlocked || !freshAgents || item.revision === null) return;
                            void command.submit("RequestInterruption", {
                              projectId,
                              aggregateId: item.id,
                              expectedRevision: item.revision,
                              payload: {
                                target_kind: "invocation",
                                reason: "Arrêt explicite opérateur",
                              },
                            });
                          }}
                        >
                          Interrompre
                        </Button>
                      ) : null}
                    </li>
                  ))}
              </ul>
            )}
          </QueryStateView>
        </section>
      ) : null}

      {terminals.length > 0 ? (
        <section aria-label="Terminaux liés">
          <h5>Terminaux liés</h5>
          <ul className="space-list">
            {terminals.map((terminal) => (
              <li key={terminal.id} className="space-list-row">
                <div>
                  <strong>{terminal.name}</strong>
                  {terminal.ownerAgentId !== agentId ? (
                    <div className="space-muted">
                      Terminal de la mission
                      {mission?.id === terminal.missionId ? ` ${mission.title}` : ""}
                    </div>
                  ) : null}
                </div>
                <span>{formatEnumLabel(terminal.state)}</span>
                {onOpenTerminal ? (
                  <Button
                    className="control-button"
                    onPress={() => {
                      onOpenTerminal(terminal.id);
                    }}
                  >
                    Ouvrir ce terminal
                  </Button>
                ) : null}
              </li>
            ))}
          </ul>
          {onOpenActivity && !onOpenTerminal ? (
            <Button className="control-button" onPress={onOpenActivity}>
              Ouvrir les terminaux
            </Button>
          ) : null}
        </section>
      ) : null}

      {!event && relatedEvents.length > 0 ? (
        <section aria-label="Activité liée">
          <h5>Activité liée</h5>
          <ul className="hierarchy-related">
            {relatedEvents.map((item) => (
              <li key={item.envelope.event_id}>
                <button
                  type="button"
                  className="control-button"
                  onClick={() => {
                    onSelectEvent(item);
                  }}
                >
                  {eventLabel(item)}
                </button>
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      {agent ? (
        <details className="space-muted">
          <summary>Détails techniques de l’agent</summary>
          <dl className="space-kv-list">
            <div>
              <dt>Identifiant</dt>
              <dd className="mono">{agent.node.id}</dd>
            </div>
            <div>
              <dt>Révision</dt>
              <dd>{revision ?? agent.revision ?? "Non renseignée"}</dd>
            </div>
            <div>
              <dt>Session</dt>
              <dd className="mono">{sessionId ?? "Non renseignée"}</dd>
            </div>
            {roleVersionId ? (
              <div>
                <dt>Version du rôle publié</dt>
                <dd className="mono">{roleVersionId}</dd>
              </div>
            ) : null}
            {agent.node.parentId ? (
              <div>
                <dt>Parent</dt>
                <dd className="mono">{agent.node.parentId}</dd>
              </div>
            ) : null}
          </dl>
        </details>
      ) : null}

      <div className="space-actions">
        {actionMission ? (
          <>
            {(["PauseMission", "ResumeMission"] as const).map((operation) => (
              <Button
                className="control-button"
                key={operation}
                isDisabled={mutationBlocked || !freshAgents}
                onPress={() => {
                  if (mutationBlocked || !freshAgents) return;
                  void command.submit(operation, {
                    projectId: actionMission.projectId,
                    aggregateId: actionMission.id,
                    expectedRevision: actionMission.revision,
                    payload: {
                      reason:
                        operation === "PauseMission"
                          ? "Pause demandée depuis le graphe"
                          : "Reprise demandée depuis le graphe",
                    },
                  });
                }}
              >
                {operation === "PauseMission"
                  ? "Mettre la mission en pause"
                  : "Reprendre la mission"}
              </Button>
            ))}
            {onOpenDecision ? (
              <Button className="control-button" onPress={onOpenDecision}>
                Examiner les décisions
              </Button>
            ) : null}
          </>
        ) : null}
      </div>
      {agentId && projectId ? (
        <AgentReassignmentForm
          transport={transport}
          projectId={projectId}
          agentId={agentId}
          revision={revision}
          attempt={attempt}
          disabled={mutationBlocked || !freshAgents}
          command={command}
          refresh={onRefresh}
        />
      ) : null}
      {agentId ? (
        <AgentGovernanceActions
          key={agentId}
          agentId={agentId}
          governance={detail?.governance ?? null}
          globalGovernance={detail?.globalGovernance ?? null}
          command={command}
          fresh={freshAgents && agentRead.state === "ready"}
        />
      ) : null}
      {feedback}
    </aside>
  );
}

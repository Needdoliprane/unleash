// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { AgentTreePanel } from "../components/AgentTreePanel";
import { HierarchyPanel } from "../components/HierarchyPanel";
import { SmartField } from "../components/SmartField";
import { decodeInvocations, decodeMissionRows, missionTitle } from "../components/hierarchyData";
import { buildAgentTree, M0_MISSION_SUMMARY } from "../data/m0Fixtures";
import { decodeAgentTreeNodes } from "../ipc/connectedProjections";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { AgentNode, GuiQueryInput, PoolStatus, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { AgentCreationForm } from "./AgentCreationForm";
import { AgentDelegationForm } from "./AgentDelegationForm";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asRecord,
  formatEnumLabel,
  readString,
  useProjectDirectory,
} from "./shared";
import { isOrchestrationCommandLocked, useOrchestrationCommand } from "./useOrchestrationCommand";
import "./orchestrationSpaces.css";

function decodeContextManifest(value: unknown) {
  const record = asRecord(value);
  return {
    id: readString(record, "manifest_id"),
    selection: readString(record, "selection", "non renseigné"),
    availability: readString(record, "availability", "non renseignée"),
    transmissionState: readString(record, "transmission_state", "non renseigné"),
  };
}

export function AgentsSpace({
  transport,
  agents: providedAgents,
  pool,
  selectedAgentId = null,
  onSelectAgent,
  onNavigateSpace,
  demoMode = false,
  daemonReady = true,
  creationRequest,
  onOpenTerminal,
  onOpenRun,
}: {
  transport: TransportAdapter;
  agents?: readonly AgentNode[];
  pool?: PoolStatus | null;
  selectedAgentId?: string | null;
  onSelectAgent?: (agent: AgentNode) => void;
  onNavigateSpace?: (spaceId: "activity") => void;
  demoMode?: boolean;
  daemonReady?: boolean;
  creationRequest?: { level: AgentNode["level"]; sequence: number } | null;
  onOpenTerminal?: (terminalId: string) => void;
  onOpenRun?: (runId: string) => void;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const headingId = useId();
  const creationPanel = useRef<HTMLElement>(null);
  const [attempt, setAttempt] = useState(0);
  const requestSeq = creationRequest?.sequence ?? null;
  const [localCreation, setLocalCreation] = useState<{
    opened: boolean;
    mode: "task" | "delegation";
    level: AgentNode["level"];
    overriddenSeq: number | null;
  }>(() => ({
    opened: Boolean(creationRequest),
    mode: creationRequest ? "delegation" : "task",
    level: creationRequest?.level ?? "N",
    overriddenSeq: requestSeq,
  }));
  const usesIncomingRequest =
    creationRequest !== undefined &&
    creationRequest !== null &&
    localCreation.overriddenSeq !== creationRequest.sequence;
  const creationOpened = usesIncomingRequest ? true : localCreation.opened;
  const creationMode = usesIncomingRequest ? "delegation" : localCreation.mode;
  const creationLevel = usesIncomingRequest ? creationRequest.level : localCreation.level;
  useEffect(() => {
    if (creationOpened)
      creationPanel.current?.querySelector<HTMLElement>("input, select, textarea, button")?.focus();
  }, [creationOpened, creationLevel, requestSeq]);
  const [showDirectory, setShowDirectory] = useState(false);
  const [inspectionOpen, setInspectionOpen] = useState(false);
  const [selectedMissionId, setSelectedMissionId] = useState("");
  const [selectedInvocationId, setSelectedInvocationId] = useState("");
  const [localSelectedId, setLocalSelectedId] = useState<string | null>(null);
  const demoAgents = useMemo(
    () => (demoMode ? (providedAgents ?? buildAgentTree(30)) : undefined),
    [demoMode, providedAgents],
  );
  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const projectId = projectsDir.selectedProjectId;
  const scopedRequest = useMemo<GuiQueryInput | null>(
    () => (daemonReady && projectId ? { project_id: projectId, payload: {} } : null),
    [daemonReady, projectId],
  );
  const directoryRequest = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && showDirectory && !demoMode && !providedAgents
        ? { project_id: projectId, payload: {} }
        : null,
    [daemonReady, demoMode, projectId, providedAgents, showDirectory],
  );

  const missionsRead = useIpcRead(
    transport,
    "ListMissions",
    scopedRequest,
    decodeMissionRows,
    attempt,
  );
  const agentsRead = useIpcRead(
    transport,
    "ListAgents",
    directoryRequest,
    decodeAgentTreeNodes,
    attempt,
  );
  const invocationsRead = useIpcRead(
    transport,
    "ListInvocations",
    inspectionOpen ? scopedRequest : null,
    decodeInvocations,
    attempt,
  );
  const missions = useMemo(
    () =>
      missionsRead.state === "ready"
        ? missionsRead.data.map((mission, index) => ({
            ...mission,
            title: missionTitle(mission, index, projectsDir.selectedProject?.name),
          }))
        : [],
    [missionsRead, projectsDir.selectedProject?.name],
  );
  const mission = useMemo(
    () =>
      missions.find((item) => item.id === selectedMissionId) ??
      missions.find((item) => item.state === "active") ??
      missions.find(
        (item) =>
          item.state !== "succeeded" && item.state !== "failed" && item.state !== "cancelled",
      ) ??
      missions[0] ??
      null,
    [missions, selectedMissionId],
  );
  const invocations = invocationsRead.state === "ready" ? invocationsRead.data : [];
  const invocation =
    invocations.find((item) => item.id === selectedInvocationId) ??
    (invocations.length === 1 ? invocations[0] : null);
  const invocationId = invocation?.id ?? null;
  const contextRequest = useMemo<GuiQueryInput | null>(
    () =>
      inspectionOpen && daemonReady && projectId && invocationId
        ? { project_id: projectId, payload: { invocation_id: invocationId } }
        : null,
    [daemonReady, inspectionOpen, invocationId, projectId],
  );
  const contextRead = useIpcRead(
    transport,
    "GetContextManifest",
    contextRequest,
    decodeContextManifest,
    attempt,
  );

  const agents =
    providedAgents ?? demoAgents ?? (agentsRead.state === "ready" ? agentsRead.data : []);
  const effectivePool = pool !== undefined ? pool : demoMode ? M0_MISSION_SUMMARY.pool : null;
  const effectiveSelectedId = localSelectedId ?? selectedAgentId ?? agents[0]?.id ?? null;
  const refresh = useCallback(() => {
    setAttempt((previous) => previous + 1);
  }, []);
  const command = useOrchestrationCommand(transport, refresh);
  const commandLocked = isOrchestrationCommandLocked(command.state);
  const commandFeedback =
    command.state.kind === "refused" ? (
      <div className="space-error-box" role="alert" data-testid="agents-command-feedback">
        <div>
          <strong>L’action a été refusée par le service.</strong>
          <p>Vérifiez les paramètres choisis et le périmètre de la mission avant de réessayer.</p>
          <details className="space-muted">
            <summary>Détails du refus</summary>
            <p>{command.state.message}</p>
            <p>
              {command.state.code} · {command.state.operation}
            </p>
          </details>
        </div>
      </div>
    ) : (
      <CommandFeedbackBox
        state={command.state}
        testId="agents-command-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
    );

  return (
    <section className="space-stack orchestration-space" aria-labelledby={headingId}>
      <section className="panel-card space-panel space-stack">
        <div className="panel-header orchestration-header">
          <h2 id={headingId} className="panel-title">
            Agents
          </h2>
          <Button
            className="control-button control-button-primary"
            isDisabled={readOnlySession}
            aria-expanded={creationOpened}
            onPress={() => {
              if (readOnlySession) return;
              setLocalCreation({
                opened: !creationOpened,
                mode: creationMode,
                level: creationLevel,
                overriddenSeq: requestSeq,
              });
            }}
          >
            {creationOpened ? "Fermer la création" : "Ajouter un agent"}
          </Button>
        </div>

        {creationOpened ? (
          <section
            ref={creationPanel}
            className="orchestration-section"
            aria-label="Mission de l’agent"
          >
            {missions.length > 1 ? (
              <SmartField
                label="Mission"
                value={mission?.id ?? ""}
                options={missions.map((item) => ({
                  value: item.id,
                  label: item.title,
                  description: formatEnumLabel(item.state),
                  keywords: [item.id],
                }))}
                onValueChange={setSelectedMissionId}
              />
            ) : mission ? (
              <p className="space-muted">{mission.title}</p>
            ) : (
              <p className="space-muted">Préparez une mission pour y rattacher un agent.</p>
            )}
            <div className="space-actions">
              <Button
                className="control-button"
                aria-pressed={creationMode === "task"}
                onPress={() => {
                  setLocalCreation({
                    opened: true,
                    mode: "task",
                    level: creationLevel,
                    overriddenSeq: requestSeq,
                  });
                }}
              >
                Depuis une tâche
              </Button>
              <Button
                className="control-button"
                aria-pressed={creationMode === "delegation"}
                onPress={() => {
                  setLocalCreation({
                    opened: true,
                    mode: "delegation",
                    level: creationLevel,
                    overriddenSeq: requestSeq,
                  });
                }}
              >
                Déléguer un mandat
              </Button>
            </div>
            {creationMode === "delegation" && projectId ? (
              <AgentDelegationForm
                key={`${mission?.id ?? projectId}-${creationLevel}`}
                transport={transport}
                projectId={projectId}
                mission={mission}
                command={command}
                attempt={attempt}
                initialLevel={creationLevel}
              />
            ) : (
              <AgentCreationForm
                key={mission?.id ?? projectId ?? "none"}
                transport={transport}
                projectId={projectId}
                mission={mission}
                command={command}
                attempt={attempt}
              />
            )}
            {commandFeedback}
          </section>
        ) : null}

        <HierarchyPanel
          transport={transport}
          projectId={projectId}
          enabled={daemonReady}
          attempt={attempt}
          mission={mission}
          onRefresh={refresh}
          selectedAgentId={selectedAgentId}
          {...(onOpenTerminal ? { onOpenTerminal } : {})}
          {...(onOpenRun ? { onOpenRun } : {})}
          onCreateAgent={(level = "N") => {
            setLocalCreation({
              opened: true,
              mode: "delegation",
              level,
              overriddenSeq: requestSeq,
            });
          }}
          {...(demoAgents ? { demoAgents } : {})}
          {...(onNavigateSpace
            ? {
                onOpenActivity: () => {
                  onNavigateSpace("activity");
                },
              }
            : {})}
        />

        <details
          className="orchestration-disclosure"
          onToggle={(event) => {
            setInspectionOpen(event.currentTarget.open);
          }}
        >
          <summary>Exécutions et commandes d’agent</summary>
          {inspectionOpen ? (
            <div className="space-stack space-mt-2">
              <section className="space-subcard" aria-label="File des invocations">
                <h3>File des invocations</h3>
                {projectId ? (
                  <QueryStateView
                    reading={invocationsRead}
                    emptyCheck={(items) => items.length === 0}
                    emptyLabel="Aucune exécution enregistrée."
                    onRetry={refresh}
                  >
                    {(items) => (
                      <SmartField
                        label="Exécution"
                        value={invocation?.id ?? ""}
                        options={items.map((item, index) => ({
                          value: item.id,
                          label: `Exécution ${String(index + 1)}`,
                          description: formatEnumLabel(item.state),
                          keywords: [item.id, item.agentId],
                        }))}
                        onValueChange={setSelectedInvocationId}
                      />
                    )}
                  </QueryStateView>
                ) : (
                  <p className="space-empty-note">Choisissez un projet pour voir ses exécutions.</p>
                )}
                {invocation ? (
                  <details className="space-muted space-mt-2">
                    <summary>Détails techniques · session et contexte</summary>
                    <dl className="space-kv-list">
                      <div>
                        <dt>Exécution</dt>
                        <dd className="mono">{invocation.id}</dd>
                      </div>
                      <div>
                        <dt>Agent</dt>
                        <dd className="mono">{invocation.agentId}</dd>
                      </div>
                      <div>
                        <dt>Session</dt>
                        <dd className="mono">{invocation.sessionId ?? "Non renseignée"}</dd>
                      </div>
                      <div>
                        <dt>Tentative</dt>
                        <dd>{invocation.attempt ?? "Non renseignée"}</dd>
                      </div>
                      <div>
                        <dt>Révision</dt>
                        <dd>{invocation.revision ?? "Non renseignée"}</dd>
                      </div>
                    </dl>
                    <QueryStateView
                      reading={contextRead}
                      emptyCheck={(data) => !data.id}
                      emptyLabel="Aucun manifeste de contexte."
                      errorLabel="Contexte indisponible pour cette exécution."
                      onRetry={refresh}
                    >
                      {(context) => (
                        <dl className="space-kv-list">
                          <div>
                            <dt>Manifeste</dt>
                            <dd className="mono">{context.id}</dd>
                          </div>
                          <div>
                            <dt>Sélection</dt>
                            <dd>{context.selection}</dd>
                          </div>
                          <div>
                            <dt>Disponibilité</dt>
                            <dd>{context.availability}</dd>
                          </div>
                          <div>
                            <dt>Transmission</dt>
                            <dd>{context.transmissionState}</dd>
                          </div>
                        </dl>
                      )}
                    </QueryStateView>
                  </details>
                ) : null}
              </section>

              <div className="space-actions">
                {(["PauseMission", "ResumeMission"] as const).map((operation) => (
                  <Button
                    key={operation}
                    className="control-button"
                    isDisabled={readOnlySession || !projectId || !mission || commandLocked}
                    onPress={() => {
                      if (readOnlySession || !projectId || !mission || commandLocked) return;
                      void command.submit(operation, {
                        projectId,
                        aggregateId: mission.id,
                        expectedRevision: mission.revision,
                        payload: {
                          reason:
                            operation === "PauseMission"
                              ? "Pause demandée depuis Agents"
                              : "Reprise demandée depuis Agents",
                        },
                      });
                    }}
                  >
                    {operation === "PauseMission" ? "Pause mission" : "Reprise mission"}
                  </Button>
                ))}
                <Button
                  className="control-button"
                  isDisabled={
                    readOnlySession || !projectId || invocation?.revision == null || commandLocked
                  }
                  onPress={() => {
                    if (
                      readOnlySession ||
                      !projectId ||
                      invocation?.revision == null ||
                      commandLocked
                    )
                      return;
                    void command.submit("RequestInterruption", {
                      projectId,
                      aggregateId: invocation.id,
                      expectedRevision: invocation.revision,
                      payload: { target_kind: "invocation", reason: "Arrêt explicite opérateur" },
                    });
                  }}
                >
                  Interrompre invocation
                </Button>
              </div>
            </div>
          ) : null}
        </details>

        {!creationOpened ? commandFeedback : null}
        <ParityOperationDrawer
          spaceId="agents"
          transport={transport}
          projectId={projectId}
          defaultAggregateId={mission?.id ?? null}
        />
      </section>

      <details
        className="orchestration-disclosure"
        onToggle={(event) => {
          setShowDirectory(event.currentTarget.open);
        }}
      >
        <summary>Liste et détails techniques des agents</summary>
        {showDirectory ? (
          <AgentTreePanel
            agents={agents}
            pool={effectivePool}
            loading={!providedAgents && !demoMode && daemonReady && agentsRead.state === "loading"}
            errorMessage={
              !providedAgents && !demoMode && agentsRead.state === "error"
                ? "Agents indisponibles"
                : null
            }
            selectedAgentId={effectiveSelectedId}
            onSelectAgent={(agent) => {
              setLocalSelectedId(agent.id);
              onSelectAgent?.(agent);
            }}
          />
        ) : null}
      </details>
    </section>
  );
}

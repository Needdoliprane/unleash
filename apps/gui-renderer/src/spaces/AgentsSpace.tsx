// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { AgentTreePanel } from "../components/AgentTreePanel";
import { buildAgentTree, M0_MISSION_SUMMARY } from "../data/m0Fixtures";
import { decodeAgentTreeNodes } from "../ipc/connectedProjections";
import type { AgentNode, GuiQueryInput, PoolStatus, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asRecord,
  decodeRecordList,
  isValidUuid,
  readNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

type InvocationRow = {
  readonly id: string;
  readonly agentId: string;
  readonly state: string;
  readonly attempt: number;
  readonly revision: number;
};

type BackendMissionRow = {
  readonly id: string;
  readonly title: string;
  readonly revision: number;
};

type BackendAgentRow = {
  readonly id: string;
  readonly revision: number;
};

type ContextManifestSummary = {
  readonly manifestId: string;
  readonly selection: string;
  readonly availability: string;
  readonly transmissionState: string;
};

function decodeInvocations(value: unknown): InvocationRow[] {
  return decodeRecordList(value, ["invocations", "items"]).flatMap((rec) => {
    const id = readOptionalString(rec, "invocation_id");
    if (!id) {
      return [];
    }
    return [
      {
        id,
        agentId: readString(rec, "agent_id", "agent"),
        state: readString(rec, "state", "queued"),
        attempt: readNumber(rec, "attempt", 1),
        revision: readNumber(rec, "revision", 1),
      },
    ];
  });
}

function decodeContextManifest(value: unknown): ContextManifestSummary {
  const rec = asRecord(value);
  return {
    manifestId: readString(rec, "manifest_id", "—"),
    selection: readString(rec, "selection", "non renseigné"),
    availability: readString(rec, "availability", "non renseigné"),
    transmissionState: readString(rec, "transmission_state", "non renseigné"),
  };
}

function decodeBackendAgents(value: unknown): BackendAgentRow[] {
  return decodeRecordList(value, ["agents", "items"]).flatMap((rec) => {
    const id = readOptionalString(rec, "agent_id") ?? readOptionalString(rec, "id");
    if (!id) {
      return [];
    }
    return [{ id, revision: readNumber(rec, "revision", 1) }];
  });
}

function decodeBackendMissions(value: unknown): BackendMissionRow[] {
  return decodeRecordList(value, ["missions", "items"]).flatMap((rec) => {
    const id = readOptionalString(rec, "mission_id");
    if (!id) {
      return [];
    }
    return [
      {
        id,
        title: readString(rec, "title", id),
        revision: readNumber(rec, "revision", 1),
      },
    ];
  });
}

export function AgentsSpace({
  transport,
  agents: providedAgents,
  pool,
  selectedAgentId = null,
  onSelectAgent,
  demoMode = false,
  daemonReady = true,
}: {
  transport: TransportAdapter;
  agents?: readonly AgentNode[];
  pool?: PoolStatus | null;
  selectedAgentId?: string | null;
  onSelectAgent?: (agent: AgentNode) => void;
  demoMode?: boolean;
  daemonReady?: boolean;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const demoAgents = useMemo(() => (demoMode ? buildAgentTree(12) : []), [demoMode]);
  const [localSelectedId, setLocalSelectedId] = useState<string | null>(() => selectedAgentId);
  const [taskId, setTaskId] = useState("");
  const [taskRevision, setTaskRevision] = useState(1);

  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const activeProject = projectsDir.selectedProjectId;
  const scopedReq = useMemo<GuiQueryInput | null>(
    () => (daemonReady && activeProject ? { project_id: activeProject, payload: {} } : null),
    [activeProject, daemonReady],
  );
  const agentsReq = useMemo<GuiQueryInput | null>(
    () => (daemonReady && !demoMode ? { project_id: activeProject, payload: {} } : null),
    [activeProject, daemonReady, demoMode],
  );

  const missionsRead = useIpcRead(
    transport,
    "ListMissions",
    scopedReq,
    decodeBackendMissions,
    attempt,
  );
  const agentsBackendRead = useIpcRead(
    transport,
    "ListAgents",
    agentsReq ?? scopedReq,
    decodeBackendAgents,
    attempt,
  );
  const agentsTreeRead = useIpcRead(
    transport,
    "ListAgents",
    providedAgents || demoMode ? null : agentsReq,
    decodeAgentTreeNodes,
    attempt,
  );
  const invocationsRead = useIpcRead(
    transport,
    "ListInvocations",
    scopedReq,
    decodeInvocations,
    attempt,
  );
  const contextRead = useIpcRead(
    transport,
    "GetContextManifest",
    scopedReq,
    decodeContextManifest,
    attempt,
  );

  const effectiveAgents =
    providedAgents ??
    (demoMode ? demoAgents : agentsTreeRead.state === "ready" ? agentsTreeRead.data : []);
  const effectivePool = pool !== undefined ? pool : demoMode ? M0_MISSION_SUMMARY.pool : null;
  const effectiveSelectedId = selectedAgentId ?? localSelectedId ?? effectiveAgents[0]?.id ?? null;

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, () => {
    refresh();
  });

  const activeMission =
    missionsRead.state === "ready" && missionsRead.data[0] ? missionsRead.data[0] : null;
  const firstInvocation =
    invocationsRead.state === "ready" && invocationsRead.data[0] ? invocationsRead.data[0] : null;
  const firstBackendAgent =
    agentsBackendRead.state === "ready" && agentsBackendRead.data[0]
      ? agentsBackendRead.data[0]
      : null;

  const canCreateAgent = Boolean(activeProject && activeMission && isValidUuid(taskId));

  return (
    <section className="space-stack" aria-labelledby={headingId}>
      <section className="panel-card space-panel">
        <div className="panel-header">
          <div>
            <h2 id={headingId} className="panel-title">
              Agents, Sessions, Invocations &amp; Contexte
            </h2>
            <p className="space-subtitle">
              Séparation stricte entre agent logique, session durable, invocation en file, tentative
              et état de transmission du contexte (rôle dérivé côté daemon depuis la tâche).
            </p>
          </div>
          <div className="header-meta">
            {agentsBackendRead.state === "ready" ? (
              <span className="badge badge-success">
                Catalogue backend : {agentsBackendRead.data.length} agents
              </span>
            ) : null}
            <Button className="control-button" onPress={refresh}>
              Actualiser invocations
            </Button>
          </div>
        </div>

        <div className="space-grid">
          <section className="space-subcard" aria-label="File des invocations et tentatives">
            <h3>File des invocations &amp; tentatives</h3>
            {!activeProject ? (
              <p className="space-empty-note">Aucun projet actif dans le catalogue.</p>
            ) : (
              <QueryStateView
                reading={invocationsRead}
                emptyCheck={(items) => items.length === 0}
                emptyLabel="Aucune invocation active (un agent logique dormant n'occupe aucun slot)."
                onRetry={refresh}
              >
                {(invocations) => (
                  <ul className="space-list">
                    {invocations.map((inv) => (
                      <li key={inv.id} className="space-list-row">
                        <div>
                          <strong className="mono">{inv.agentId}</strong>
                          <div className="mono space-muted">
                            tentative #{String(inv.attempt)} · rev={String(inv.revision)} · {inv.id}
                          </div>
                        </div>
                        <span className="badge">{inv.state}</span>
                      </li>
                    ))}
                  </ul>
                )}
              </QueryStateView>
            )}
          </section>

          <section className="space-subcard" aria-label="Lignée et contexte transmis">
            <h3>Lignée &amp; Contexte transmis</h3>
            {!activeProject ? (
              <p className="space-empty-note">Aucun projet sélectionné.</p>
            ) : (
              <QueryStateView
                reading={contextRead}
                emptyCheck={() => false}
                emptyLabel="Aucun manifeste de contexte."
                onRetry={refresh}
              >
                {(ctx) => (
                  <dl className="space-kv-list">
                    <div>
                      <dt>Manifeste</dt>
                      <dd className="mono">{ctx.manifestId}</dd>
                    </div>
                    <div>
                      <dt>Sélection</dt>
                      <dd className="badge">{ctx.selection}</dd>
                    </div>
                    <div>
                      <dt>Disponibilité (rétention)</dt>
                      <dd className="badge badge-success">{ctx.availability}</dd>
                    </div>
                    <div>
                      <dt>Transmission ModelCallRecord</dt>
                      <dd className="badge">{ctx.transmissionState}</dd>
                    </div>
                  </dl>
                )}
              </QueryStateView>
            )}
          </section>
        </div>

        <div className="space-inline-form">
          <label className="space-field">
            <span>Identifiant de tâche (task_id)</span>
            <input
              className="control-input mono"
              value={taskId}
              placeholder="UUID tâche prête de la mission…"
              onChange={(e) => {
                setTaskId(e.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Révision de tâche</span>
            <input
              type="number"
              min={1}
              className="control-input mono"
              value={taskRevision}
              onChange={(e) => {
                setTaskRevision(Math.max(1, Number(e.currentTarget.value) || 1));
              }}
            />
          </label>
          <Button
            className="control-button control-button-primary"
            isDisabled={!canCreateAgent}
            onPress={() => {
              if (!activeProject || !activeMission || !isValidUuid(taskId)) {
                return;
              }
              void cmd.submit("CreateAgent", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  mission_id: activeMission.id,
                  mission_revision: activeMission.revision,
                  task_id: taskId.trim(),
                  task_revision: taskRevision,
                },
              });
            }}
          >
            Créer agent
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProject || !activeMission}
            onPress={() => {
              if (!activeProject || !activeMission) {
                return;
              }
              void cmd.submit("PauseMission", {
                projectId: activeProject,
                aggregateId: activeMission.id,
                expectedRevision: activeMission.revision,
                payload: { reason: "Pause demandée depuis Agents" },
              });
            }}
          >
            Pause mission
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProject || !activeMission}
            onPress={() => {
              if (!activeProject || !activeMission) {
                return;
              }
              void cmd.submit("ResumeMission", {
                projectId: activeProject,
                aggregateId: activeMission.id,
                expectedRevision: activeMission.revision,
                payload: { reason: "Reprise demandée depuis Agents" },
              });
            }}
          >
            Reprise mission
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProject || !firstInvocation}
            onPress={() => {
              if (!activeProject || !firstInvocation) {
                return;
              }
              void cmd.submit("RequestInterruption", {
                projectId: activeProject,
                aggregateId: firstInvocation.id,
                expectedRevision: firstInvocation.revision,
                payload: { target_kind: "invocation", reason: "Arrêt explicite opérateur" },
              });
            }}
          >
            Interrompre invocation
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProject || !firstBackendAgent}
            onPress={() => {
              if (!activeProject || !firstBackendAgent) {
                return;
              }
              void cmd.submit("RequestAgentReassignment", {
                projectId: activeProject,
                aggregateId: firstBackendAgent.id,
                expectedRevision: firstBackendAgent.revision,
                payload: { drain_policy: "safe_point", reason: "Réaffectation contrôlée" },
              });
            }}
          >
            Réaffecter au point sûr
          </Button>
        </div>

        <CommandFeedbackBox
          state={cmd.state}
          testId="agents-command-feedback"
          onRetryPreserved={() => {
            void cmd.retryPreserved();
          }}
          onInspectReceipt={() => {
            void cmd.inspectReceipt();
          }}
        />

        <ParityOperationDrawer
          spaceId="agents"
          transport={transport}
          projectId={activeProject}
          defaultAggregateId={activeMission?.id ?? null}
        />
      </section>

      <AgentTreePanel
        agents={effectiveAgents}
        pool={effectivePool}
        loading={!providedAgents && !demoMode && daemonReady && agentsTreeRead.state === "loading"}
        errorMessage={
          !providedAgents && !demoMode && agentsTreeRead.state === "error"
            ? `Agents indisponibles${agentsTreeRead.code ? ` (${agentsTreeRead.code})` : ""}`
            : null
        }
        selectedAgentId={effectiveSelectedId}
        onSelectAgent={(agent) => {
          setLocalSelectedId(agent.id);
          onSelectAgent?.(agent);
        }}
      />
    </section>
  );
}

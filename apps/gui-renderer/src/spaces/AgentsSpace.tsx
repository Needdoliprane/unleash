// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { AgentTreePanel } from "../components/AgentTreePanel";
import { buildAgentTree, M0_MISSION_SUMMARY } from "../data/m0Fixtures";
import type { AgentNode, GuiQueryInput, PoolStatus, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  asRecord,
  decodeRecordList,
  readNumber,
  readString,
  useSpaceCommand,
} from "./shared";

type InvocationRow = {
  readonly id: string;
  readonly agentId: string;
  readonly state: string;
  readonly attempt: number;
};

type ContextManifestSummary = {
  readonly manifestId: string;
  readonly selection: string;
  readonly availability: string;
  readonly transmissionState: string;
};

function decodeInvocations(value: unknown): InvocationRow[] {
  return decodeRecordList(value, ["invocations", "items"]).map((rec, idx) => ({
    id: readString(rec, "invocation_id", `inv-${String(idx)}`),
    agentId: readString(rec, "agent_id", "agent"),
    state: readString(rec, "state", "queued"),
    attempt: readNumber(rec, "attempt", 1),
  }));
}

function decodeContextManifest(value: unknown): ContextManifestSummary {
  const rec = asRecord(value);
  return {
    manifestId: readString(rec, "manifest_id", "ctx-manifest"),
    selection: readString(rec, "selection", "included"),
    availability: readString(rec, "availability", "retained"),
    transmissionState: readString(rec, "transmission_state", "prepared"),
  };
}

function decodeAgentCount(value: unknown): number {
  return decodeRecordList(value, ["agents", "items"]).length;
}

export function AgentsSpace({
  transport,
  agents: providedAgents,
  pool = M0_MISSION_SUMMARY.pool,
  selectedAgentId = null,
  onSelectAgent,
}: {
  transport: TransportAdapter;
  agents?: readonly AgentNode[];
  pool?: PoolStatus;
  selectedAgentId?: string | null;
  onSelectAgent?: (agent: AgentNode) => void;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [localAgents] = useState(() => providedAgents ?? buildAgentTree(12));
  const [localSelectedId, setLocalSelectedId] = useState<string | null>(
    () => selectedAgentId ?? localAgents[0]?.id ?? null,
  );
  const [newAgentRole, setNewAgentRole] = useState("verifier");

  const effectiveAgents = providedAgents ?? localAgents;
  const effectiveSelectedId = selectedAgentId ?? localSelectedId;

  const emptyReq = useMemo<GuiQueryInput>(
    () => ({ project_id: DEFAULT_PROJECT_UUID, payload: {} }),
    [],
  );
  const agentsBackendRead = useIpcRead(
    transport,
    "ListAgents",
    emptyReq,
    decodeAgentCount,
    attempt,
  );
  const invocationsRead = useIpcRead(
    transport,
    "ListInvocations",
    emptyReq,
    decodeInvocations,
    attempt,
  );
  const contextRead = useIpcRead(
    transport,
    "GetContextManifest",
    emptyReq,
    decodeContextManifest,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

  const firstInvocation =
    invocationsRead.state === "ready" && invocationsRead.data[0] ? invocationsRead.data[0] : null;

  return (
    <div className="space-stack" aria-labelledby={headingId}>
      <section className="panel-card space-panel">
        <div className="panel-header">
          <div>
            <h2 id={headingId} className="panel-title">
              Agents, Sessions, Invocations &amp; Contexte
            </h2>
            <p className="space-subtitle">
              Séparation stricte entre agent logique, session durable, invocation en file, tentative
              et état de transmission du contexte.
            </p>
          </div>
          <div className="header-meta">
            {agentsBackendRead.state === "ready" ? (
              <span className="badge badge-success">
                Catalogue backend : {agentsBackendRead.data} agents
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
                          tentative #{String(inv.attempt)} · {inv.id}
                        </div>
                      </div>
                      <span className="badge">{inv.state}</span>
                    </li>
                  ))}
                </ul>
              )}
            </QueryStateView>
          </section>

          <section className="space-subcard" aria-label="Lignée et contexte transmis">
            <h3>Lignée &amp; Contexte transmis</h3>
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
          </section>
        </div>

        <div className="space-inline-form" style={{ marginTop: "12px" }}>
          <label className="space-field">
            <span>Rôle du nouvel agent</span>
            <input
              className="control-input mono"
              value={newAgentRole}
              onChange={(e) => {
                setNewAgentRole(e.currentTarget.value);
              }}
            />
          </label>
          <Button
            className="control-button control-button-primary"
            onPress={() => {
              void cmd.submit("CreateAgent", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: { role: newAgentRole },
              });
            }}
          >
            Créer agent
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("PauseMission", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: DEFAULT_AGGREGATE_UUID,
                expectedRevision: 1,
                payload: { reason: "Pause demandée depuis Agents" },
              });
            }}
          >
            Pause mission
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("ResumeMission", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: DEFAULT_AGGREGATE_UUID,
                expectedRevision: 1,
                payload: { reason: "Reprise demandée depuis Agents" },
              });
            }}
          >
            Reprise mission
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("RequestInterruption", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: firstInvocation?.id ?? DEFAULT_AGGREGATE_UUID,
                expectedRevision: 1,
                payload: { target_kind: "invocation", reason: "Arrêt explicite opérateur" },
              });
            }}
          >
            Interrompre invocation
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("RequestAgentReassignment", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: DEFAULT_AGGREGATE_UUID,
                expectedRevision: 1,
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
          projectId={DEFAULT_PROJECT_UUID}
        />
      </section>

      <AgentTreePanel
        agents={effectiveAgents}
        pool={pool}
        selectedAgentId={effectiveSelectedId}
        onSelectAgent={(agent) => {
          setLocalSelectedId(agent.id);
          onSelectAgent?.(agent);
        }}
      />
    </div>
  );
}

// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import {
  HIERARCHY_LEVELS,
  LEVEL_ROLE,
  decodeHierarchyAgentPage,
  type MissionRow,
} from "../components/hierarchyData";
import type { AgentNode, GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  asRecord,
  decodeRecordList,
  readOptionalString,
  readOptionalNumber,
  type useSpaceCommand,
} from "./shared";
import { isOrchestrationCommandLocked } from "./useOrchestrationCommand";

function decodeRoles(value: unknown) {
  return decodeRecordList(value, ["items"]).flatMap((row) => {
    const id = readOptionalString(row, "version_id");
    const name = readOptionalString(row, "id");
    return row.status === "published" && id && name
      ? [{ value: id, label: name, description: `Version ${String(row.version)}`, keywords: [id] }]
      : [];
  });
}
function decodeReferences(value: unknown) {
  const events = decodeRecordList(value, ["items"]);
  const scopes = new Map<string, { value: string; label: string; revision: number | null }>();
  let observedOwner: string | null = null;
  for (const event of events) {
    const payload = asRecord(event.payload);
    observedOwner ??= readOptionalString(payload, "owner_agent_id");
    const scope = readOptionalString(payload, "scope_ref");
    if (scope)
      scopes.set(scope, {
        value: scope,
        label: "Périmètre de la mission",
        revision: readOptionalNumber(payload, "scope_revision"),
      });
  }
  return { scopes: [...scopes.values()], observedOwner };
}

export function AgentDelegationForm({
  transport,
  projectId,
  mission,
  command,
  attempt,
  initialLevel,
}: {
  transport: TransportAdapter;
  projectId: string;
  mission: MissionRow | null;
  command: ReturnType<typeof useSpaceCommand>;
  attempt: number;
  initialLevel: AgentNode["level"];
}) {
  const [level, setLevel] = useState(initialLevel);
  const [bootstrap, setBootstrap] = useState(initialLevel === "N+2");
  const [parent, setParent] = useState("");
  const [owner, setOwner] = useState("");
  const [role, setRole] = useState("");
  const [objective, setObjective] = useState("");
  const [scope, setScope] = useState("");
  const global = useMemo<GuiQueryInput>(
    () => ({ project_id: null, payload: { page_size: 100 } }),
    [],
  );
  const roleRequest = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: { query: "", status: "published", page_size: 100 } }),
    [projectId],
  );
  const missionId = mission?.id ?? null;
  const eventRequest = useMemo<GuiQueryInput | null>(
    () =>
      missionId
        ? { project_id: projectId, payload: { aggregate_id: missionId, page_size: 100 } }
        : null,
    [projectId, missionId],
  );
  const agentsRead = useIpcRead(transport, "ListAgents", global, decodeHierarchyAgentPage, attempt);
  const rolesRead = useIpcRead(transport, "SearchRoles", roleRequest, decodeRoles, attempt);
  const referencesRead = useIpcRead(
    transport,
    "SearchEvents",
    eventRequest,
    decodeReferences,
    attempt,
  );
  const agents = useMemo(
    () => (agentsRead.state === "ready" ? agentsRead.data.items : []),
    [agentsRead],
  );
  const agentOptions = agents.map(({ node, name }) => ({
    value: node.id,
    label: name,
    description: `${node.level} · ${LEVEL_ROLE[node.level]}`,
    keywords: [node.id],
  }));
  const roles = rolesRead.state === "ready" ? rolesRead.data : [];
  const references = referencesRead.state === "ready" ? referencesRead.data : null;
  const effectiveScope = scope || references?.scopes[0]?.value || "";
  const scopeRevision = references?.scopes.find((item) => item.value === effectiveScope)?.revision;
  const inferredOwner = useMemo(() => {
    if (!parent) return "";
    const byId = new Map(agents.map((item) => [item.node.id, item]));
    let cursor = byId.get(parent);
    for (let hop = 0; cursor && hop < 16; hop += 1) {
      if (cursor.node.level === "N+2") return cursor.node.id;
      cursor = cursor.node.parentId ? byId.get(cursor.node.parentId) : undefined;
    }
    return (
      agents.find((item) => item.projectId === projectId && item.node.level === "N+2")?.node.id ??
      agents.find((item) => item.node.level === "N+2")?.node.id ??
      parent
    );
  }, [agents, parent, projectId]);
  const effectiveOwner =
    owner ||
    mission?.ownerAgentId ||
    mission?.leaderAgentId ||
    references?.observedOwner ||
    inferredOwner;
  const complete = Boolean(
    role &&
    objective.trim() &&
    (bootstrap || (mission && parent && effectiveOwner && effectiveScope)),
  );
  const locked = isOrchestrationCommandLocked(command.state);

  return (
    <form
      className="space-subcard space-form-stack"
      aria-label="Déléguer une mission à un agent"
      onSubmit={(event) => {
        event.preventDefault();
        if (!complete || locked) return;
        void command.submit("CreateAgent", {
          projectId,
          aggregateId: newUuid(),
          expectedRevision: 0,
          payload: bootstrap
            ? {
                mode: "bootstrap_project_leader",
                level: "N+2",
                role_binding_ref: role,
                objective: objective.trim(),
              }
            : {
                mode: "operator_delegation",
                level,
                organization_parent_id: parent,
                owner_agent_id: effectiveOwner,
                mission_id: mission?.id,
                mission_revision: mission?.revision,
                role_binding_ref: role,
                objective: objective.trim(),
                scope_ref: effectiveScope,
                ...(scopeRevision !== undefined && scopeRevision !== null
                  ? { scope_revision: scopeRevision }
                  : {}),
              },
        });
      }}
    >
      <h3>{bootstrap ? "Organiser ce projet" : "Donner un mandat"}</h3>
      <div className="space-form-grid">
        <label className="space-field">
          <span>Niveau de responsabilité</span>
          <select
            className="control-select"
            value={level}
            onChange={(event) => {
              setLevel(event.currentTarget.value as AgentNode["level"]);
              setBootstrap(event.currentTarget.value === "N+2");
            }}
          >
            {HIERARCHY_LEVELS.map((item) => (
              <option key={item} value={item}>
                {item} · {LEVEL_ROLE[item]}
              </option>
            ))}
          </select>
        </label>
        {!bootstrap ? (
          <SmartField
            label="Agent de rattachement"
            value={parent}
            options={agentOptions}
            onValueChange={setParent}
            emptyMessage="Aucun agent disponible dans les périmètres autorisés."
          />
        ) : null}
        {!bootstrap ? (
          <SmartField
            label="Responsable du mandat"
            value={effectiveOwner}
            options={agentOptions}
            onValueChange={setOwner}
          />
        ) : null}
        <SmartField
          label="Rôle publié"
          value={role}
          options={roles}
          onValueChange={setRole}
          emptyMessage="Publiez un rôle dans l’Atelier Compétences."
        />
      </div>
      {level === "N+2" ? (
        <label className="space-field">
          <span>
            <input
              type="checkbox"
              checked={bootstrap}
              onChange={(event) => {
                setBootstrap(event.currentTarget.checked);
              }}
            />{" "}
            Créer le responsable du projet
          </span>
        </label>
      ) : null}
      <label className="space-field">
        <span>Résultat attendu</span>
        <textarea
          className="control-input"
          value={objective}
          onChange={(event) => {
            setObjective(event.currentTarget.value);
          }}
          rows={3}
        />
      </label>
      {!bootstrap ? (
        <SmartField
          label="Périmètre autorisé"
          value={effectiveScope}
          options={references?.scopes ?? []}
          onValueChange={setScope}
          allowCustomValue
          placeholder="Référence du périmètre de mission"
        />
      ) : null}
      <p className="space-muted">
        {bootstrap
          ? "Le service vérifie votre autorisation et le rôle publié avant de créer le responsable du projet."
          : "Votre décision de délégation est enregistrée. Le service vérifie le rattachement, le rôle publié et le périmètre avant de créer l’agent."}
      </p>
      <Button
        type="submit"
        className="control-button control-button-primary"
        isDisabled={!complete || locked}
      >
        Créer l’agent de niveau {level}
      </Button>
    </form>
  );
}

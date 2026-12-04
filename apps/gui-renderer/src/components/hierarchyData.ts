// SPDX-License-Identifier: Apache-2.0

import { decodeAgentTreeNodes } from "../ipc/connectedProjections";
import type { AgentNode, TimelineEventItem } from "../ipc/types";
import {
  asRecord,
  decodeRecordList,
  isValidUuid,
  readOptionalNumber,
  readOptionalString,
  readString,
} from "../spaces/shared";

export type HierarchyAgent = {
  node: AgentNode;
  name: string;
  projectId: string | null;
  revision: number | null;
};

export const HIERARCHY_LEVELS = ["N+2", "N+1", "N"] as const;

export const LEVEL_ROLE = {
  "N+2": "Stratégie",
  "N+1": "Pilotage",
  N: "Exécution",
} as const;

const ROLE_NAMES = {
  "N+2": "Stratège",
  "N+1": "Responsable",
  N: "Exécutant",
} as const;

export function toHierarchyAgents(
  agents: readonly AgentNode[],
  metadata = new Map<string, { projectId: string | null; revision: number | null }>(),
): HierarchyAgent[] {
  const count = { "N+2": 0, "N+1": 0, N: 0 };
  return agents.map((node) => {
    const knownName = node.name.trim() !== "" && node.name !== node.id && !isValidUuid(node.name);
    const ordinal = ++count[node.level];
    return {
      node,
      name: knownName ? node.name : `${ROLE_NAMES[node.level]} ${String(ordinal)}`,
      projectId: metadata.get(node.id)?.projectId ?? null,
      revision: metadata.get(node.id)?.revision ?? null,
    };
  });
}

export function decodeHierarchyAgentPage(value: unknown) {
  const records = decodeRecordList(value, ["items", "agents"]);
  const metadata = new Map(
    records.flatMap((row) => {
      const id = readOptionalString(row, "agent_id") ?? readOptionalString(row, "id");
      return id
        ? [
            [
              id,
              {
                projectId: readOptionalString(row, "project_id"),
                revision: readOptionalNumber(row, "revision"),
              },
            ] as const,
          ]
        : [];
    }),
  );
  return {
    items: toHierarchyAgents(decodeAgentTreeNodes(records), metadata),
    nextCursor: Array.isArray(value) ? null : readOptionalString(asRecord(value), "next_cursor"),
  };
}

export function withVisibleAncestors(
  primary: readonly HierarchyAgent[],
  candidates: readonly HierarchyAgent[],
): HierarchyAgent[] {
  const byId = new Map(candidates.map((agent) => [agent.node.id, agent]));
  const result = new Map(primary.map((agent) => [agent.node.id, agent]));
  for (const agent of primary) {
    let parentId = agent.node.parentId;
    while (parentId && !result.has(parentId)) {
      const parent = byId.get(parentId);
      if (!parent) {
        break;
      }
      result.set(parentId, parent);
      parentId = parent.node.parentId;
    }
  }
  return [...result.values()];
}

export type InvocationRow = {
  readonly id: string;
  readonly agentId: string;
  readonly sessionId: string | null;
  readonly waitReason: string | null;
  readonly state: string;
  readonly attempt: number | null;
  readonly revision: number | null;
};

export function decodeInvocations(value: unknown): InvocationRow[] {
  return decodeRecordList(value, ["items", "invocations"]).flatMap((record) => {
    const id = readOptionalString(record, "invocation_id");
    const agentId = readOptionalString(record, "agent_id");
    if (!id || !agentId) {
      return [];
    }
    return [
      {
        id,
        agentId,
        sessionId: readOptionalString(record, "session_id"),
        waitReason: readOptionalString(record, "wait_reason"),
        state: readString(record, "state", "unknown"),
        attempt: readOptionalNumber(record, "attempt"),
        revision: readOptionalNumber(record, "revision"),
      },
    ];
  });
}

const EVENT_LABELS: Readonly<Record<string, string>> = {
  AgentCreated: "Agent créé",
  AgentReassignmentRequested: "Réaffectation demandée",
  ApprovalRequested: "Approbation demandée",
  DecisionRecorded: "Décision enregistrée",
  GoalCreated: "Objectif créé",
  HumanMessageSent: "Message envoyé",
  InvocationAdmitted: "Exécution admise",
  InvocationQueued: "Exécution mise en file",
  InvocationStarted: "Exécution démarrée",
  InvocationCompleted: "Exécution terminée",
  InvocationFailed: "Échec d’exécution",
  MissionAssigned: "Mission affectée",
  MissionCancelled: "Mission annulée",
  MissionPaused: "Mission mise en pause",
  MissionResumed: "Mission reprise",
  ProjectCreated: "Projet créé",
  ProjectRevised: "Projet mis à jour",
  ProviderProfileConfigured: "Profil modèle configuré",
  WorkflowVersionPublished: "Version du workflow publiée",
  RunCreated: "Exécution du workflow créée",
  GuidedSetupDraftCreated: "Préparation créée",
  GuidedSetupDraftApplied: "Préparation appliquée",
  RunStarted: "Workflow lancé",
  RunCompleted: "Workflow terminé",
  RunFailed: "Échec du workflow",
  TaskAssigned: "Tâche affectée",
};

export function eventLabel({ envelope }: TimelineEventItem): string {
  const known = Object.hasOwn(EVENT_LABELS, envelope.event_type)
    ? EVENT_LABELS[envelope.event_type]
    : undefined;
  if (known) return known;
  const humanized = envelope.event_type
    .replace(/([a-z\d])([A-Z])/g, "$1 $2")
    .replace(/[_-]+/g, " ")
    .trim();
  return humanized ? humanized.slice(0, 88) : "Événement du projet";
}

export function eventDescription({ envelope }: TimelineEventItem): string | null {
  return (
    readOptionalString(envelope.payload, "title") ??
    readOptionalString(envelope.payload, "summary") ??
    readOptionalString(envelope.payload, "reason")
  );
}

export function eventRelatesToAgent({ envelope }: TimelineEventItem, agentId: string): boolean {
  return [
    envelope.aggregate_id,
    envelope.payload.agent_id,
    envelope.payload.recipient_agent_id,
    envelope.payload.organization_parent_id,
    envelope.payload.created_by_agent_id,
  ].includes(agentId);
}

const RELATIVE_TIME = new Intl.RelativeTimeFormat("fr", { numeric: "auto" });
const ABSOLUTE_TIME = new Intl.DateTimeFormat("fr", { dateStyle: "medium", timeStyle: "short" });

export function eventDate(occurredAt: string): { relative: string; exact: string } | null {
  const timestamp = Date.parse(occurredAt);
  if (!Number.isFinite(timestamp)) {
    return null;
  }
  const elapsedMinutes = Math.round((timestamp - Date.now()) / 60_000);
  const magnitude = Math.abs(elapsedMinutes);
  const relative =
    magnitude < 1
      ? "À l’instant"
      : magnitude < 60
        ? RELATIVE_TIME.format(elapsedMinutes, "minute")
        : magnitude < 1_440
          ? RELATIVE_TIME.format(Math.round(elapsedMinutes / 60), "hour")
          : RELATIVE_TIME.format(Math.round(elapsedMinutes / 1_440), "day");
  return { relative, exact: ABSOLUTE_TIME.format(timestamp) };
}
export type MissionRow = {
  id: string;
  projectId: string;
  title: string;
  state: string;
  revision: number;
  ownerRef: string;
  ownerEpoch: number;
  leaderAgentId: string | null;
  ownerAgentId: string | null;
};

export function decodeMissionRows(value: unknown): MissionRow[] {
  return decodeRecordList(value, ["items", "missions"]).flatMap((record) => {
    const id = readOptionalString(record, "mission_id");
    const revision = readOptionalNumber(record, "revision");
    if (!id || revision === null) return [];
    const ownerRef = readString(record, "owner_ref", "user");
    return [
      {
        id,
        projectId: readString(record, "project_id", ""),
        title: readString(record, "title", ""),
        state: readString(record, "state", "unknown"),
        revision,
        ownerRef,
        ownerEpoch: readOptionalNumber(record, "owner_epoch") ?? 0,
        leaderAgentId: readOptionalString(record, "leader_agent_id"),
        ownerAgentId: record.owner_kind === "agent" ? ownerRef : null,
      },
    ];
  });
}

export function missionTitle(
  mission: MissionRow,
  index: number,
  projectName: string | undefined,
): string {
  const title = mission.title.trim();
  if (title && title !== mission.id && !isValidUuid(title)) return title;
  return projectName
    ? `Mission ${String(index + 1)} · ${projectName}`
    : `Mission ${String(index + 1)}`;
}

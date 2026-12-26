// SPDX-License-Identifier: Apache-2.0

import type {
  AgentNode,
  DiffDocument,
  EventCausation,
  EventEnvelope,
  InvocationState,
  LogicalAgentState,
  MarkdownBlockNode,
  MarkdownInlineNode,
  MarkdownDocumentAst,
  MissionCostSummary,
  Sensitivity,
  TerminalProjection,
  TimelineEventItem,
} from "./types";

function asRecord(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("Projection IPC illisible (objet attendu)");
  }
  return value as Record<string, unknown>;
}

function asOptionalRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  return value as Record<string, unknown>;
}

function readStr(rec: Record<string, unknown>, key: string, fallback = ""): string {
  const val = rec[key];
  return typeof val === "string" ? val : fallback;
}

function readOptStr(rec: Record<string, unknown>, key: string): string | null {
  const val = rec[key];
  return typeof val === "string" && val.length > 0 ? val : null;
}

function readNum(rec: Record<string, unknown>, key: string, fallback = 0): number {
  const val = rec[key];
  return typeof val === "number" && Number.isFinite(val) ? val : fallback;
}

function readOptNum(rec: Record<string, unknown>, key: string): number | null {
  const val = rec[key];
  return typeof val === "number" && Number.isFinite(val) ? val : null;
}

function readOptBool(rec: Record<string, unknown>, key: string): boolean | null {
  const val = rec[key];
  return typeof val === "boolean" ? val : null;
}

function decodeItems(value: unknown, candidateKeys: readonly string[]): Record<string, unknown>[] {
  if (Array.isArray(value)) {
    return value.map((entry) => asRecord(entry));
  }
  const obj = asRecord(value);
  for (const key of candidateKeys) {
    const nested = obj[key];
    if (Array.isArray(nested)) {
      return nested.map((entry) => asRecord(entry));
    }
  }
  throw new Error("Liste IPC illisible");
}

export type DaemonOverviewTask = {
  readonly id: string;
  readonly title: string;
  readonly state: string;
  readonly missionId: string | null;
};

export type DaemonOverviewAlert = {
  readonly id: string;
  readonly severity: string;
  readonly title: string;
  readonly message: string;
  readonly blocking: boolean;
};

export type DaemonOverviewDraftItem = {
  readonly draftId: string;
  readonly name: string;
  readonly projectId: string | null;
  readonly templateVersionId: string;
  readonly state: string;
  readonly revision: number;
};

export type DaemonOverviewProjection = {
  readonly mode: string;
  readonly effectiveIsolationMode: string | null;
  readonly projectsCount: number;
  readonly activeGoalsCount: number;
  readonly activeMissionsCount: number;
  readonly activeRunsCount: number;
  readonly activeSlots: number | null;
  readonly configuredLimit: number | null;
  readonly hardMaxLimit: number | null;
  readonly pendingTasks: DaemonOverviewTask[];
  readonly alerts: DaemonOverviewAlert[];
  readonly guidedSetupDrafts: DaemonOverviewDraftItem[];
  readonly cost: MissionCostSummary | null;
  readonly costSummaryText: string | null;
};

function decodeCostBlock(obj: Record<string, unknown>): {
  cost: MissionCostSummary | null;
  costSummaryText: string | null;
} {
  const costSummaryText = readOptStr(obj, "cost_summary");
  const costObj = asOptionalRecord(obj.cost);
  if (costObj) {
    const estimatedUsd =
      readOptStr(costObj, "estimated_usd") ?? readOptStr(costObj, "estimatedUsd");
    const committedUsd =
      readOptStr(costObj, "committed_usd") ?? readOptStr(costObj, "committedUsd");
    const confirmedUsd =
      readOptStr(costObj, "confirmed_usd") ?? readOptStr(costObj, "confirmedUsd");
    const hasUnknown =
      readOptBool(costObj, "has_unknown_usage") ?? readOptBool(costObj, "hasUnknownUsage") ?? false;
    if (estimatedUsd !== null || committedUsd !== null || confirmedUsd !== null) {
      return {
        cost: {
          estimatedUsd: estimatedUsd ?? "inconnu",
          committedUsd: committedUsd ?? "inconnu",
          confirmedUsd: confirmedUsd ?? "inconnu",
          hasUnknownUsage: hasUnknown,
        },
        costSummaryText,
      };
    }
  }
  return { cost: null, costSummaryText };
}

export function decodeDaemonOverview(value: unknown): DaemonOverviewProjection {
  const obj = asRecord(value);
  const projects = Array.isArray(obj.projects) ? obj.projects : [];
  const tasksRaw = Array.isArray(obj.tasks)
    ? obj.tasks
    : Array.isArray(obj.pending_tasks)
      ? obj.pending_tasks
      : [];
  const alertsRaw = Array.isArray(obj.alerts) ? obj.alerts : [];
  const draftsRaw = Array.isArray(obj.guided_setup_drafts) ? obj.guided_setup_drafts : [];
  const { cost, costSummaryText } = decodeCostBlock(obj);

  return {
    mode: readStr(obj, "mode", "ready"),
    effectiveIsolationMode: readOptStr(obj, "effective_isolation_mode"),
    projectsCount: readOptNum(obj, "projects_count") ?? projects.length,
    activeGoalsCount: readNum(obj, "active_goals_count", 0),
    activeMissionsCount: readNum(obj, "active_missions_count", 0),
    activeRunsCount: readNum(obj, "active_runs_count", 0),
    activeSlots: readOptNum(obj, "active_slots"),
    configuredLimit: readOptNum(obj, "configured_limit"),
    hardMaxLimit: readOptNum(obj, "hard_max_limit"),
    pendingTasks: tasksRaw.map((entry, idx) => {
      const rec = asRecord(entry);
      return {
        id: readStr(rec, "task_id", `task-${String(idx)}`),
        title: readStr(rec, "title", "Tâche en attente"),
        state: readStr(rec, "state", "pending"),
        missionId: readOptStr(rec, "mission_id"),
      };
    }),
    alerts: alertsRaw.map((entry, idx) => {
      const rec = asRecord(entry);
      const message = readStr(rec, "message", readStr(rec, "title", "Alerte active"));
      return {
        id: readStr(rec, "alert_id", `alert-${String(idx)}`),
        severity: readStr(rec, "severity", "attention"),
        title: readStr(rec, "title", message),
        message,
        blocking: readOptBool(rec, "blocking") ?? false,
      };
    }),
    guidedSetupDrafts: draftsRaw.flatMap((entry) => {
      const rec = asOptionalRecord(entry);
      if (!rec) {
        return [];
      }
      const draftId = readOptStr(rec, "draft_id");
      if (!draftId) {
        return [];
      }
      return [
        {
          draftId,
          name: readStr(rec, "name", draftId),
          projectId: readOptStr(rec, "project_id"),
          templateVersionId: readStr(rec, "template_version_id", ""),
          state: readStr(rec, "state", "draft"),
          revision: readNum(rec, "revision", 1),
        },
      ];
    }),
    cost,
    costSummaryText,
  };
}

export type ConnectedMissionSummary = {
  readonly missionId: string;
  readonly projectId: string;
  readonly goalId: string | null;
  readonly title: string;
  readonly ownerKind: string;
  readonly ownerRef: string;
  readonly completionPolicy: string;
  readonly worktreeId: string | null;
  readonly state: string;
  readonly revision: number;
};

export function decodeConnectedMissions(value: unknown): ConnectedMissionSummary[] {
  return decodeItems(value, ["items", "missions"]).flatMap((rec) => {
    const missionId = readOptStr(rec, "mission_id");
    if (!missionId) {
      return [];
    }
    return [
      {
        missionId,
        projectId: readStr(rec, "project_id", ""),
        goalId: readOptStr(rec, "goal_id"),
        title: readStr(rec, "title", missionId),
        ownerKind: readStr(rec, "owner_kind", "user"),
        ownerRef: readStr(rec, "owner_ref", "user"),
        completionPolicy: readStr(rec, "completion_policy", "human"),
        worktreeId: readOptStr(rec, "worktree_id"),
        state: readStr(rec, "state", "ready"),
        revision: readNum(rec, "revision", 1),
      },
    ];
  });
}

function normalizeAgentLevel(raw: string | null): "N+2" | "N+1" | "N" {
  switch (raw) {
    case "n_plus2":
    case "N+2":
      return "N+2";
    case "n_plus1":
    case "N+1":
      return "N+1";
    case "n":
    case "N":
    default:
      return "N";
  }
}

function normalizeLogicalState(raw: string | null): LogicalAgentState {
  switch (raw) {
    case "active":
    case "dormant":
    case "eligible":
    case "blocked":
    case "paused":
    case "queued":
    case "waiting_tool":
    case "error":
    case "retired":
      return raw;
    default:
      return "dormant";
  }
}

function normalizeInvocationState(raw: string | null): InvocationState {
  switch (raw) {
    case "running":
    case "waiting":
    case "idle":
    case "none":
      return raw;
    default:
      return "none";
  }
}

export function decodeAgentTreeNodes(value: unknown): AgentNode[] {
  const rows = decodeItems(value, ["items", "agents"]);
  const baseNodes = rows.flatMap((rec) => {
    const id = readOptStr(rec, "agent_id") ?? readOptStr(rec, "id");
    if (!id) {
      return [];
    }
    const parentId =
      readOptStr(rec, "organization_parent_id") ?? readOptStr(rec, "parentId") ?? null;
    const level = normalizeAgentLevel(readOptStr(rec, "level"));
    const logicalState = normalizeLogicalState(
      readOptStr(rec, "state") ?? readOptStr(rec, "logicalState"),
    );
    const invocationState = normalizeInvocationState(
      readOptStr(rec, "invocation_state") ?? readOptStr(rec, "invocationState"),
    );
    return [
      {
        id,
        parentId,
        level,
        name: readOptStr(rec, "name") ?? id,
        role: readOptStr(rec, "role") ?? `niveau ${level}`,
        model: readOptStr(rec, "model") ?? "non renseigné",
        logicalState,
        invocationState,
        depth: readOptNum(rec, "depth") ?? 0,
        hasChildren: readOptBool(rec, "hasChildren") ?? false,
        blockedReason:
          readOptStr(rec, "blocked_reason") ?? readOptStr(rec, "blockedReason") ?? null,
      },
    ];
  });

  const parentSet = new Set<string>();
  const byId = new Map<string, (typeof baseNodes)[number]>();
  for (const node of baseNodes) {
    byId.set(node.id, node);
    if (node.parentId) {
      parentSet.add(node.parentId);
    }
  }

  return baseNodes.map((node) => {
    let depth = node.depth;
    if (depth === 0 && node.parentId) {
      let curParent: string | null = node.parentId;
      let steps = 0;
      const seen = new Set<string>([node.id]);
      while (curParent !== null && steps < 10) {
        if (seen.has(curParent)) {
          break;
        }
        seen.add(curParent);
        steps += 1;
        curParent = byId.get(curParent)?.parentId ?? null;
      }
      depth = steps;
    }
    return {
      ...node,
      depth,
      hasChildren: node.hasChildren || parentSet.has(node.id),
    };
  });
}

function classifyEventSeverity(eventType: string): "info" | "attention" | "danger" {
  const lower = eventType.toLowerCase();
  if (
    lower.includes("blocked") ||
    lower.includes("failed") ||
    lower.includes("error") ||
    lower.includes("revoked") ||
    lower.includes("rejected") ||
    lower.includes("unknown")
  ) {
    return "danger";
  }
  if (
    lower.includes("stale") ||
    lower.includes("paused") ||
    lower.includes("warning") ||
    lower.includes("retry") ||
    lower.includes("human")
  ) {
    return "attention";
  }
  return "info";
}

function extractEventDetailText(payload: Record<string, unknown>): string | null {
  return (
    readOptStr(payload, "detail") ??
    readOptStr(payload, "summary") ??
    readOptStr(payload, "message") ??
    readOptStr(payload, "reason") ??
    readOptStr(payload, "title")
  );
}

function parseEnvelopeRecord(raw: unknown): EventEnvelope | null {
  const rec = asOptionalRecord(raw);
  if (!rec) {
    return null;
  }
  const eventId = readOptStr(rec, "event_id");
  const eventType = readOptStr(rec, "event_type");
  const sequence = readOptNum(rec, "sequence");
  if (!eventId || !eventType || sequence === null) {
    return null;
  }
  const causationObj = asOptionalRecord(rec.causation);
  const rawKind = causationObj ? readStr(causationObj, "kind", "command") : "command";
  const causationKind: EventCausation["kind"] =
    rawKind === "command" ||
    rawKind === "event" ||
    rawKind === "action" ||
    rawKind === "timer" ||
    rawKind === "external"
      ? rawKind
      : "command";
  const payloadObj = asOptionalRecord(rec.payload) ?? {};
  const rawSensitivity = readStr(rec, "sensitivity", "project");
  const sensitivity: Sensitivity =
    rawSensitivity === "public" ||
    rawSensitivity === "project" ||
    rawSensitivity === "confidential" ||
    rawSensitivity === "restricted"
      ? rawSensitivity
      : "project";

  return {
    event_id: eventId,
    stream_id: readStr(rec, "stream_id", "00000000-0000-0000-0000-000000000000"),
    sequence,
    event_type: eventType,
    schema_version: readNum(rec, "schema_version", 1),
    occurred_at: readStr(rec, "occurred_at", ""),
    recorded_at: readStr(rec, "recorded_at", ""),
    project_id: readOptStr(rec, "project_id"),
    aggregate_id: readStr(rec, "aggregate_id", "00000000-0000-0000-0000-000000000000"),
    aggregate_revision: readNum(rec, "aggregate_revision", 1),
    actor_ref: readStr(rec, "actor_ref", "daemon"),
    correlation_id: readStr(rec, "correlation_id", "00000000-0000-0000-0000-000000000000"),
    causation: {
      kind: causationKind,
      id: causationObj ? readStr(causationObj, "id", "") : "",
    },
    command_id: readOptStr(rec, "command_id"),
    payload_hash: readStr(rec, "payload_hash", ""),
    payload: payloadObj,
    sensitivity,
  };
}

export function eventEnvelopeToTimelineItem(raw: unknown): TimelineEventItem | null {
  const rec = asOptionalRecord(raw);
  if (!rec) {
    return null;
  }
  if ("envelope" in rec) {
    const env = parseEnvelopeRecord(rec.envelope);
    if (!env) {
      return null;
    }
    const sev = readOptStr(rec, "severity");
    const severity: "info" | "attention" | "danger" =
      sev === "danger" || sev === "attention" || sev === "info"
        ? sev
        : classifyEventSeverity(env.event_type);
    const detail = extractEventDetailText(env.payload);
    const summary =
      readOptStr(rec, "summary") ??
      (detail
        ? `#${String(env.sequence)} ${env.event_type} — ${detail}`
        : `#${String(env.sequence)} ${env.event_type} — ${env.aggregate_id}`);
    return { envelope: env, severity, summary };
  }

  const env = parseEnvelopeRecord(rec);
  if (!env) {
    return null;
  }
  const detail = extractEventDetailText(env.payload);
  const summary = detail
    ? `#${String(env.sequence)} ${env.event_type} — ${detail}`
    : `#${String(env.sequence)} ${env.event_type} — ${env.aggregate_id}`;
  return {
    envelope: env,
    severity: classifyEventSeverity(env.event_type),
    summary,
  };
}

export type ActivitySnapshotProjection = {
  readonly streamId: string;
  readonly sequence: number;
  readonly activeRuns: number;
  readonly activeTerminals: number;
  readonly unknownOutcomeActions: number;
  readonly recentEvents: TimelineEventItem[];
};

export function decodeActivitySnapshot(value: unknown): ActivitySnapshotProjection {
  const obj = asRecord(value);
  const rawEvents = Array.isArray(obj.recent_events) ? obj.recent_events : [];
  return {
    streamId: readStr(obj, "stream_id", "00000000-0000-0000-0000-000000000000"),
    sequence: readNum(obj, "sequence", 0),
    activeRuns: readNum(obj, "active_runs", 0),
    activeTerminals: readNum(obj, "active_terminals", 0),
    unknownOutcomeActions: readNum(obj, "unknown_outcome_actions", 0),
    recentEvents: rawEvents.flatMap((entry) => {
      const item = eventEnvelopeToTimelineItem(entry);
      return item ? [item] : [];
    }),
  };
}

export type SearchEventsPageProjection = {
  readonly items: TimelineEventItem[];
  readonly nextCursor: string | null;
};

export function decodeSearchEventsPage(value: unknown): SearchEventsPageProjection {
  const obj = asRecord(value);
  const rawItems = Array.isArray(obj.items) ? obj.items : [];
  return {
    items: rawItems.flatMap((entry) => {
      const item = eventEnvelopeToTimelineItem(entry);
      return item ? [item] : [];
    }),
    nextCursor: readOptStr(obj, "next_cursor"),
  };
}

export type ConnectedGoalSummary = {
  readonly goalId: string;
  readonly projectId: string;
  readonly title: string;
  readonly completionPolicy: string;
  readonly state: string;
  readonly definitionRef: string;
  readonly revision: number;
};

const MISSION_UUID_REGEX = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export function decodeConnectedGoals(value: unknown): ConnectedGoalSummary[] {
  return decodeItems(value, ["items", "goals"]).flatMap((rec) => {
    const goalId = readOptStr(rec, "goal_id");
    if (!goalId) {
      return [];
    }
    return [
      {
        goalId,
        projectId: readStr(rec, "project_id", ""),
        title: readStr(rec, "title", goalId),
        completionPolicy: readStr(rec, "completion_policy", "human"),
        state: readStr(rec, "state", "active"),
        definitionRef: readStr(rec, "definition_ref", ""),
        revision: readNum(rec, "revision", 1),
      },
    ];
  });
}

export function resolveMissionDisplayHeading(
  mission: ConnectedMissionSummary,
  projectName: string | null,
  goals: readonly ConnectedGoalSummary[],
): { readonly displayTitle: string; readonly isUuidTitle: boolean } {
  const raw = mission.title.trim();
  const isUuidLike = raw.length === 0 || raw === mission.missionId || MISSION_UUID_REGEX.test(raw);
  if (!isUuidLike) {
    return { displayTitle: raw, isUuidTitle: false };
  }
  const linkedGoal = mission.goalId
    ? goals.find((g) => g.goalId === mission.goalId && !MISSION_UUID_REGEX.test(g.title.trim()))
    : undefined;
  if (linkedGoal) {
    return { displayTitle: linkedGoal.title.trim(), isUuidTitle: true };
  }
  return {
    displayTitle: projectName ? `Mission active — ${projectName}` : "Mission active",
    isUuidTitle: true,
  };
}

export type WorkspaceDiffOutcome =
  | { readonly kind: "diff"; readonly diff: DiffDocument }
  | {
      readonly kind: "empty";
      readonly baseRef: string;
      readonly targetRef: string;
      readonly emptyLabel: string;
    };

function normalizeDiffRef(raw: string): string {
  if (raw.toLowerCase() === "worktree") {
    return "WORKTREE";
  }
  if (raw.toLowerCase() === "head") {
    return "HEAD";
  }
  return raw;
}

export function decodeWorkspaceDiffOutcome(
  value: unknown,
  projectName?: string | null,
  fallbackPath = "workspace",
): WorkspaceDiffOutcome {
  const obj = asRecord(value);
  const baseRef = readStr(obj, "base_ref", "HEAD");
  const targetRef = readStr(obj, "target_ref", "worktree");
  const truncated = readOptBool(obj, "truncated") ?? false;
  const entriesRaw = Array.isArray(obj.entries) ? obj.entries : [];
  const linesRaw = Array.isArray(obj.lines)
    ? obj.lines.filter((line): line is string => typeof line === "string")
    : [];

  let firstPath = fallbackPath;
  const entryHunkLines: string[] = [];
  for (const rawEntry of entriesRaw) {
    const rec = asOptionalRecord(rawEntry);
    if (!rec) {
      continue;
    }
    const entryPath = readOptStr(rec, "path");
    if (entryPath && firstPath === fallbackPath) {
      firstPath = entryPath;
    }
    if (Array.isArray(rec.hunks)) {
      for (const h of rec.hunks) {
        if (typeof h === "string") {
          entryHunkLines.push(h);
        }
      }
    }
  }

  const effectiveLines = linesRaw.length > 0 ? linesRaw : entryHunkLines;
  if (effectiveLines.length === 0 && entriesRaw.length === 0) {
    const baseLabel = normalizeDiffRef(baseRef);
    const targetLabel = normalizeDiffRef(targetRef);
    return {
      kind: "empty",
      baseRef: baseLabel,
      targetRef: targetLabel,
      emptyLabel: `${projectName ? `${projectName} · ` : ""}${baseLabel} → ${targetLabel} · aucun changement`,
    };
  }

  const originalLines: string[] = [];
  const modifiedLines: string[] = [];
  for (const line of effectiveLines) {
    if (line.startsWith("--- ") || line.startsWith("+++ ") || line.startsWith("@@")) {
      originalLines.push(line);
      modifiedLines.push(line);
    } else if (line.startsWith("-")) {
      originalLines.push(line.slice(1));
    } else if (line.startsWith("+")) {
      modifiedLines.push(line.slice(1));
    } else if (line.startsWith(" ")) {
      originalLines.push(line.slice(1));
      modifiedLines.push(line.slice(1));
    } else {
      originalLines.push(line);
      modifiedLines.push(line);
    }
  }

  if (originalLines.length === 0 && modifiedLines.length === 0 && entriesRaw.length > 0) {
    for (const rawEntry of entriesRaw) {
      const rec = asOptionalRecord(rawEntry);
      if (rec) {
        modifiedLines.push(
          `${readStr(rec, "change_kind", "modified")}: ${readStr(rec, "path", firstPath)}`,
        );
      }
    }
  }

  return {
    kind: "diff",
    diff: {
      title: truncated ? "Diff espace de travail (tronqué)" : "Diff espace de travail",
      path: firstPath,
      baseRevision: baseRef,
      targetRevision: targetRef,
      totalLines: effectiveLines.length > 0 ? effectiveLines.length : entriesRaw.length,
      originalText: originalLines.join("\n"),
      modifiedText: modifiedLines.join("\n"),
    },
  };
}

export function decodeWorkspaceDiffDocument(
  value: unknown,
  fallbackPath = "workspace",
): DiffDocument | null {
  const outcome = decodeWorkspaceDiffOutcome(value, null, fallbackPath);
  return outcome.kind === "diff" ? outcome.diff : null;
}

export type ReportSummaryProjection = {
  readonly reportId: string;
  readonly title: string;
  readonly scope: string;
  readonly status: string;
  readonly verdict: string | null;
  readonly costSummary: string | null;
  readonly format: string;
  readonly revision: number;
};

export function decodeReportSummaryList(value: unknown): ReportSummaryProjection[] {
  return decodeItems(value, ["items", "reports"]).flatMap((rec) => {
    const reportId = readOptStr(rec, "report_id");
    if (!reportId) {
      return [];
    }
    return [
      {
        reportId,
        title: readStr(rec, "title", reportId),
        scope: readStr(rec, "scope", "project"),
        status: readStr(rec, "status", "complete"),
        verdict: readOptStr(rec, "verdict"),
        costSummary: readOptStr(rec, "cost_summary"),
        format: readStr(rec, "format", "markdown"),
        revision: readNum(rec, "revision", 1),
      },
    ];
  });
}

// Les deux projections locales utilisent titres, paragraphes, listes, citations et fragments en ligne.
function reportNodeCount(nodes: readonly (MarkdownBlockNode | MarkdownInlineNode)[]): number {
  return nodes.reduce((count, node) => {
    if ("children" in node) return count + 1 + reportNodeCount(node.children);
    if (node.kind === "list")
      return count + 1 + node.items.reduce((sum, item) => sum + reportNodeCount(item), 0);
    return count + 1;
  }, 0);
}

export function reportSnapshotToMarkdownAst(value: unknown): MarkdownDocumentAst {
  const rec = asRecord(value);
  const title = readStr(rec, "title", "Rapport d'exécution");
  const status = readStr(rec, "status", "unknown");
  const scope = readStr(rec, "scope", "project");
  const rowsRaw = Array.isArray(rec.rows) ? rec.rows : [];
  const missingRaw = Array.isArray(rec.missing_sources)
    ? rec.missing_sources.filter((item): item is string => typeof item === "string")
    : [];

  const blocks: MarkdownBlockNode[] = [
    { kind: "heading", level: 1, children: [{ kind: "text", text: title }] },
    {
      kind: "paragraph",
      children: [
        { kind: "text", text: `Portée : ${scope} · Statut : ` },
        { kind: "strong", children: [{ kind: "text", text: status }] },
      ],
    },
  ];

  if (rowsRaw.length > 0) {
    const listItems: MarkdownBlockNode[][] = rowsRaw.flatMap((entry) => {
      const rowRec = asOptionalRecord(entry);
      if (!rowRec) {
        return [];
      }
      const key = readStr(rowRec, "key", "ligne");
      const verdict = readStr(rowRec, "verdict", "unknown");
      const evRef = readOptStr(rowRec, "evidence_ref");
      return [
        [
          {
            kind: "paragraph",
            children: [
              {
                kind: "text",
                text: evRef ? `${key} : ${verdict} (${evRef})` : `${key} : ${verdict}`,
              },
            ],
          },
        ],
      ];
    });
    if (listItems.length > 0) {
      blocks.push({ kind: "list", ordered: false, start: 1, items: listItems });
    }
  }

  if (missingRaw.length > 0) {
    blocks.push({
      kind: "blockquote",
      children: [
        {
          kind: "paragraph",
          children: [
            { kind: "text", text: `Sources manquantes ou purgées : ${missingRaw.join(", ")}` },
          ],
        },
      ],
    });
  }

  return {
    truncated: false,
    total_nodes: reportNodeCount(blocks),
    blocked_raw_html_count: 0,
    blocked_url_count: 0,
    blocks,
  };
}

export function reportSummaryToMarkdownAst(summary: ReportSummaryProjection): MarkdownDocumentAst {
  const blocks: MarkdownBlockNode[] = [
    { kind: "heading", level: 1, children: [{ kind: "text", text: summary.title }] },
    {
      kind: "paragraph",
      children: [
        { kind: "text", text: `Portée : ${summary.scope} · Statut : ${summary.status}` },
        ...(summary.verdict
          ? [{ kind: "text" as const, text: ` · Verdict : ${summary.verdict}` }]
          : []),
      ],
    },
  ];
  if (summary.costSummary) {
    blocks.push({
      kind: "paragraph",
      children: [{ kind: "text", text: `Coût rapporté : ${summary.costSummary}` }],
    });
  }
  return {
    truncated: false,
    total_nodes: reportNodeCount(blocks),
    blocked_raw_html_count: 0,
    blocked_url_count: 0,
    blocks,
  };
}

export function decodeProcessTerminals(value: unknown): TerminalProjection[] {
  return decodeItems(value, ["processes", "items"]).flatMap((rec, idx) => {
    const processRunUuid = readOptStr(rec, "process_run_uuid") ?? `proc-${String(idx)}`;
    const terminalId = readOptStr(rec, "terminal_id");
    const projectId = readOptStr(rec, "project_id");
    const worktree = readStr(rec, "worktree", readStr(rec, "cwd_canonical", "non renseigné"));
    const leaseId = readOptStr(rec, "lease_id");
    const fence = readNum(rec, "fence", readNum(rec, "resource_fence", 0));
    const controlRevision = readNum(rec, "control_revision", readNum(rec, "revision", fence));
    const nextInputSeq = readNum(rec, "next_input_seq", 1);
    const state = readStr(rec, "state", "unknown");
    return [
      {
        processRunUuid,
        terminalId,
        projectId,
        worktree,
        leaseId,
        fence,
        controlRevision,
        nextInputSeq,
        attached: leaseId !== null,
        initialLines: [
          `[unleash-pty] process_run_uuid=${processRunUuid} state=${state} lease=${leaseId ?? "aucun"} fence=${String(fence)}`,
        ],
      },
    ];
  });
}

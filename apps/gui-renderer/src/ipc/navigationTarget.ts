// SPDX-License-Identifier: Apache-2.0
import { createContext } from "react";
import type { TimelineEventItem } from "./types";

/** A requested selection in a client view. The daemon remains the data authority. */
export type NavigationTarget = {
  kind:
    | "project"
    | "goal"
    | "mission"
    | "run"
    | "workflow"
    | "model"
    | "report"
    | "workspace"
    | "event";
  projectId: string | null;
  id?: string;
  /** Publication précise à ouvrir plutôt que la dernière version de la procédure. */
  workflowVersionId?: string;
  filter?: "active";
  nonce: number;
};

export const NavigationTargetContext = createContext<NavigationTarget | null>(null);

/** Uses the event's typed identifiers, never its human-readable title. */
export function navigationTargetFromEvent(
  item: TimelineEventItem,
  nonce: number,
): NavigationTarget {
  const { envelope } = item;
  const payload = envelope.payload;
  const fields = [
    ["run_id", "run"],
    ["mission_id", "mission"],
    ["workflow_id", "workflow"],
    ["profile_id", "model"],
    ["report_id", "report"],
    ["workspace_id", "workspace"],
    ["goal_id", "goal"],
  ] as const;
  for (const [field, kind] of fields) {
    const id = payload[field];
    if (typeof id === "string" && id.length > 0) {
      if (kind === "workflow" && envelope.event_type === "WorkflowVersionPublished") {
        return {
          kind,
          id,
          projectId: envelope.project_id,
          nonce,
          workflowVersionId: envelope.aggregate_id,
        };
      }
      return { kind, id, projectId: envelope.project_id, nonce };
    }
  }
  const categories: ReadonlyArray<readonly [RegExp, NavigationTarget["kind"]]> = [
    [/^Run[A-Z]/, "run"],
    [/^Mission[A-Z]/, "mission"],
    [/^ProviderProfile[A-Z]/, "model"],
    [/^Report[A-Z]/, "report"],
    [/^Workspace[A-Z]/, "workspace"],
    [/^Goal[A-Z]/, "goal"],
    [/^Project[A-Z]/, "project"],
  ];
  const kind = categories.find(([pattern]) => pattern.test(envelope.event_type))?.[1];
  return {
    kind: kind ?? "event",
    id: kind ? envelope.aggregate_id : envelope.event_id,
    projectId: envelope.project_id,
    nonce,
  };
}

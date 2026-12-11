// SPDX-License-Identifier: Apache-2.0

import { useEffect, useState } from "react";
import type { RoleModelPolicyRef } from "../generated/RoleModelPolicyRef";
import type { TransportAdapter } from "../ipc/types";
import { asOptionalRecord, isValidUuid, readOptionalString } from "../spaces/shared";

type RolePolicyReading =
  | {
      kind: "unloaded" | "loading" | "unassigned" | "missing" | "unavailable";
      readonly roleName?: string;
      readonly roleVersion?: number;
    }
  | ({
      kind: "ready";
      readonly roleName?: string;
      readonly roleVersion?: number;
    } & RoleModelPolicyRef);

export type RolePolicyReader = (
  projectId: string | null,
  roleVersionId: string,
) => Promise<RolePolicyReading>;

function decodeRoleModelPolicy(
  value: unknown,
  projectId: string | null,
  roleVersionId: string,
): RolePolicyReading {
  const row = asOptionalRecord(value);
  if (
    !row ||
    row.version_id !== roleVersionId ||
    row.entry_kind !== "role" ||
    (row.status !== "published" && row.status !== "deprecated") ||
    !(
      (row.scope_kind === "project" && projectId !== null && row.namespace === projectId) ||
      (row.scope_kind === "global" && row.namespace === "global")
    )
  ) {
    return { kind: "unavailable" };
  }
  const roleName = readOptionalString(row, "role_id") ?? readOptionalString(row, "id");
  const roleVersion =
    typeof row.version === "number" && Number.isSafeInteger(row.version) ? row.version : undefined;
  const roleMeta = {
    ...(roleName ? { roleName } : {}),
    ...(roleVersion !== undefined ? { roleVersion } : {}),
  };
  if (row.model_policy === undefined) return { kind: "missing", ...roleMeta };
  const policy = asOptionalRecord(row.model_policy);
  const reference = asOptionalRecord(policy?.policy_ref);
  const id = reference && readOptionalString(reference, "id");
  const version = reference?.version;
  return id && typeof version === "number" && Number.isSafeInteger(version) && version > 0
    ? { kind: "ready", id, version, ...roleMeta }
    : { kind: "unavailable", ...roleMeta };
}

/**
 * One cache per page and refresh. Cards and the inspector read the same role
 * once within the same project, including when a read is still pending.
 */
export function createRolePolicyReader(transport: TransportAdapter): RolePolicyReader {
  const reads = new Map<string, Promise<RolePolicyReading>>();
  return (projectId, roleVersionId) => {
    const key = JSON.stringify([projectId, roleVersionId]);
    const existing = reads.get(key);
    if (existing) return existing;
    const result = transport
      .executeQuery("GetRoleVersion", {
        project_id: projectId,
        payload: { registry_version_id: roleVersionId },
      })
      .then(
        ({ result }) => decodeRoleModelPolicy(result, projectId, roleVersionId),
        (): RolePolicyReading => ({ kind: "unavailable" }),
      );
    reads.set(key, result);
    return result;
  };
}

export function useRoleModelPolicy(
  reader: RolePolicyReader | null,
  projectId: string | null,
  roleVersionId: string | null,
): RolePolicyReading {
  const [settled, setSettled] = useState<{
    reader: RolePolicyReader;
    projectId: string | null;
    roleVersionId: string;
    reading: RolePolicyReading;
  } | null>(null);

  useEffect(() => {
    if (!reader || !roleVersionId || !isValidUuid(roleVersionId)) return;
    let active = true;
    void reader(projectId, roleVersionId).then((reading) => {
      if (active) setSettled({ reader, projectId, roleVersionId, reading });
    });
    return () => {
      active = false;
    };
  }, [reader, projectId, roleVersionId]);

  if (!reader) return { kind: "unloaded" };
  if (!roleVersionId) return { kind: "unassigned" };
  if (!isValidUuid(roleVersionId)) return { kind: "unavailable" };
  if (
    settled?.reader === reader &&
    settled.projectId === projectId &&
    settled.roleVersionId === roleVersionId
  ) {
    return settled.reading;
  }
  return { kind: "loading" };
}

export function rolePolicyLabel(reading: RolePolicyReading): string {
  switch (reading.kind) {
    case "ready":
      return `${reading.id} v${String(reading.version)}`;
    case "unloaded":
      return "Politique non chargée";
    case "loading":
      return "Lecture de la politique…";
    case "unassigned":
      return "Aucun rôle publié";
    case "missing":
      return "Politique non renseignée";
    case "unavailable":
      return "Politique indisponible";
  }
}

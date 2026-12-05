// SPDX-License-Identifier: Apache-2.0
import { useEffect, useState } from "react";
import type { WorkspaceChoice } from "./projectContext";
import type { TransportAdapter } from "./types";
import { asOptionalRecord, decodeRecordList, readOptionalString } from "../spaces/shared";

export function useWorkspaceCatalog(
  transport: TransportAdapter,
  enabled: boolean,
  attempt: number,
) {
  const [result, setResult] = useState<{
    items: WorkspaceChoice[];
    error: boolean;
    source: TransportAdapter | null;
  }>({
    items: [],
    source: null,
    error: false,
  });
  useEffect(() => {
    let current = true;
    async function readPages() {
      const items: WorkspaceChoice[] = [];
      const cursors = new Set<string>();
      let cursor: string | null = null;
      do {
        const { result: page } = await transport.executeQuery("ListWorkspaces", {
          project_id: null,
          payload: { page_size: 200, ...(cursor ? { opaque_cursor: cursor } : {}) },
        });
        if (!current) return;
        for (const row of decodeRecordList(page, ["items", "workspaces"])) {
          const id = readOptionalString(row, "workspace_id");
          const projectId = readOptionalString(row, "project_id");
          const rootPath = readOptionalString(row, "root_path");
          if (id && projectId && rootPath)
            items.push({
              id,
              projectId,
              rootPath,
              status: readOptionalString(row, "status"),
              repoId: readOptionalString(row, "repo_id"),
              worktreeId: readOptionalString(row, "worktree_id"),
            });
        }
        cursor = readOptionalString(asOptionalRecord(page) ?? {}, "next_cursor");
        if (cursor && cursors.has(cursor)) throw new Error("Pagination répétée");
        if (cursor) cursors.add(cursor);
      } while (cursor);
      setResult({ items, error: false, source: transport });
    }
    if (enabled)
      void readPages().catch(() => {
        if (current)
          setResult((prev) => ({
            items: prev.source === transport ? prev.items : [],
            error: true,
            source: transport,
          }));
      });
    return () => {
      current = false;
    };
  }, [transport, enabled, attempt]);
  return result.source === transport
    ? { items: result.items, error: result.error || !enabled }
    : { items: [], error: false };
}

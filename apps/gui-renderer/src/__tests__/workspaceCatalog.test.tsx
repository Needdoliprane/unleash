// SPDX-License-Identifier: Apache-2.0
import { renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { QueryResponse } from "../ipc/types";
import { useWorkspaceCatalog } from "../ipc/useWorkspaceCatalog";
import { FixtureTransport } from "../test/fixtureTransport";

const response = (result: unknown): QueryResponse => ({ request_id: "r", result });
const workspace = (id: string) => ({
  workspace_id: id,
  project_id: "project",
  root_path: "/work/" + id,
  status: "active",
  repo_id: "repo",
  worktree_id: "tree",
});

describe("REQ-UI-001 — choix d’espace de travail", () => {
  it("suit le curseur du daemon puis expose les chemins et références des deux pages", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListWorkspaces: (req) =>
          req.payload.opaque_cursor === "continue"
            ? response({ items: [workspace("second")] })
            : response({ items: [workspace("first")], next_cursor: "continue" }),
      },
    });
    const { result } = renderHook(() => useWorkspaceCatalog(transport, true, 0));
    await waitFor(() => {
      expect(result.current.items).toHaveLength(2);
    });
    expect(result.current.items[1]).toEqual({
      id: "second",
      projectId: "project",
      rootPath: "/work/second",
      status: "active",
      repoId: "repo",
      worktreeId: "tree",
    });
    expect(transport.queries("ListWorkspaces")).toHaveLength(2);
  });

  it("préserve les espaces du même daemon pendant une interruption ou une erreur de relecture", async () => {
    let fail = false;
    const transport = new FixtureTransport({
      queries: {
        ListWorkspaces: () => {
          if (fail) throw new Error("Indisponible");
          return response({ items: [workspace("atelier")] });
        },
      },
    });
    const { result, rerender } = renderHook(
      ({ enabled, attempt }) => useWorkspaceCatalog(transport, enabled, attempt),
      { initialProps: { enabled: true, attempt: 0 } },
    );
    await waitFor(() => {
      expect(result.current.items[0]?.id).toBe("atelier");
    });
    rerender({ enabled: false, attempt: 0 });
    expect(result.current.items[0]?.id).toBe("atelier");
    fail = true;
    rerender({ enabled: true, attempt: 1 });
    await waitFor(() => {
      expect(result.current.error).toBe(true);
    });
    expect(result.current.items[0]?.id).toBe("atelier");
  });

  it("signale un curseur répété et évite une boucle de requêtes", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListWorkspaces: response({ items: [workspace("first")], next_cursor: "again" }),
      },
    });
    const { result } = renderHook(() => useWorkspaceCatalog(transport, true, 0));
    await waitFor(() => {
      expect(result.current.error).toBe(true);
    });
    expect(result.current.items).toEqual([]);
    expect(transport.queries("ListWorkspaces")).toHaveLength(2);
  });
});

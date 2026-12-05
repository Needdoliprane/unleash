// SPDX-License-Identifier: Apache-2.0
import { createContext } from "react";

export type WorkspaceChoice = {
  id: string;
  projectId: string;
  repoId: string | null;
  worktreeId: string | null;
  rootPath: string;
  status?: string | null;
};

export const ProjectContext = createContext<{
  projectId: string | null;
  setProjectId: (id: string | null) => void;
  workspace: WorkspaceChoice | null;
  setWorkspace?: (workspace: WorkspaceChoice | null) => void;
} | null>(null);

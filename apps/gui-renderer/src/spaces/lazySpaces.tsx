// SPDX-License-Identifier: Apache-2.0

import { lazy } from "react";

// Keep the conversational entry point in the shell. Secondary workspaces load
// on first use and retain React's module cache across navigation and reconnects.
export const AutomationsSpace = lazy(() =>
  import("./AutomationsSpace").then((module) => ({ default: module.AutomationsSpace })),
);
export const ConnectorsSpace = lazy(() =>
  import("./ConnectorsSpace").then((module) => ({ default: module.ConnectorsSpace })),
);
export const AgentsSpace = lazy(() =>
  import("./AgentsSpace").then((module) => ({ default: module.AgentsSpace })),
);
export const KnowledgeSpace = lazy(() =>
  import("./KnowledgeSpace").then((module) => ({ default: module.KnowledgeSpace })),
);
export const MissionsSpace = lazy(() =>
  import("./MissionsSpace").then((module) => ({ default: module.MissionsSpace })),
);
export const ReportsSpace = lazy(() =>
  import("./ReportsSpace").then((module) => ({ default: module.ReportsSpace })),
);
export const SettingsSpace = lazy(() =>
  import("./SettingsSpace").then((module) => ({ default: module.SettingsSpace })),
);
export const StudioSpace = lazy(() =>
  import("./StudioSpace").then((module) => ({ default: module.StudioSpace })),
);
export const TerminalsSpace = lazy(() =>
  import("./TerminalsSpace").then((module) => ({ default: module.TerminalsSpace })),
);
export const WorkflowsSpace = lazy(() =>
  import("./WorkflowsSpace").then((module) => ({ default: module.WorkflowsSpace })),
);
export const WorkspacesSpace = lazy(() =>
  import("./WorkspacesSpace").then((module) => ({ default: module.WorkspacesSpace })),
);

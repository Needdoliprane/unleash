// SPDX-License-Identifier: Apache-2.0

import { type ComponentProps, lazy, Suspense, useState } from "react";
import type { DaemonOverviewProjection } from "../ipc/connectedProjections";
import type { WorkspaceChoice } from "../ipc/projectContext";
import type { DiffDocument, MarkdownDocumentAst, TransportAdapter } from "../ipc/types";
import type { Reading } from "../ipc/useIpcRead";
import type { ProjectSummaryItem } from "../spaces/shared";
import type { AgentTreePanel } from "./AgentTreePanel";
import type { ConnectionNoticeState } from "./HomeConnectionNotice";
import { Skeleton } from "./Skeleton";
import { SpaceErrorBoundary } from "./SpaceErrorBoundary";
import type { TimelinePanel } from "./TimelinePanel";
import "../styles/home-diagnostics.css";

const HomeDiagnosticsContents = lazy(() =>
  import("./HomeDiagnosticsContents").then((module) => ({
    default: module.HomeDiagnosticsContents,
  })),
);

export type DiagnosticsProps = {
  status: ConnectionNoticeState;
  transport: TransportAdapter;
  refreshSignal: number;
  onRefresh: () => void;
  projectId: string | null;
  project: ProjectSummaryItem | null;
  projects: Reading<ProjectSummaryItem[]>;
  workspace: WorkspaceChoice | null;
  overview: Reading<DaemonOverviewProjection>;
  initialReportAst: MarkdownDocumentAst | null;
  demo: { diff: DiffDocument | null; reportAst: MarkdownDocumentAst | null } | null;
  agentTree: ComponentProps<typeof AgentTreePanel>;
  timeline: Pick<
    ComponentProps<typeof TimelinePanel>,
    "onSelectEvent" | "selectedEventId" | "totalEvents"
  >;
};

export function HomeDiagnostics(props: DiagnosticsProps) {
  const [opened, setOpened] = useState(false);

  return (
    <details
      className="shell-inspection home-diagnostics"
      onToggle={(event) => {
        if (event.currentTarget.open) setOpened(true);
      }}
    >
      <summary>État du système et activité détaillée</summary>
      {opened ? (
        <SpaceErrorBoundary
          spaceLabel="le diagnostic système"
          resetKey={`${props.projectId ?? "all"}/${props.workspace?.id ?? "project"}`}
        >
          <Suspense fallback={<Skeleton variant="space" label="Ouverture du diagnostic…" />}>
            <HomeDiagnosticsContents
              key={`${props.projectId ?? "all"}/${props.workspace?.id ?? "project"}`}
              {...props}
            />
          </Suspense>
        </SpaceErrorBoundary>
      ) : null}
    </details>
  );
}

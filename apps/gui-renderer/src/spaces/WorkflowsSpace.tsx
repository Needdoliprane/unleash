// SPDX-License-Identifier: Apache-2.0

import { Suspense, useContext, useEffect, useId, useState } from "react";
import { Skeleton } from "../components/Skeleton";
import { SpaceErrorBoundary } from "../components/SpaceErrorBoundary";
import { TimelinePanel } from "../components/TimelinePanel";
import { WorkflowRunPanel } from "../components/WorkflowRunPanel";
import { WorkflowStartChoices } from "../components/workflows/WorkflowStartChoices";
import { ProjectContext } from "../ipc/projectContext";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import type { CommandReceipt, TimelineEventItem, TransportAdapter } from "../ipc/types";
import { AutomationsSpace } from "./lazySpaces";
import { WorkflowDraftsSection } from "./WorkflowDraftsSection";
import { SpaceSubNav, useProjectDirectory } from "./shared";

type WorkflowView = "runs" | "drafts" | "automations" | "timeline";

export function WorkflowsSpace({
  transport,
  initialView = "runs",
  demoMode = false,
  daemonReady = true,
  connectionStatus = "connected",
  totalEvents = 1000,
  laggingCount = 0,
  selectedEventId = null,
  onSelectEvent,
  onApplied,
  onOpenMissions,
  onMutation,
  initialIntent,
  intentRequest,
  sourceRef,
}: {
  transport: TransportAdapter;
  initialView?: WorkflowView;
  demoMode?: boolean;
  daemonReady?: boolean;
  connectionStatus?: "connected" | "daemon non prêt" | "disconnected" | "connecting";
  totalEvents?: number;
  laggingCount?: number | null;
  selectedEventId?: string | null;
  onSelectEvent?: (item: TimelineEventItem) => void;
  onOpenMissions?: () => void;
  onApplied?: (receipt: CommandReceipt) => void;
  onMutation?: () => void;
  initialIntent?: string;
  intentRequest?: number;
  sourceRef?: string;
}) {
  const headingId = useId();
  const [subView, setSubView] = useState<WorkflowView>(initialIntent ? "drafts" : initialView);
  useEffect(() => {
    if (intentRequest) setSubView("drafts");
  }, [intentRequest]);
  const [attempt, setAttempt] = useState(0);
  const localCatalogue = useContext(ProjectContext) === null;
  const navigationTarget = useContext(NavigationTargetContext);
  const { selectedProjectId } = useProjectDirectory(
    transport,
    null,
    attempt,
    localCatalogue && daemonReady && subView !== "runs",
  );
  useEffect(() => {
    if (!navigationTarget) return;
    if (navigationTarget.projectId !== null && navigationTarget.projectId !== selectedProjectId)
      return;
    if (navigationTarget.kind === "run") setSubView("runs");
    if (navigationTarget.kind === "workflow") setSubView("drafts");
  }, [navigationTarget, selectedProjectId]);
  const describe = () => {
    setSubView("drafts");
  };
  const templates = () => {
    setSubView("automations");
  };
  const runs = () => {
    setSubView("runs");
  };

  return (
    <section className="space-stack workflow-space" aria-labelledby={headingId}>
      {subView === "runs" ? (
        <div className="workflow-space-intro">
          <h2 id={headingId}>Workflows</h2>
          <p>Créez une procédure réutilisable ou suivez son exécution.</p>
          <WorkflowStartChoices onIntent={describe} onTemplate={templates} />
        </div>
      ) : (
        <h2 id={headingId} className="sr-only">
          Workflows et procédures
        </h2>
      )}

      <div className="workflow-space-nav">
        <SpaceSubNav
          label="Sous-vues de Workflows"
          activeId={subView}
          onChange={(id) => {
            if (id === "runs" || id === "drafts" || id === "automations" || id === "timeline")
              setSubView(id);
          }}
          items={[
            { id: "runs", label: "Exécutions" },
            { id: "drafts", label: "Brouillons & Validation" },
            { id: "automations", label: "Automatisations" },
            { id: "timeline", label: "Journal" },
          ]}
        />
      </div>

      {subView === "runs" ? (
        <WorkflowRunPanel
          transport={transport}
          daemonReady={daemonReady}
          onMutation={onMutation}
          onPublishWorkflow={describe}
          {...(onOpenMissions ? { onOpenMissions } : {})}
        />
      ) : null}
      {subView === "drafts" ? (
        <WorkflowDraftsSection
          {...(initialIntent !== undefined ? { initialIntent } : {})}
          {...(intentRequest !== undefined ? { intentRequest } : {})}
          {...(sourceRef !== undefined ? { sourceRef } : {})}
          key={selectedProjectId ?? "none"}
          transport={transport}
          projectId={selectedProjectId}
          onNavigateRuns={runs}
          {...(onMutation ? { onMutation } : {})}
        />
      ) : null}
      {subView === "automations" ? (
        <SpaceErrorBoundary spaceLabel="les automatisations" resetKey={selectedProjectId ?? "none"}>
          <Suspense fallback={<Skeleton variant="space" label="Chargement des automatisations…" />}>
            <AutomationsSpace
              key={selectedProjectId ?? "none"}
              transport={transport}
              projectId={selectedProjectId}
              onDescribeWorkflow={describe}
              onApplied={(receipt) => {
                setAttempt((n) => n + 1);
                onApplied?.(receipt);
              }}
              onNavigateWorkflows={runs}
            />
          </Suspense>
        </SpaceErrorBoundary>
      ) : null}
      {subView === "timeline" ? (
        <TimelinePanel
          key={selectedProjectId ?? "none"}
          transport={transport}
          demoMode={demoMode}
          enabled={daemonReady}
          connectionStatus={connectionStatus}
          projectId={selectedProjectId}
          compact
          totalEvents={totalEvents}
          laggingCount={laggingCount}
          selectedEventId={selectedEventId}
          onSelectEvent={(item) => {
            onSelectEvent?.(item);
          }}
          refreshSignal={attempt}
        />
      ) : null}
    </section>
  );
}

// SPDX-License-Identifier: Apache-2.0

import { useContext, useId, useState } from "react";
import { TimelinePanel } from "../components/TimelinePanel";
import { WorkflowRunPanel } from "../components/WorkflowRunPanel";
import { WorkflowStartChoices } from "../components/workflows/WorkflowStartChoices";
import { ProjectContext } from "../ipc/projectContext";
import type { CommandReceipt, TimelineEventItem, TransportAdapter } from "../ipc/types";
import { AutomationsSpace } from "./AutomationsSpace";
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
}) {
  const headingId = useId();
  const [subView, setSubView] = useState<WorkflowView>(initialView);
  const [attempt, setAttempt] = useState(0);
  const localCatalogue = useContext(ProjectContext) === null;
  const { selectedProjectId } = useProjectDirectory(
    transport,
    null,
    attempt,
    localCatalogue && daemonReady && subView !== "runs",
  );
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
          key={selectedProjectId ?? "none"}
          transport={transport}
          projectId={selectedProjectId}
          onNavigateRuns={runs}
          {...(onMutation ? { onMutation } : {})}
        />
      ) : null}
      {subView === "automations" ? (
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

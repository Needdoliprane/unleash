// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { HierarchyPanel } from "../components/HierarchyPanel";
import { decodeDaemonOverview } from "../ipc/connectedProjections";
import type { AgentNode, GuiQueryInput, SpaceId, TransportAdapter } from "../ipc/types";
import { type Reading, useIpcRead } from "../ipc/useIpcRead";
import { AutomationsSpace, type GuidedResumeTarget } from "./AutomationsSpace";
import { OverviewProjectControls, type OverviewFocusRequest } from "./OverviewProjectControls";
import {
  OverviewActivity,
  OverviewSystemDetails,
  decodeDaemonStatusSummary,
  decodeOverviewAlerts,
  decodeOverviewRecovery,
  type DaemonStatusSummary,
} from "./OverviewSignals";
import { SPACE_DEFINITIONS } from "./registry";
import { ParityOperationDrawer, useProjectDirectory } from "./shared";
import "./orchestrationSpaces.css";

export { decodeDaemonStatusSummary } from "./OverviewSignals";
export type { DaemonStatusSummary } from "./OverviewSignals";

const GLOBAL_REQUEST: GuiQueryInput = { project_id: null, payload: {} };

export function OverviewSpace({
  transport,
  daemonStatus,
  onNavigateSpace,
  onOpenApprovals,
  autoLoad = true,
  focusRequest = null,
  refreshSignal = 0,
  onRefresh,
  onMutation,
  demoAgents,
}: {
  transport: TransportAdapter;
  daemonStatus?: Reading<DaemonStatusSummary>;
  onNavigateSpace: (spaceId: SpaceId | "chat") => void;
  onOpenApprovals?: () => void;
  autoLoad?: boolean;
  focusRequest?: OverviewFocusRequest | null;
  refreshSignal?: number;
  onRefresh?: () => void;
  onMutation?: () => void;
  demoAgents?: readonly AgentNode[];
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [loadedExplicitly, setLoadedExplicitly] = useState(false);
  const [showGuidedSetup, setShowGuidedSetup] = useState(false);
  const [resumeDraftTarget, setResumeDraftTarget] = useState<GuidedResumeTarget | null>(null);
  const guidedHeadingRef = useRef<HTMLHeadingElement | null>(null);
  const resumeNonce = useRef(0);

  const isLoaded = loadedExplicitly || autoLoad;
  const effectiveAttempt = attempt + refreshSignal;
  const projectsDir = useProjectDirectory(transport, null, effectiveAttempt, isLoaded);
  const projectId = projectsDir.selectedProjectId;
  // Global totals and the durable draft inbox remain visible across the project directory.
  const global = isLoaded ? GLOBAL_REQUEST : null;
  const scopedRequest = useMemo<GuiQueryInput | null>(
    () => (isLoaded ? { project_id: projectId, payload: {} } : null),
    [isLoaded, projectId],
  );
  const internalDaemonRead = useIpcRead(
    transport,
    "GetDaemonStatus",
    daemonStatus ? null : GLOBAL_REQUEST,
    decodeDaemonStatusSummary,
    effectiveAttempt,
  );
  const overviewRead = useIpcRead(
    transport,
    "GetOverview",
    global,
    decodeDaemonOverview,
    effectiveAttempt,
  );
  const alertsRead = useIpcRead(
    transport,
    "ListAlerts",
    scopedRequest,
    decodeOverviewAlerts,
    effectiveAttempt,
  );
  const recoveryRead = useIpcRead(
    transport,
    "InspectRecovery",
    global,
    decodeOverviewRecovery,
    effectiveAttempt,
  );

  const refresh = useCallback(() => {
    setLoadedExplicitly(true);
    setAttempt((previous) => previous + 1);
    onRefresh?.();
  }, [onRefresh]);
  const displayedOverview =
    overviewRead.state === "ready" ? overviewRead.data : (overviewRead.previousData ?? null);
  const counterError = overviewRead.state === "error" || projectsDir.projectsRead.state === "error";
  const countersStale =
    displayedOverview !== null &&
    (overviewRead.state !== "ready" || projectsDir.projectsRead.state === "error");
  const stats = displayedOverview
    ? [
        { label: "Projets", value: displayedOverview.projectsCount },
        { label: "Objectifs actifs", value: displayedOverview.activeGoalsCount },
        { label: "Missions actives", value: displayedOverview.activeMissionsCount },
        { label: "Exécutions non terminées", value: displayedOverview.activeRunsCount },
      ]
    : [];

  return (
    <section
      className="panel-card space-panel space-stack orchestration-space overview-space"
      aria-labelledby={headingId}
    >
      <div className="panel-header orchestration-header">
        <h2 id={headingId} className="panel-title">
          Vue d’ensemble
        </h2>
        <Button className="control-button" onPress={refresh}>
          {isLoaded ? "Actualiser la vue" : "Charger la vue"}
        </Button>
      </div>
      <div className="overview-start">
        <div>
          <h3>Que voulez-vous faire&nbsp;?</h3>
          {projectsDir.selectedProject ? (
            <p className="space-muted">{projectsDir.selectedProject.name}</p>
          ) : null}
        </div>
        <div className="space-actions">
          <Button
            className="control-button control-button-primary"
            onPress={() => {
              onNavigateSpace("chat");
            }}
          >
            Poser une question
          </Button>
          <Button
            className="control-button"
            aria-expanded={showGuidedSetup}
            onPress={() => {
              if (!showGuidedSetup) setResumeDraftTarget(null);
              setShowGuidedSetup((open) => !open);
            }}
          >
            {showGuidedSetup ? "Fermer la préparation" : "Préparer une automatisation"}
          </Button>
        </div>
      </div>

      {showGuidedSetup ? (
        <AutomationsSpace
          transport={transport}
          projectId={projectId}
          showParityDrawer={false}
          embeddedInOverview
          autoFocusHeading
          headingRef={guidedHeadingRef}
          resumeDraft={resumeDraftTarget}
          onDraftChanged={() => {
            setAttempt((previous) => previous + 1);
          }}
          onApplied={() => {
            refresh();
            onMutation?.();
          }}
          onNavigateWorkflows={() => {
            onNavigateSpace("workflows");
          }}
        />
      ) : null}

      {isLoaded ? (
        <>
          {displayedOverview ? (
            <section aria-label="Indicateurs de tous les projets">
              <h3>En un coup d’œil</h3>
              <dl className="overview-stats" data-testid="overview-daemon-counters">
                {stats.map((item) => (
                  <div key={item.label}>
                    <dt>{item.label}</dt>
                    <dd>{item.value}</dd>
                  </div>
                ))}
              </dl>
              {countersStale ? (
                <p className="space-muted" role="status">
                  Derniers compteurs lus · périmés
                </p>
              ) : null}
            </section>
          ) : !counterError ? (
            <p className="space-muted" role="status">
              Chargement des indicateurs…
            </p>
          ) : null}
          {counterError ? (
            <div className="space-error-box" role="alert">
              <span>Compteurs indisponibles</span>
              <Button className="control-button" onPress={refresh}>
                Réessayer
              </Button>
            </div>
          ) : null}

          <OverviewActivity
            overview={displayedOverview}
            alerts={alertsRead}
            recovery={recoveryRead}
            projects={projectsDir.projects}
            projectId={projectId}
            refresh={refresh}
            onReviewApprovals={
              onOpenApprovals ??
              (() => {
                onNavigateSpace("settings");
              })
            }
            onOpenActivity={() => {
              onNavigateSpace("activity");
            }}
            onResumeDraft={(draft) => {
              if (draft.projectId) projectsDir.setSelectedProjectId(draft.projectId);
              resumeNonce.current += 1;
              setResumeDraftTarget({
                draftId: draft.draftId,
                name: draft.name,
                templateVersionId: draft.templateVersionId,
                revision: draft.revision,
                state: draft.state,
                nonce: resumeNonce.current,
              });
              setShowGuidedSetup(true);
            }}
          />
        </>
      ) : null}

      <HierarchyPanel
        transport={transport}
        projectId={projectId}
        enabled={isLoaded}
        attempt={effectiveAttempt}
        onRefresh={refresh}
        onOpenActivity={() => {
          onNavigateSpace("activity");
        }}
        {...(demoAgents ? { demoAgents } : {})}
      />
      <OverviewProjectControls
        transport={transport}
        projectsDir={projectsDir}
        effectiveAttempt={effectiveAttempt}
        isLoaded={isLoaded}
        focusRequest={focusRequest}
        refresh={refresh}
        onMutation={onMutation}
      />
      <OverviewSystemDetails
        daemon={daemonStatus ?? internalDaemonRead}
        overview={displayedOverview}
        refresh={refresh}
      />
      <details className="orchestration-disclosure">
        <summary>Raccourcis des espaces</summary>
        <div className="space-shortcuts space-mt-2">
          {SPACE_DEFINITIONS.filter((space) => space.id !== "overview").map((space) => (
            <Button
              key={space.id}
              className="control-button"
              onPress={() => {
                onNavigateSpace(space.id);
              }}
            >
              {space.label} · {space.shortcut}
            </Button>
          ))}
        </div>
      </details>
      <ParityOperationDrawer spaceId="overview" transport={transport} projectId={projectId} />
    </section>
  );
}

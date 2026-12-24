// SPDX-License-Identifier: Apache-2.0

import { Suspense, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { HierarchyPanel } from "../components/HierarchyPanel";
import { Icon } from "../components/Icons";
import { ShellIcon } from "../components/ShellIcon";
import { Skeleton } from "../components/Skeleton";
import { SpaceErrorBoundary } from "../components/SpaceErrorBoundary";
import { CapacityGaugeChart } from "../components/charts/CapacityGaugeChart";
import { OverviewActivityChart } from "../components/charts/OverviewActivityChart";
import type { GuidedResumeTarget } from "../components/workflows/guidedSetupViews";
import { navigationTargetFromEvent, type NavigationTarget } from "../ipc/navigationTarget";
import { useRuntimeContext } from "../ipc/runtimeContext";
import { decodeDaemonOverview } from "../ipc/connectedProjections";
import {
  isProfileDetailQualified,
  profileDetail,
  profilePage,
  type ProviderProfileRow,
} from "../ipc/providerProfileViews";
import type { AgentNode, GuiQueryInput, SpaceId, TransportAdapter } from "../ipc/types";
import { type Reading, useIpcRead } from "../ipc/useIpcRead";
import { AutomationsSpace } from "./lazySpaces";
import { OverviewProjectControls, type OverviewFocusRequest } from "./OverviewProjectControls";
import { OverviewResume } from "./OverviewResume";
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
const EMPTY_QUALIFIED_REFS: ReadonlySet<string> = new Set();

function decodeOverviewProfiles(value: unknown) {
  return profilePage(value).profiles;
}

export function OverviewSpace({
  transport,
  daemonStatus,
  onNavigateSpace,
  onConfigureModel,
  onOpenApprovals,
  autoLoad = true,
  focusRequest = null,
  refreshSignal = 0,
  onRefresh,
  onMutation,
  demoAgents,
  onOpenTarget,
  onCreateAgent,
}: {
  transport: TransportAdapter;
  daemonStatus?: Reading<DaemonStatusSummary>;
  onNavigateSpace: (spaceId: SpaceId | "chat") => void;
  onConfigureModel?: () => void;
  onOpenApprovals?: () => void;
  autoLoad?: boolean;
  focusRequest?: OverviewFocusRequest | null;
  refreshSignal?: number;
  onRefresh?: () => void;
  onMutation?: () => void;
  demoAgents?: readonly AgentNode[];
  onOpenTarget?: (target: NavigationTarget) => void;
  onCreateAgent?: (level?: AgentNode["level"]) => void;
}) {
  const headingId = useId();
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const [attempt, setAttempt] = useState(0);
  const [loadedExplicitly, setLoadedExplicitly] = useState(false);
  const [showGuidedSetup, setShowGuidedSetup] = useState(false);
  const [resumeDraftTarget, setResumeDraftTarget] = useState<GuidedResumeTarget | null>(null);
  const [internalFocusReq, setInternalFocusReq] = useState<OverviewFocusRequest | null>(null);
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
  const profilesRequest = useMemo<GuiQueryInput | null>(
    () => (isLoaded ? { project_id: null, payload: { limit: 50, after_profile_id: null } } : null),
    [isLoaded],
  );
  const projectProfilesRequest = useMemo<GuiQueryInput | null>(
    () =>
      isLoaded && projectId !== null
        ? { project_id: projectId, payload: { limit: 50, after_profile_id: null } }
        : null,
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
  const profilesRead = useIpcRead(
    transport,
    "ListProviderProfiles",
    profilesRequest,
    decodeOverviewProfiles,
    effectiveAttempt,
  );
  const projectProfilesRead = useIpcRead(
    transport,
    "ListProviderProfiles",
    projectProfilesRequest,
    decodeOverviewProfiles,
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
  const hasProjects =
    projectsDir.projects.length > 0 ||
    (displayedOverview !== null && displayedOverview.projectsCount > 0);
  const projectsKnownEmpty =
    (projectsDir.projectsRead.state === "ready" && projectsDir.projects.length === 0) ||
    (displayedOverview !== null && displayedOverview.projectsCount === 0);
  const userProfilesData =
    profilesRead.state === "ready" ? profilesRead.data : (profilesRead.previousData ?? null);
  const projectProfilesData =
    projectProfilesRead.state === "ready"
      ? projectProfilesRead.data
      : (projectProfilesRead.previousData ?? null);
  const scopedProfiles = useMemo(() => {
    if (userProfilesData === null && projectProfilesData === null) {
      return null;
    }
    const merged = new Map<
      string,
      { readonly profile: ProviderProfileRow; readonly scope: string | null }
    >();
    for (const profile of userProfilesData ?? []) {
      merged.set(`${profile.id}@${String(profile.version)}`, { profile, scope: null });
    }
    for (const profile of projectProfilesData ?? []) {
      merged.set(`${profile.id}@${String(profile.version)}`, { profile, scope: projectId });
    }
    return [...merged.values()];
  }, [projectId, projectProfilesData, userProfilesData]);
  const profilesData = useMemo(
    () => (scopedProfiles ? scopedProfiles.map((entry) => entry.profile) : null),
    [scopedProfiles],
  );
  const [observedQualifiedRefs, setObservedQualifiedRefs] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const hasDirectlyQualifiedModel =
    profilesData !== null &&
    profilesData.some(
      (profile) => profile.qualification === "qualified" || profile.qualification === "ready",
    );
  const pendingProbeSignature = useMemo(
    () =>
      scopedProfiles && !hasDirectlyQualifiedModel
        ? scopedProfiles
            .filter(
              ({ profile }) =>
                profile.qualification !== "qualified" && profile.qualification !== "ready",
            )
            .slice(0, 3)
            .map(
              ({ profile, scope }) =>
                `${scope ?? "user"}:${profile.id}:${String(profile.version)}:${profile.reference}`,
            )
            .join("|")
        : "",
    [hasDirectlyQualifiedModel, scopedProfiles],
  );
  useEffect(() => {
    if (
      !isLoaded ||
      !scopedProfiles ||
      hasDirectlyQualifiedModel ||
      pendingProbeSignature.length === 0
    ) {
      return;
    }
    // AUD-P5-UNLEASH-023 : borner la vérification aux 3 premiers profils non qualifiés
    // et ne déclencher aucun appel GetProviderProfile dès qu'un profil qualifié est déjà connu.
    const pendingEntries = scopedProfiles
      .filter(
        ({ profile }) => profile.qualification !== "qualified" && profile.qualification !== "ready",
      )
      .slice(0, 3);
    let cancelled = false;
    void Promise.allSettled(
      pendingEntries.map(async ({ profile, scope }) => {
        const response = await transport.executeQuery("GetProviderProfile", {
          project_id: scope,
          payload: { profile_id: profile.id, profile_version: profile.version },
        });
        return isProfileDetailQualified(profileDetail(response.result)) ? profile.reference : null;
      }),
    ).then((results) => {
      if (cancelled) return;
      const next = new Set<string>();
      for (const item of results) {
        if (item.status === "fulfilled" && item.value !== null) {
          next.add(item.value);
        }
      }
      setObservedQualifiedRefs(next);
    });
    return () => {
      cancelled = true;
    };
  }, [
    effectiveAttempt,
    hasDirectlyQualifiedModel,
    isLoaded,
    pendingProbeSignature,
    scopedProfiles,
    transport,
  ]);
  const effectiveObservedRefs =
    !isLoaded || !scopedProfiles || pendingProbeSignature.length === 0
      ? EMPTY_QUALIFIED_REFS
      : observedQualifiedRefs;
  const isOverviewProfileQualified = useCallback(
    (profile: ProviderProfileRow) =>
      profile.qualification === "qualified" ||
      profile.qualification === "ready" ||
      effectiveObservedRefs.has(profile.reference),
    [effectiveObservedRefs],
  );
  const hasQualifiedModel = profilesData !== null && profilesData.some(isOverviewProfileQualified);
  const modelsKnownUnconfigured = profilesData !== null && !hasQualifiedModel;
  const showQuickstart = isLoaded && (projectsKnownEmpty || modelsKnownUnconfigured);
  const effectiveFocusRequest =
    internalFocusReq && (!focusRequest || internalFocusReq.nonce >= focusRequest.nonce)
      ? internalFocusReq
      : focusRequest;
  const effectiveDaemon = daemonStatus ?? internalDaemonRead;
  const effectiveDaemonData =
    effectiveDaemon.state === "ready"
      ? effectiveDaemon.data
      : (effectiveDaemon.previousData ?? null);
  const qualifiedModelsCount =
    profilesData !== null ? profilesData.filter(isOverviewProfileQualified).length : 0;
  const totalModelsCount = profilesData?.length ?? 0;
  const configuredPoolLimit =
    displayedOverview?.configuredLimit ?? effectiveDaemonData?.configuredLimit ?? 5;
  const hardPoolLimit = displayedOverview?.hardMaxLimit ?? effectiveDaemonData?.hardMaxLimit ?? 50;
  const activePoolSlots =
    displayedOverview?.activeSlots ?? effectiveDaemonData?.activeSlots ?? null;
  const controlReserveSlots = effectiveDaemonData?.controlReserve ?? null;

  const stats = displayedOverview
    ? [
        {
          label: "Projets",
          value: displayedOverview.projectsCount,
          kind: "project" as const,
          icon: "workspaces" as const,
        },
        {
          label: "Objectifs actifs",
          value: displayedOverview.activeGoalsCount,
          kind: "goal" as const,
          icon: "overview" as const,
        },
        {
          label: "Missions actives",
          value: displayedOverview.activeMissionsCount,
          kind: "mission" as const,
          icon: "conversations" as const,
        },
        {
          label: "Exécutions non terminées",
          value: displayedOverview.activeRunsCount,
          kind: "run" as const,
          icon: "workflows" as const,
        },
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
      {showQuickstart ? (
        <section className="overview-quickstart" aria-label="Démarrer en 3 étapes">
          <div className="overview-quickstart-header">
            <h3>Démarrer en 3 étapes</h3>
            <span className="space-muted">Mise en route guidée</span>
          </div>
          <ol className="overview-quickstart-steps">
            <li className="overview-quickstart-step" data-done={hasQualifiedModel}>
              <div>
                <div className="overview-quickstart-step-head">
                  <span className="overview-quickstart-index" aria-hidden="true">
                    {hasQualifiedModel ? <Icon name="check" /> : "1"}
                  </span>
                  <strong>Modèle IA</strong>
                </div>
                <p>
                  {hasQualifiedModel
                    ? "Un modèle qualifié est prêt."
                    : "Ajoutez et qualifiez un modèle local ou cloud."}
                </p>
              </div>
              <Button
                className="control-button"
                onPress={() => {
                  if (onConfigureModel) {
                    onConfigureModel();
                  } else {
                    onNavigateSpace("settings");
                  }
                }}
              >
                Configurer un modèle IA
              </Button>
            </li>
            <li className="overview-quickstart-step" data-done={hasProjects}>
              <div>
                <div className="overview-quickstart-step-head">
                  <span className="overview-quickstart-index" aria-hidden="true">
                    {hasProjects ? <Icon name="check" /> : "2"}
                  </span>
                  <strong>Projet</strong>
                </div>
                <p>
                  {hasProjects
                    ? "Un projet actif est disponible."
                    : "Créez votre premier espace de travail."}
                </p>
              </div>
              <Button
                className="control-button"
                isDisabled={readOnlySession}
                onPress={() => {
                  if (!readOnlySession) {
                    setInternalFocusReq({ target: "create_project", nonce: Date.now() });
                  }
                }}
              >
                Créer un projet
              </Button>
            </li>
            <li className="overview-quickstart-step" data-done={false}>
              <div>
                <div className="overview-quickstart-step-head">
                  <span className="overview-quickstart-index" aria-hidden="true">
                    3
                  </span>
                  <strong>Première action</strong>
                </div>
                <p>Interrogez un assistant ou lancez une procédure reproductible.</p>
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
                <Button
                  className="control-button"
                  onPress={() => {
                    onNavigateSpace("workspaces");
                  }}
                >
                  Diff Git
                </Button>
                <Button
                  className="control-button"
                  onPress={() => {
                    onNavigateSpace("activity");
                  }}
                >
                  Terminal
                </Button>
              </div>
            </li>
          </ol>
        </section>
      ) : (
        <div className="overview-start">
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
            <Button
              className="control-button"
              onPress={() => {
                onNavigateSpace("workspaces");
              }}
            >
              Diff Git
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                onNavigateSpace("activity");
              }}
            >
              Terminal
            </Button>
          </div>
        </div>
      )}

      {showGuidedSetup ? (
        <SpaceErrorBoundary
          spaceLabel="l’assistant d’automatisation"
          resetKey={`${projectId ?? "all"}/${resumeDraftTarget?.draftId ?? "new"}`}
        >
          <Suspense
            fallback={
              <Skeleton variant="space" label="Chargement de l’assistant d’automatisation…" />
            }
          >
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
          </Suspense>
        </SpaceErrorBoundary>
      ) : null}

      {isLoaded ? (
        <>
          {displayedOverview ? (
            <section aria-label="Indicateurs de tous les projets">
              <h3>En un coup d’œil</h3>
              <dl className="overview-stats" data-testid="overview-daemon-counters">
                {stats.map((item) => (
                  <div key={item.label} className="overview-stat-action">
                    <dt>
                      <ShellIcon name={item.icon} />
                      {item.label}
                    </dt>
                    <dd>
                      <button
                        type="button"
                        aria-label={`Voir ${item.label.toLowerCase()} · ${String(item.value)}`}
                        onClick={() => {
                          if (onOpenTarget)
                            onOpenTarget({
                              kind: item.kind,
                              projectId: null,
                              ...(item.kind !== "project" ? { filter: "active" as const } : {}),
                              nonce: Date.now(),
                            });
                          else
                            onNavigateSpace(
                              item.kind === "run"
                                ? "workflows"
                                : item.kind === "mission"
                                  ? "conversations"
                                  : "overview",
                            );
                        }}
                      >
                        {item.value}
                      </button>
                    </dd>
                  </div>
                ))}
              </dl>
              {countersStale ? (
                <p className="space-muted" role="status">
                  Derniers compteurs lus · périmés
                </p>
              ) : null}
              <div className="ui-analytics-grid" aria-label="Visualisations d’activité et capacité">
                <OverviewActivityChart
                  data={[
                    { label: "Projets", count: displayedOverview.projectsCount, tone: "primary" },
                    {
                      label: "Objectifs",
                      count: displayedOverview.activeGoalsCount,
                      tone: "indigo",
                    },
                    {
                      label: "Missions",
                      count: displayedOverview.activeMissionsCount,
                      tone: "success",
                    },
                    {
                      label: "Exécutions",
                      count: displayedOverview.activeRunsCount,
                      tone: "amber",
                    },
                  ]}
                  qualifiedModels={qualifiedModelsCount}
                  totalModels={totalModelsCount}
                />
                <CapacityGaugeChart
                  activeSlots={activePoolSlots}
                  configuredLimit={configuredPoolLimit}
                  hardMaxLimit={hardPoolLimit}
                  controlReservedUnits={controlReserveSlots}
                  compact
                />
              </div>
            </section>
          ) : !counterError ? (
            <Skeleton variant="inline" label="Chargement des indicateurs…" />
          ) : null}
          {counterError ? (
            <div className="space-error-box" role="alert">
              <span>Compteurs indisponibles</span>
              <Button className="control-button" onPress={refresh}>
                Réessayer
              </Button>
            </div>
          ) : null}
          {onOpenTarget ? (
            <OverviewResume
              transport={transport}
              projectId={projectId}
              projectName={projectsDir.selectedProject?.name ?? null}
              enabled={isLoaded}
              attempt={effectiveAttempt}
              onOpenTarget={onOpenTarget}
            />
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
        showRefresh={false}
        compactEmpty
        compactOrganization
        onCreateAgent={
          onCreateAgent ??
          (() => {
            onNavigateSpace("agents");
          })
        }
        {...(onOpenTarget
          ? {
              onOpenRelated: (item) => {
                onOpenTarget(navigationTargetFromEvent(item, Date.now()));
              },
            }
          : {})}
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
        focusRequest={effectiveFocusRequest}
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

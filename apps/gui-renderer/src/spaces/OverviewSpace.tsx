// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import {
  decodeConnectedGoals,
  decodeDaemonOverview,
  type ConnectedGoalSummary,
} from "../ipc/connectedProjections";
import type { GuiQueryInput, SpaceId, TransportAdapter } from "../ipc/types";
import { type Reading, useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { AutomationsSpace, type GuidedResumeTarget } from "./AutomationsSpace";
import { SPACE_DEFINITIONS } from "./registry";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  formatEnumLabel,
  readOptionalNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

export type DaemonStatusSummary = {
  readonly mode: string;
  readonly authorityGeneration: string | null;
  readonly activeSlots: number | null;
  readonly configuredLimit: number | null;
  readonly hardMaxLimit: number | null;
  readonly controlReserve: number | null;
  readonly resyncState: string;
};

export function decodeDaemonStatusSummary(value: unknown): DaemonStatusSummary {
  const obj = asRecord(value);
  const mode = readString(obj, "mode");
  if (!mode) {
    throw new Error("Mode du daemon absent de la réponse IPC");
  }
  const poolObj = asOptionalRecord(obj.pool);
  return {
    mode,
    authorityGeneration: readOptionalString(obj, "authority_generation"),
    activeSlots: poolObj
      ? readOptionalNumber(poolObj, "active_slots")
      : readOptionalNumber(obj, "active_slots"),
    configuredLimit: poolObj
      ? readOptionalNumber(poolObj, "configured_limit")
      : readOptionalNumber(obj, "configured_limit"),
    hardMaxLimit: poolObj
      ? readOptionalNumber(poolObj, "hard_max_limit")
      : readOptionalNumber(obj, "hard_max_limit"),
    controlReserve: poolObj
      ? readOptionalNumber(poolObj, "control_reserve")
      : readOptionalNumber(obj, "control_reserve"),
    resyncState: readOptionalString(obj, "resync_state") ?? "non renseigné",
  };
}

function decodeAlerts(value: unknown) {
  return decodeRecordList(value, ["alerts", "items"]).map((rec, idx) => ({
    id: readString(rec, "alert_id", `alert-${String(idx)}`),
    severity: readString(rec, "severity", "info"),
    message: readString(rec, "message", readString(rec, "title", "Alerte")),
  }));
}

type OverviewApprovalRow = {
  readonly actionId: string;
  readonly projectId: string | null;
  readonly scopeKey: string;
  readonly classification: string;
  readonly approvalScope: string | null;
  readonly reason: string;
  readonly state: string;
};

type OverviewUnknownRow = {
  readonly actionId: string;
  readonly runId: string | null;
  readonly reason: string;
  readonly classification: string;
};

type OverviewRecoveryData = {
  readonly approvals: OverviewApprovalRow[];
  readonly unknownActions: OverviewUnknownRow[];
  readonly blockedRuns: string[];
};

function decodeOverviewRecovery(value: unknown): OverviewRecoveryData {
  const obj = asOptionalRecord(value);
  const blockedRuns = Array.isArray(obj?.blocked_runs)
    ? obj.blocked_runs.filter((id): id is string => typeof id === "string" && id.length > 0)
    : [];
  const approvals: OverviewApprovalRow[] = [];
  const unknownActions: OverviewUnknownRow[] = [];

  for (const rec of decodeRecordList(value, ["items", "pending_unknown_actions"])) {
    const actionId = readOptionalString(rec, "action_id");
    const state = readString(rec, "state", "");
    if (!actionId) {
      continue;
    }
    if (state === "approval_required") {
      approvals.push({
        actionId,
        projectId: readOptionalString(rec, "project_id"),
        scopeKey: readString(rec, "scope_key", "external_effect"),
        classification: readString(rec, "classification", "external_effect"),
        approvalScope: readOptionalString(rec, "approval_scope"),
        reason: readString(rec, "reason", "Approbation humaine requise"),
        state,
      });
    } else if (state === "outcome_unknown") {
      unknownActions.push({
        actionId,
        runId: readOptionalString(rec, "run_id"),
        reason: readString(rec, "reason", "Issue externe incertaine"),
        classification: readString(rec, "classification", "external_effect"),
      });
    }
  }
  return { approvals, unknownActions, blockedRuns };
}

export function OverviewSpace({
  transport,
  daemonStatus: externalDaemonStatus,
  onNavigateSpace,
  onOpenApprovals,
  autoLoad = true,
  focusRequest = null,
  refreshSignal = 0,
  onRefresh,
  onMutation,
}: {
  transport: TransportAdapter;
  daemonStatus?: Reading<DaemonStatusSummary>;
  onNavigateSpace: (spaceId: SpaceId) => void;
  onOpenApprovals?: () => void;
  autoLoad?: boolean;
  focusRequest?: { readonly target: "create_project"; readonly nonce: number } | null;
  refreshSignal?: number;
  onRefresh?: () => void;
  onMutation?: () => void;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const effectiveAttempt = attempt + refreshSignal;
  const [loadedExplicitly, setLoadedExplicitly] = useState(autoLoad);
  const [showGuidedSetup, setShowGuidedSetup] = useState(false);
  const [resumeDraftTarget, setResumeDraftTarget] = useState<GuidedResumeTarget | null>(null);
  const [projectName, setProjectName] = useState("");
  const [goalTitle, setGoalTitle] = useState("");
  const [showInlineRevise, setShowInlineRevise] = useState(false);
  const [selectedGoalId, setSelectedGoalId] = useState<string | null>(null);
  const [editProjectName, setEditProjectName] = useState("");
  const [editProjectDesc, setEditProjectDesc] = useState("");
  const [editProjectWeight, setEditProjectWeight] = useState(1);
  const [dirtyProjectFields, setDirtyProjectFields] = useState<{
    name: boolean;
    description: boolean;
    weight: boolean;
  }>({ name: false, description: false, weight: false });
  const [editGoalDefRef, setEditGoalDefRef] = useState("");
  const [editGoalPolicy, setEditGoalPolicy] = useState<"mechanical" | "human" | "owner_agent">(
    "human",
  );
  const [dirtyGoalFields, setDirtyGoalFields] = useState<{
    definitionRef: boolean;
    completionPolicy: boolean;
  }>({ definitionRef: false, completionPolicy: false });
  const [editGoalReason, setEditGoalReason] = useState("Révision depuis Vue d'ensemble");
  const [conflictTarget, setConflictTarget] = useState<"project" | "goal" | null>(null);
  const [remoteProjectNotice, setRemoteProjectNotice] = useState<string | null>(null);
  const [remoteGoalNotice, setRemoteGoalNotice] = useState<string | null>(null);

  const guidedHeadingRef = useRef<HTMLHeadingElement | null>(null);
  const createProjectInputRef = useRef<HTMLInputElement | null>(null);
  const resumeNonceRef = useRef(0);
  const syncedProjectRef = useRef<{
    id: string;
    revision: number;
    name: string;
    description: string;
    weight: number;
  } | null>(null);
  const syncedGoalRef = useRef<{
    goalId: string;
    revision: number;
    definitionRef: string;
    completionPolicy: string;
  } | null>(null);

  const isLoaded = loadedExplicitly || autoLoad;

  useEffect(() => {
    if (focusRequest?.target === "create_project") {
      const input = createProjectInputRef.current;
      if (input) {
        input.focus();
        if (typeof input.scrollIntoView === "function") {
          input.scrollIntoView({ block: "center" });
        }
      }
    }
  }, [focusRequest]);

  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const internalDaemonRead = useIpcRead(
    transport,
    "GetDaemonStatus",
    externalDaemonStatus ? null : emptyReq,
    decodeDaemonStatusSummary,
    effectiveAttempt,
  );
  const daemonRead = externalDaemonStatus ?? internalDaemonRead;

  const projectsDir = useProjectDirectory(transport, null, effectiveAttempt, isLoaded);
  const selectedProject = projectsDir.selectedProject;
  const goalsReq = useMemo<GuiQueryInput | null>(
    () =>
      isLoaded && projectsDir.selectedProjectId
        ? { project_id: projectsDir.selectedProjectId, payload: {} }
        : null,
    [isLoaded, projectsDir.selectedProjectId],
  );
  const overviewRead = useIpcRead(
    transport,
    "GetOverview",
    isLoaded ? emptyReq : null,
    decodeDaemonOverview,
    effectiveAttempt,
  );
  const alertsRead = useIpcRead(
    transport,
    "ListAlerts",
    isLoaded ? emptyReq : null,
    decodeAlerts,
    effectiveAttempt,
  );
  const goalsRead = useIpcRead(
    transport,
    "ListGoals",
    goalsReq,
    decodeConnectedGoals,
    effectiveAttempt,
  );
  const approvalsRead = useIpcRead(
    transport,
    "InspectRecovery",
    isLoaded ? emptyReq : null,
    decodeOverviewRecovery,
    effectiveAttempt,
  );

  const goals = useMemo<readonly ConnectedGoalSummary[]>(() => {
    const raw = goalsRead.state === "ready" ? goalsRead.data : (goalsRead.previousData ?? []);
    if (!projectsDir.selectedProjectId) {
      return raw;
    }
    return raw.filter((g) => !g.projectId || g.projectId === projectsDir.selectedProjectId);
  }, [goalsRead, projectsDir.selectedProjectId]);
  const selectedGoal = useMemo(
    () =>
      (selectedGoalId ? goals.find((g) => g.goalId === selectedGoalId) : undefined) ??
      goals[0] ??
      null,
    [goals, selectedGoalId],
  );

  const refresh = useCallback(() => {
    setLoadedExplicitly(true);
    setAttempt((n) => n + 1);
    onRefresh?.();
  }, [onRefresh]);

  const cmd = useSpaceCommand(
    transport,
    (operation) => {
      if (operation === "ReviseProject") {
        setConflictTarget(null);
        setDirtyProjectFields({ name: false, description: false, weight: false });
        setRemoteProjectNotice(null);
      } else if (operation === "ReviseGoal") {
        setConflictTarget(null);
        setDirtyGoalFields({ definitionRef: false, completionPolicy: false });
        setRemoteGoalNotice(null);
      }
      refresh();
      onMutation?.();
    },
    (operation, details) => {
      if (operation === "ReviseProject") {
        setConflictTarget("project");
        if (details.code === "RevisionConflict") {
          refresh();
        }
      } else if (operation === "ReviseGoal") {
        setConflictTarget("goal");
        if (details.code === "RevisionConflict") {
          refresh();
        }
      }
    },
  );

  const syncProjectFormFields = useCallback((proj: typeof selectedProject) => {
    syncedProjectRef.current = proj
      ? {
          id: proj.id,
          revision: proj.revision,
          name: proj.name,
          description: proj.description,
          weight: proj.weight || 1,
        }
      : null;
    setEditProjectName(proj?.name ?? "");
    setEditProjectDesc(proj?.description ?? "");
    setEditProjectWeight(proj ? proj.weight || 1 : 1);
    setDirtyProjectFields({ name: false, description: false, weight: false });
    setRemoteProjectNotice(null);
  }, []);

  const syncGoalFormFields = useCallback((goal: ConnectedGoalSummary | null) => {
    const policy =
      goal && (goal.completionPolicy === "mechanical" || goal.completionPolicy === "owner_agent")
        ? goal.completionPolicy
        : "human";
    syncedGoalRef.current = goal
      ? {
          goalId: goal.goalId,
          revision: goal.revision,
          definitionRef: goal.definitionRef,
          completionPolicy: policy,
        }
      : null;
    setEditGoalDefRef(goal?.definitionRef ?? "");
    setEditGoalPolicy(policy);
    setDirtyGoalFields({ definitionRef: false, completionPolicy: false });
    setRemoteGoalNotice(null);
  }, []);

  const openInlineRevise = useCallback(() => {
    syncProjectFormFields(selectedProject);
    syncGoalFormFields(selectedGoal);
    setConflictTarget(null);
    setShowInlineRevise(true);
  }, [selectedGoal, selectedProject, syncGoalFormFields, syncProjectFormFields]);

  const activeProjectId = selectedProject?.id ?? null;
  useEffect(() => {
    if (!showInlineRevise || !isLoaded || !activeProjectId) {
      return;
    }
    let active = true;
    let sub: { close: () => void } | null = null;
    void transport
      .subscribeEvents(
        { project_id: activeProjectId, aggregate_id: null, batch_limit: 10 },
        (notif) => {
          if (active && notif.kind === "events") {
            refresh();
          }
        },
      )
      .then((created) => {
        if (active) {
          sub = created;
        } else {
          created.close();
        }
      })
      .catch(() => {
        // Pas d'abonnement si déconnecté
      });
    return () => {
      active = false;
      sub?.close();
    };
  }, [activeProjectId, isLoaded, refresh, showInlineRevise, transport]);

  useEffect(() => {
    if (!showInlineRevise) {
      return;
    }
    const prevProj = syncedProjectRef.current;
    const nextProjectId = selectedProject?.id ?? null;
    if (nextProjectId !== (prevProj?.id ?? null)) {
      syncProjectFormFields(selectedProject);
      setConflictTarget((prev) => (prev === "project" ? null : prev));
    } else if (
      selectedProject &&
      prevProj &&
      (selectedProject.revision !== prevProj.revision ||
        selectedProject.name !== prevProj.name ||
        selectedProject.description !== prevProj.description ||
        (selectedProject.weight || 1) !== prevProj.weight)
    ) {
      // Fusion champ par champ (`GUI-001` / `A04-016`) : ne jamais écraser les champs modifiés par
      // l'utilisateur, tout en adoptant immédiatement les champs modifiés par un client concurrent.
      if (!dirtyProjectFields.name) {
        setEditProjectName(selectedProject.name);
      }
      if (!dirtyProjectFields.description) {
        setEditProjectDesc(selectedProject.description);
      }
      if (!dirtyProjectFields.weight) {
        setEditProjectWeight(selectedProject.weight || 1);
      }
      syncedProjectRef.current = {
        id: selectedProject.id,
        revision: selectedProject.revision,
        name: selectedProject.name,
        description: selectedProject.description,
        weight: selectedProject.weight || 1,
      };
      if (dirtyProjectFields.name || dirtyProjectFields.description || dirtyProjectFields.weight) {
        setRemoteProjectNotice(
          `Révision distante ${String(selectedProject.revision)} relue : les champs non modifiés localement ont été mis à jour.`,
        );
      }
    }

    const prevGoal = syncedGoalRef.current;
    const nextGoalId = selectedGoal?.goalId ?? null;
    if (nextGoalId !== (prevGoal?.goalId ?? null)) {
      syncGoalFormFields(selectedGoal);
      setConflictTarget((prev) => (prev === "goal" ? null : prev));
    } else if (
      selectedGoal &&
      prevGoal &&
      (selectedGoal.revision !== prevGoal.revision ||
        selectedGoal.definitionRef !== prevGoal.definitionRef ||
        selectedGoal.completionPolicy !== prevGoal.completionPolicy)
    ) {
      if (!dirtyGoalFields.definitionRef) {
        setEditGoalDefRef(selectedGoal.definitionRef);
      }
      if (!dirtyGoalFields.completionPolicy) {
        const nextPolicy =
          selectedGoal.completionPolicy === "mechanical" ||
          selectedGoal.completionPolicy === "owner_agent"
            ? selectedGoal.completionPolicy
            : "human";
        setEditGoalPolicy(nextPolicy);
      }
      syncedGoalRef.current = {
        goalId: selectedGoal.goalId,
        revision: selectedGoal.revision,
        definitionRef: selectedGoal.definitionRef,
        completionPolicy: selectedGoal.completionPolicy,
      };
      if (dirtyGoalFields.definitionRef || dirtyGoalFields.completionPolicy) {
        setRemoteGoalNotice(
          `Révision distante du goal ${String(selectedGoal.revision)} relue : champs non modifiés fusionnés.`,
        );
      }
    }
  }, [
    dirtyGoalFields.completionPolicy,
    dirtyGoalFields.definitionRef,
    dirtyProjectFields.description,
    dirtyProjectFields.name,
    dirtyProjectFields.weight,
    selectedGoal,
    selectedProject,
    showInlineRevise,
    syncGoalFormFields,
    syncProjectFormFields,
  ]);

  const handleCreateProject = async (): Promise<void> => {
    const trimmed = projectName.trim();
    if (!trimmed) {
      return;
    }
    const projectId = newUuid();
    const ok = await cmd.submit("CreateProject", {
      projectId,
      aggregateId: projectId,
      expectedRevision: 0,
      payload: { name: trimmed, weight: 1 },
    });
    if (ok) {
      setProjectName("");
    }
  };

  const handleCreateGoal = async (): Promise<void> => {
    const trimmed = goalTitle.trim();
    const targetProject = projectsDir.selectedProjectId;
    if (!trimmed || !targetProject) {
      return;
    }
    const ok = await cmd.submit("CreateGoal", {
      projectId: targetProject,
      aggregateId: newUuid(),
      expectedRevision: 0,
      payload: {
        title: trimmed,
        completion_policy: "human",
        definition_ref: `goal:${trimmed}`,
      },
    });
    if (ok) {
      setGoalTitle("");
    }
  };

  const displayedOverview =
    overviewRead.state === "ready" ? overviewRead.data : (overviewRead.previousData ?? null);
  const overviewCountersError =
    overviewRead.state === "error" || projectsDir.projectsRead.state === "error";
  const isOverviewStale =
    (overviewRead.state !== "ready" || projectsDir.projectsRead.state === "error") &&
    displayedOverview !== null;
  const recoverySummary =
    approvalsRead.state === "ready"
      ? approvalsRead.data
      : { approvals: [], unknownActions: [], blockedRuns: [] };
  const pendingApprovals = recoverySummary.approvals;
  const unknownActions = recoverySummary.unknownActions;
  const blockedRuns = recoverySummary.blockedRuns;

  return (
    <section className="panel-card space-panel" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2 id={headingId} className="panel-title">
            Vue d&apos;ensemble OVPT Unleash
          </h2>
          <p className="space-subtitle">
            Santé du daemon, admission globale 5/50, approbations, alertes et préparation guidée.
          </p>
        </div>
        <div className="header-meta">
          <Button className="control-button" onPress={refresh}>
            {isLoaded ? "Actualiser la vue" : "Charger l'aperçu IPC"}
          </Button>
          <Button
            className="control-button control-button-primary"
            aria-expanded={showGuidedSetup}
            onPress={() => {
              if (!showGuidedSetup) {
                setResumeDraftTarget(null);
              }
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
          projectId={projectsDir.selectedProjectId}
          showParityDrawer={false}
          embeddedInOverview
          autoFocusHeading
          headingRef={guidedHeadingRef}
          resumeDraft={resumeDraftTarget}
          onDraftChanged={() => {
            setAttempt((n) => n + 1);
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
        <div className="space-grid space-mt-3">
          <section className="space-subcard" aria-label="Tâches et approbations en attente">
            <h3>Tâches, approbations &amp; Brouillons</h3>
            {displayedOverview ? (
              <p className="mono space-muted" data-testid="overview-daemon-counters">
                Projets : {String(displayedOverview.projectsCount)} · Goals actifs :{" "}
                {String(displayedOverview.activeGoalsCount)} · Missions actives :{" "}
                {String(displayedOverview.activeMissionsCount)} · Runs actifs :{" "}
                {String(displayedOverview.activeRunsCount)}
                {isOverviewStale ? " (périmé)" : ""}
              </p>
            ) : null}

            {overviewCountersError ? (
              <div className="space-error-box space-mt-2" role="alert">
                <span>Compteurs indisponibles · Réessayer</span>
                <Button className="control-button" onPress={refresh}>
                  Réessayer
                </Button>
              </div>
            ) : null}

            {displayedOverview ? (
              <>
                {displayedOverview.pendingTasks.length === 0 &&
                displayedOverview.guidedSetupDrafts.length === 0 &&
                pendingApprovals.length === 0 ? (
                  <p className="space-empty-note">
                    Aucune tâche, approbation ou brouillon guidé en attente.
                  </p>
                ) : null}
                {pendingApprovals.length > 0 ? (
                  <ul className="space-list space-mt-2">
                    {pendingApprovals.map((app) => {
                      const projMatch = app.projectId
                        ? projectsDir.projects.find((p) => p.id === app.projectId)
                        : undefined;
                      return (
                        <li key={app.actionId} className="space-list-row">
                          <div>
                            <strong>
                              Action : {app.classification} · Cible :{" "}
                              {projMatch
                                ? `${projMatch.name} (${projMatch.id})`
                                : (app.projectId ?? app.actionId)}
                            </strong>
                            <div className="space-muted">
                              Raison : {app.reason} · Conséquence :{" "}
                              {app.approvalScope ?? app.scopeKey} · Issue : {app.state}
                            </div>
                          </div>
                          <Button
                            className="control-button"
                            onPress={() => {
                              if (onOpenApprovals) {
                                onOpenApprovals();
                              } else {
                                onNavigateSpace("settings");
                              }
                            }}
                          >
                            Examiner
                          </Button>
                        </li>
                      );
                    })}
                  </ul>
                ) : null}
                {displayedOverview.pendingTasks.length > 0 ? (
                  <ul className="space-list space-mt-2">
                    {displayedOverview.pendingTasks.map((task) => (
                      <li key={task.id} className="space-list-row">
                        <span>{task.title}</span>
                        <span className="badge badge-attention">{task.state}</span>
                      </li>
                    ))}
                  </ul>
                ) : null}
                {displayedOverview.guidedSetupDrafts.length > 0 ? (
                  <ul className="space-list space-mt-2" aria-label="Brouillons">
                    {displayedOverview.guidedSetupDrafts.map((draft) => {
                      const draftProj = draft.projectId
                        ? projectsDir.projects.find((p) => p.id === draft.projectId)
                        : undefined;
                      return (
                        <li key={draft.draftId} className="space-list-row">
                          <div>
                            <strong>{draft.name || draft.draftId}</strong>
                            <div className="space-muted">
                              {draftProj ? `${draftProj.name} · ` : ""}
                              rév {String(draft.revision)} · {draft.templateVersionId || "gabarit"}
                            </div>
                          </div>
                          <div className="header-meta">
                            <span className="badge">{draft.state}</span>
                            <Button
                              className="control-button"
                              onPress={() => {
                                if (draft.projectId) {
                                  projectsDir.setSelectedProjectId(draft.projectId);
                                }
                                resumeNonceRef.current += 1;
                                setResumeDraftTarget({
                                  draftId: draft.draftId,
                                  name: draft.name,
                                  templateVersionId: draft.templateVersionId,
                                  revision: draft.revision,
                                  state: draft.state,
                                  nonce: resumeNonceRef.current,
                                });
                                setShowGuidedSetup(true);
                              }}
                            >
                              Reprendre
                            </Button>
                          </div>
                        </li>
                      );
                    })}
                  </ul>
                ) : null}
              </>
            ) : overviewRead.state === "loading" ? (
              <p role="status" className="badge">
                Chargement des données IPC…
              </p>
            ) : null}
          </section>

          <section className="space-subcard" aria-label="Alertes système et métier">
            <h3>Alertes</h3>
            {unknownActions.length > 0 || blockedRuns.length > 0 ? (
              <div
                className="space-error-box space-mb-2"
                role="alert"
                data-testid="overview-blocked-runs-alert"
              >
                <div>
                  <strong>
                    {blockedRuns.length > 0
                      ? `${String(blockedRuns.length)} run(s) bloqué(s)`
                      : "Reprise humaine requise"}{" "}
                    · {String(unknownActions.length)} action(s) en issue inconnue
                  </strong>
                  <div className="space-muted">
                    {blockedRuns.length > 0 ? `Runs : ${blockedRuns.join(", ")} · ` : ""}
                    {unknownActions.map((a) => `${a.reason} (${a.actionId})`).join(" | ")}
                  </div>
                </div>
                <Button
                  className="control-button control-button-primary"
                  onPress={() => {
                    onNavigateSpace("activity");
                  }}
                >
                  Résoudre dans Activité
                </Button>
              </div>
            ) : null}
            <QueryStateView
              reading={alertsRead}
              emptyCheck={(items) =>
                items.length === 0 && unknownActions.length === 0 && blockedRuns.length === 0
              }
              emptyLabel="Aucune alerte active."
              onRetry={refresh}
            >
              {(alerts) => (
                <ul className="space-list">
                  {alerts.map((alert) => (
                    <li key={alert.id} className="space-list-row">
                      <span>{alert.message}</span>
                      <span
                        className={`badge ${
                          alert.severity === "danger" ? "badge-danger" : "badge-attention"
                        }`}
                      >
                        {formatEnumLabel(alert.severity)}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </QueryStateView>
          </section>
        </div>
      ) : null}

      <div className="space-grid space-mt-3">
        <section className="space-subcard" aria-label="État daemon et capacité globale">
          <h3>Daemon &amp; capacité globale (5 / 50)</h3>
          <QueryStateView
            reading={daemonRead}
            emptyCheck={() => false}
            emptyLabel="Aucune donnée daemon."
            errorLabel="Daemon indisponible ou déconnecté."
            onRetry={refresh}
          >
            {(status) => {
              const overviewPool = overviewRead.state === "ready" ? overviewRead.data : null;
              const activeSlots = status.activeSlots ?? overviewPool?.activeSlots ?? null;
              const configuredLimit =
                status.configuredLimit ?? overviewPool?.configuredLimit ?? null;
              const hardMaxLimit = status.hardMaxLimit ?? overviewPool?.hardMaxLimit ?? null;
              return (
                <dl className="space-kv-list">
                  <div>
                    <dt>Mode daemon</dt>
                    <dd>
                      <span
                        className={`badge ${
                          status.mode === "ready" ? "badge-success" : "badge-attention"
                        }`}
                      >
                        {status.mode}
                      </span>
                    </dd>
                  </div>
                  <div>
                    <dt>Pool d&apos;admission global</dt>
                    <dd className="mono">
                      {activeSlots !== null ? String(activeSlots) : "—"} /{" "}
                      {configuredLimit !== null ? String(configuredLimit) : "—"} (max{" "}
                      {hardMaxLimit !== null ? String(hardMaxLimit) : "—"}, réserve contrôle{" "}
                      {status.controlReserve !== null ? String(status.controlReserve) : "—"})
                    </dd>
                  </div>
                  <div>
                    <dt>Santé reconnexion / resync</dt>
                    <dd className="mono">{status.resyncState}</dd>
                  </div>
                  <div>
                    <dt>Lignée autorité</dt>
                    <dd className="mono">{status.authorityGeneration ?? "non renseigné"}</dd>
                  </div>
                </dl>
              );
            }}
          </QueryStateView>
        </section>

        <section className="space-subcard" aria-label="Raccourcis vers les 10 espaces">
          <h3>Navigation directe des espaces</h3>
          <div className="space-shortcuts">
            {SPACE_DEFINITIONS.filter((s) => s.id !== "overview").map((space) => (
              <Button
                key={space.id}
                className="control-button"
                onPress={() => {
                  onNavigateSpace(space.id);
                }}
              >
                [{space.shortcut}] {space.label} ({space.groupCountLabel})
              </Button>
            ))}
          </div>
        </section>
      </div>

      <div className="space-grid space-mt-3">
        <form
          className="space-inline-form space-subcard"
          aria-label="Création de projet"
          onSubmit={(event) => {
            event.preventDefault();
            void handleCreateProject();
          }}
        >
          <label className="space-field">
            <span>Nom du projet</span>
            <input
              ref={createProjectInputRef}
              className="control-input"
              value={projectName}
              placeholder="Ex : Atlas"
              onChange={(e) => {
                setProjectName(e.currentTarget.value);
              }}
            />
          </label>
          <Button
            type="submit"
            className="control-button control-button-primary"
            isDisabled={!projectName.trim()}
          >
            Créer le projet
          </Button>
        </form>

        <form
          className="space-inline-form space-subcard"
          aria-label="Création de goal"
          onSubmit={(event) => {
            event.preventDefault();
            void handleCreateGoal();
          }}
        >
          <label className="space-field">
            <span>Projet cible du goal</span>
            <select
              className="control-input"
              value={projectsDir.selectedProjectId ?? ""}
              onChange={(e) => {
                projectsDir.setSelectedProjectId(e.currentTarget.value);
              }}
            >
              <option value="">— Choisir un projet —</option>
              {projectsDir.projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </label>
          <label className="space-field">
            <span>Titre du goal</span>
            <input
              className="control-input"
              value={goalTitle}
              placeholder="Ex : Livrer lot M5"
              onChange={(e) => {
                setGoalTitle(e.currentTarget.value);
              }}
            />
          </label>
          <Button
            type="submit"
            className="control-button"
            isDisabled={!projectsDir.selectedProjectId || !goalTitle.trim()}
          >
            Créer le goal
          </Button>
        </form>
      </div>

      {selectedProject ? (
        <section
          className="space-subcard space-mt-3"
          aria-label="Détail et révision projet ou goal"
        >
          <div className="panel-header">
            <div>
              <strong>
                Projet sélectionné : {selectedProject.name} (rév {String(selectedProject.revision)})
              </strong>
              <div className="space-muted">
                {selectedGoal
                  ? `Goal actif : ${selectedGoal.title} (rév ${String(selectedGoal.revision)})`
                  : "Aucun goal sur ce projet"}
              </div>
            </div>
            <Button
              className="control-button"
              aria-expanded={showInlineRevise}
              onPress={() => {
                if (showInlineRevise) {
                  setShowInlineRevise(false);
                } else {
                  openInlineRevise();
                }
              }}
            >
              {showInlineRevise ? "Fermer la modification" : "Modifier le nom ou le mandat"}
            </Button>
          </div>

          {showInlineRevise ? (
            <div className="space-mt-2" data-testid="inline-revise-panel">
              {remoteProjectNotice ? (
                <p className="badge badge-attention space-mb-2" role="status">
                  {remoteProjectNotice}
                </p>
              ) : null}
              <div className="space-form-grid">
                <label className="space-field">
                  <span>Nom mis à jour du projet (rév {String(selectedProject.revision)})</span>
                  <input
                    className="control-input"
                    value={editProjectName}
                    onChange={(e) => {
                      setDirtyProjectFields((prev) => ({ ...prev, name: true }));
                      setEditProjectName(e.currentTarget.value);
                    }}
                  />
                </label>
                <label className="space-field">
                  <span>Description du projet</span>
                  <input
                    className="control-input"
                    value={editProjectDesc}
                    onChange={(e) => {
                      setDirtyProjectFields((prev) => ({ ...prev, description: true }));
                      setEditProjectDesc(e.currentTarget.value);
                    }}
                  />
                </label>
                <label className="space-field">
                  <span>Poids (1..10)</span>
                  <input
                    type="number"
                    min={1}
                    max={10}
                    className="control-input mono"
                    value={editProjectWeight}
                    onChange={(e) => {
                      setDirtyProjectFields((prev) => ({ ...prev, weight: true }));
                      setEditProjectWeight(
                        Math.max(1, Math.min(10, Number(e.currentTarget.value) || 1)),
                      );
                    }}
                  />
                </label>
              </div>
              <div className="space-actions space-mt-2">
                <Button
                  className="control-button control-button-primary"
                  isDisabled={!editProjectName.trim()}
                  onPress={() => {
                    void cmd.submit("ReviseProject", {
                      projectId: selectedProject.id,
                      aggregateId: selectedProject.id,
                      expectedRevision: selectedProject.revision,
                      payload: {
                        name: editProjectName.trim(),
                        description: editProjectDesc.trim(),
                        weight: editProjectWeight,
                        primary_root_path: selectedProject.primaryRootPath,
                        sources: selectedProject.sources.map((s) => ({
                          kind: s.kind,
                          path_or_uri: s.pathOrUri,
                          label: s.label,
                          read_only: s.readOnly,
                        })),
                        repositories: selectedProject.repositories.map((r) => ({
                          repo_id: r.repoId,
                          root_path: r.rootPath,
                          default_branch: r.defaultBranch,
                        })),
                        settings_json: {},
                      },
                    });
                  }}
                >
                  Enregistrer projet
                </Button>
                {conflictTarget === "project" ? (
                  <>
                    <Button
                      className="control-button"
                      onPress={() => {
                        refresh();
                      }}
                    >
                      Comparer à la révision relue
                    </Button>
                    <Button
                      className="control-button"
                      onPress={() => {
                        syncProjectFormFields(selectedProject);
                        setConflictTarget(null);
                      }}
                    >
                      Adopter la révision serveur
                    </Button>
                  </>
                ) : null}
              </div>

              {conflictTarget === "project" ? (
                <div
                  className="space-warning-box space-mt-2"
                  role="status"
                  data-testid="revise-conflict-compare"
                >
                  <span>
                    Votre saisie projet : « {editProjectName} » (description : «{" "}
                    {editProjectDesc || "—"} ») · Valeur serveur actuelle (rév{" "}
                    {String(selectedProject.revision)}) : « {selectedProject.name} » (description :
                    « {selectedProject.description || "—"} »)
                  </span>
                </div>
              ) : null}

              {remoteGoalNotice ? (
                <p className="badge badge-attention space-mt-2" role="status">
                  {remoteGoalNotice}
                </p>
              ) : null}

              {goals.length > 0 && selectedGoal ? (
                <div className="space-form-grid space-mt-3">
                  <label className="space-field">
                    <span>Goal sélectionné</span>
                    <select
                      className="control-input"
                      value={selectedGoal.goalId}
                      onChange={(e) => {
                        const next = goals.find((g) => g.goalId === e.currentTarget.value) ?? null;
                        setSelectedGoalId(e.currentTarget.value);
                        syncGoalFormFields(next);
                        setConflictTarget((prev) => (prev === "goal" ? null : prev));
                      }}
                    >
                      {goals.map((g) => (
                        <option key={g.goalId} value={g.goalId}>
                          {g.title} (rév {String(g.revision)})
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="space-field">
                    <span>Référence définition / mandat</span>
                    <input
                      className="control-input mono"
                      value={editGoalDefRef}
                      onChange={(e) => {
                        setDirtyGoalFields((prev) => ({ ...prev, definitionRef: true }));
                        setEditGoalDefRef(e.currentTarget.value);
                      }}
                    />
                  </label>
                  <label className="space-field">
                    <span>Politique de clôture</span>
                    <select
                      className="control-input"
                      value={editGoalPolicy}
                      onChange={(e) => {
                        const val = e.currentTarget.value;
                        if (val === "mechanical" || val === "human" || val === "owner_agent") {
                          setDirtyGoalFields((prev) => ({ ...prev, completionPolicy: true }));
                          setEditGoalPolicy(val);
                        }
                      }}
                    >
                      <option value="human">Validation humaine</option>
                      <option value="mechanical">Clôture mécanique</option>
                      <option value="owner_agent">Agent propriétaire</option>
                    </select>
                  </label>
                  <label className="space-field">
                    <span>Motif révision goal</span>
                    <input
                      className="control-input"
                      value={editGoalReason}
                      onChange={(e) => {
                        setEditGoalReason(e.currentTarget.value);
                      }}
                    />
                  </label>
                </div>
              ) : null}

              {selectedGoal ? (
                <div className="space-actions space-mt-2">
                  <Button
                    className="control-button"
                    isDisabled={!editGoalReason.trim() && !editGoalDefRef.trim()}
                    onPress={() => {
                      const defTrim = editGoalDefRef.trim();
                      const reasonTrim = editGoalReason.trim() || "Révision du goal";
                      void cmd.submit("ReviseGoal", {
                        projectId: selectedGoal.projectId,
                        aggregateId: selectedGoal.goalId,
                        expectedRevision: selectedGoal.revision,
                        payload: {
                          ...(defTrim ? { definition_ref: defTrim } : {}),
                          completion_policy: editGoalPolicy,
                          reason: reasonTrim,
                        },
                      });
                    }}
                  >
                    Enregistrer goal
                  </Button>
                  {conflictTarget === "goal" ? (
                    <>
                      <Button
                        className="control-button"
                        onPress={() => {
                          refresh();
                        }}
                      >
                        Comparer à la révision relue
                      </Button>
                      <Button
                        className="control-button"
                        onPress={() => {
                          syncGoalFormFields(selectedGoal);
                          setConflictTarget(null);
                        }}
                      >
                        Adopter la révision serveur
                      </Button>
                    </>
                  ) : null}
                </div>
              ) : null}

              {conflictTarget === "goal" && selectedGoal ? (
                <div
                  className="space-warning-box space-mt-2"
                  role="status"
                  data-testid="revise-conflict-compare"
                >
                  <span>
                    Votre saisie goal : « {editGoalDefRef} » ({formatEnumLabel(editGoalPolicy)}) ·
                    Valeur serveur actuelle (rév {String(selectedGoal.revision)}) : «{" "}
                    {selectedGoal.definitionRef} » ({formatEnumLabel(selectedGoal.completionPolicy)}
                    )
                  </span>
                </div>
              ) : null}
            </div>
          ) : null}
        </section>
      ) : null}

      <CommandFeedbackBox
        state={cmd.state}
        testId="overview-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />

      <ParityOperationDrawer
        spaceId="overview"
        transport={transport}
        projectId={projectsDir.selectedProjectId}
      />
    </section>
  );
}

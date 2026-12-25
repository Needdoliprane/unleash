// SPDX-License-Identifier: Apache-2.0

import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import { decodeConnectedGoals, type ConnectedGoalSummary } from "../ipc/connectedProjections";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import {
  CommandFeedbackBox,
  formatEnumLabel,
  type useProjectDirectory,
  useSpaceCommand,
} from "./shared";

export type OverviewFocusRequest = { readonly target: "create_project"; readonly nonce: number };

export function OverviewProjectControls({
  transport,
  projectsDir,
  effectiveAttempt,
  isLoaded,
  focusRequest,
  refresh,
  onMutation,
}: {
  transport: TransportAdapter;
  projectsDir: ReturnType<typeof useProjectDirectory>;
  effectiveAttempt: number;
  isLoaded: boolean;
  focusRequest: OverviewFocusRequest | null;
  refresh: () => void;
  onMutation: (() => void) | undefined;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const { selectedProject } = projectsDir;
  const target = useContext(NavigationTargetContext);
  const scopeMatches =
    target?.projectId === null || target?.projectId === projectsDir.selectedProjectId;
  const requestedKind = scopeMatches ? target.kind : null;
  const catalogRef = useRef<HTMLElement>(null);
  const [activeGoalsOnly, setActiveGoalsOnly] = useState(false);
  const [createOpened, setCreateOpened] = useState(false);
  const [goalOpened, setGoalOpened] = useState(false);
  const showProjectForm = createOpened || !projectsDir.isGlobal || !selectedProject;
  const showGoalForm = goalOpened || !projectsDir.isGlobal;
  const createProjectInputRef = useRef<HTMLInputElement | null>(null);
  const [projectName, setProjectName] = useState("");
  const creationEdits = useRef({ project: 0, goal: 0 });
  const [goalTitle, setGoalTitle] = useState("");
  const [showInlineRevise, setShowInlineRevise] = useState(false);
  const [selectedGoalId, setSelectedGoalId] = useState<string | null>(null);
  const [editProjectName, setEditProjectName] = useState("");
  const [editProjectDesc, setEditProjectDesc] = useState("");
  const [editProjectWeight, setEditProjectWeight] = useState(1);
  const [dirtyProjectFields, setDirtyProjectFields] = useState<{
    name: false | symbol;
    description: false | symbol;
    weight: false | symbol;
  }>({ name: false, description: false, weight: false });
  const [editGoalDefRef, setEditGoalDefRef] = useState("");
  const [editGoalPolicy, setEditGoalPolicy] = useState<"mechanical" | "human" | "owner_agent">(
    "human",
  );
  const [dirtyGoalFields, setDirtyGoalFields] = useState<{
    definitionRef: false | symbol;
    completionPolicy: false | symbol;
  }>({ definitionRef: false, completionPolicy: false });
  const [reasons, setReasons] = useState<Record<string, string>>({});
  const [conflictTarget, setConflictTarget] = useState<"project" | "goal" | null>(null);
  const [remoteProjectNotice, setRemoteProjectNotice] = useState<string | null>(null);
  const [remoteGoalNotice, setRemoteGoalNotice] = useState<string | null>(null);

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

  useEffect(() => {
    if (focusRequest?.target === "create_project") setCreateOpened(true);
  }, [focusRequest]);

  useEffect(() => {
    if (focusRequest?.target !== "create_project" || !showProjectForm) return;
    createProjectInputRef.current?.focus();
    createProjectInputRef.current?.scrollIntoView({ block: "center" });
  }, [focusRequest, showProjectForm]);
  const goalsReq = useMemo<GuiQueryInput | null>(
    () =>
      isLoaded && projectsDir.selectedProjectId
        ? { project_id: projectsDir.selectedProjectId, payload: {} }
        : null,
    [isLoaded, projectsDir.selectedProjectId],
  );
  const goalsRead = useIpcRead(
    transport,
    "ListGoals",
    goalsReq,
    decodeConnectedGoals,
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
  useEffect(() => {
    if (requestedKind !== "goal" && requestedKind !== "project") return;
    setActiveGoalsOnly(target?.filter === "active");
    if (requestedKind === "goal" && target?.id) setSelectedGoalId(target.id);
    catalogRef.current?.focus({ preventScroll: true });
    catalogRef.current?.scrollIntoView({ block: "start" });
  }, [requestedKind, target?.nonce, target?.id, target?.filter]);

  const editGoalReason = selectedGoal
    ? (reasons[selectedGoal.goalId] ?? "Révision depuis Vue d'ensemble")
    : "";

  const cmd = useSpaceCommand(
    transport,
    (operation) => {
      if (operation === "ReviseProject") {
        setConflictTarget(null);
        setDirtyProjectFields((current) => ({
          name: current.name === dirtyProjectFields.name ? false : current.name,
          description:
            current.description === dirtyProjectFields.description ? false : current.description,
          weight: current.weight === dirtyProjectFields.weight ? false : current.weight,
        }));
        setRemoteProjectNotice(null);
      } else if (operation === "ReviseGoal") {
        setConflictTarget(null);
        setDirtyGoalFields((current) => ({
          definitionRef:
            current.definitionRef === dirtyGoalFields.definitionRef ? false : current.definitionRef,
          completionPolicy:
            current.completionPolicy === dirtyGoalFields.completionPolicy
              ? false
              : current.completionPolicy,
        }));
        setRemoteGoalNotice(null);
      }
      refresh();
      onMutation?.();
    },
    (operation, details) => {
      if (operation === "ReviseProject" && details.code === "RevisionConflict") {
        if (syncedProjectRef.current?.id === selectedProject?.id) setConflictTarget("project");
        refresh();
      } else if (operation === "ReviseGoal" && details.code === "RevisionConflict") {
        if (syncedGoalRef.current?.goalId === selectedGoal?.goalId) setConflictTarget("goal");
        refresh();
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
          `Révision ${String(selectedGoal.revision)} de l’objectif relue. Les champs non modifiés ont été actualisés.`,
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
    const version = creationEdits.current.project;
    const ok = await cmd.submit("CreateProject", {
      projectId,
      aggregateId: projectId,
      expectedRevision: 0,
      payload: { name: trimmed, weight: 1 },
    });
    if (ok && version === creationEdits.current.project) {
      setProjectName("");
    }
  };

  const handleCreateGoal = async (): Promise<void> => {
    const trimmed = goalTitle.trim();
    const targetProject = projectsDir.selectedProjectId;
    if (!trimmed || !targetProject) {
      return;
    }
    const version = creationEdits.current.goal;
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
    if (ok && version === creationEdits.current.goal) {
      setGoalTitle("");
    }
  };

  return (
    <section
      ref={catalogRef}
      tabIndex={-1}
      className="space-stack"
      aria-label="Projet et objectifs"
    >
      {requestedKind === "project" ? (
        <section className="overview-directory" aria-label="Tous les projets">
          <h3>Vos projets</h3>
          <ul className="catalog-list">
            {projectsDir.projects.map((project) => (
              <li key={project.id}>
                <Button
                  className="catalog-row"
                  aria-pressed={project.id === projectsDir.selectedProjectId}
                  onPress={() => {
                    projectsDir.setSelectedProjectId(project.id);
                  }}
                >
                  <strong>{project.name}</strong>
                  {project.description ? (
                    <span className="catalog-caption">{project.description}</span>
                  ) : null}
                </Button>
              </li>
            ))}
          </ul>
        </section>
      ) : null}
      {requestedKind === "goal" ? (
        <section className="overview-directory" aria-label="Objectifs du projet">
          <h3>Objectifs · {selectedProject?.name ?? "Choisir un projet"}</h3>
          <label className="space-checkbox-row">
            <input
              type="checkbox"
              checked={activeGoalsOnly}
              onChange={(event) => {
                setActiveGoalsOnly(event.currentTarget.checked);
              }}
            />
            Objectifs actifs uniquement
          </label>
          {goalsRead.state === "loading" ? (
            <p role="status">Chargement des objectifs…</p>
          ) : goalsRead.state === "error" ? (
            <p role="alert">Impossible de charger les objectifs.</p>
          ) : goals.filter((goal) => !activeGoalsOnly || goal.state === "active").length === 0 ? (
            <p className="space-empty-note">
              Aucun objectif {activeGoalsOnly ? "actif " : ""}dans ce projet.
            </p>
          ) : (
            <ul className="catalog-list">
              {goals
                .filter((goal) => !activeGoalsOnly || goal.state === "active")
                .map((goal) => (
                  <li key={goal.goalId}>
                    <Button
                      className="catalog-row"
                      aria-pressed={selectedGoal?.goalId === goal.goalId}
                      onPress={() => {
                        setSelectedGoalId(goal.goalId);
                        setShowInlineRevise(true);
                      }}
                    >
                      <strong>{goal.title}</strong>
                      <span className="badge">{formatEnumLabel(goal.state)}</span>
                    </Button>
                  </li>
                ))}
            </ul>
          )}
        </section>
      ) : null}
      {projectsDir.isGlobal && selectedProject && !readOnlySession ? (
        <div className="space-actions">
          <Button
            className="control-button"
            aria-expanded={showProjectForm}
            onPress={() => {
              setCreateOpened((open) => !open);
            }}
          >
            {showProjectForm ? "Fermer la création de projet" : "Nouveau projet"}
          </Button>
          <Button
            className="control-button"
            aria-expanded={showGoalForm}
            onPress={() => {
              setGoalOpened((open) => !open);
            }}
          >
            {showGoalForm ? "Fermer la création d’objectif" : "Ajouter un objectif"}
          </Button>
        </div>
      ) : null}
      <div className="overview-forms">
        {showProjectForm ? (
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
                  creationEdits.current.project++;
                  setProjectName(e.currentTarget.value);
                }}
              />
            </label>
            <Button
              type="submit"
              className="control-button control-button-primary"
              isPending={cmd.state.kind === "submitting"}
              isDisabled={readOnlySession || cmd.state.kind === "submitting" || !projectName.trim()}
            >
              Créer le projet
            </Button>
          </form>
        ) : null}

        {showGoalForm ? (
          <form
            className="space-inline-form space-subcard"
            aria-label="Création d’un objectif"
            onSubmit={(event) => {
              event.preventDefault();
              void handleCreateGoal();
            }}
          >
            {!projectsDir.isGlobal ? (
              <SmartField
                label="Projet de l’objectif"
                options={projectsDir.projects.map((project) => ({
                  value: project.id,
                  label: project.name,
                }))}
                value={projectsDir.selectedProjectId ?? ""}
                onValueChange={(id) => {
                  projectsDir.setSelectedProjectId(id || null);
                }}
              />
            ) : null}
            <label className="space-field">
              <span>Titre de l’objectif</span>
              <input
                className="control-input"
                value={goalTitle}
                placeholder="Ex : Livrer lot M5"
                onChange={(e) => {
                  creationEdits.current.goal++;
                  setGoalTitle(e.currentTarget.value);
                }}
              />
            </label>
            <Button
              type="submit"
              className="control-button"
              isPending={cmd.state.kind === "submitting"}
              isDisabled={
                readOnlySession ||
                cmd.state.kind === "submitting" ||
                !projectsDir.selectedProjectId ||
                !goalTitle.trim()
              }
            >
              Créer l’objectif
            </Button>
          </form>
        ) : null}
      </div>

      {selectedProject ? (
        <section
          className="space-subcard space-mt-3"
          aria-label="Détail et révision du projet ou de l’objectif"
        >
          <div className="panel-header">
            <div>
              <strong>{selectedProject.name}</strong>
              <div className="space-muted">
                {selectedGoal ? selectedGoal.title : "Aucun objectif sur ce projet"}
              </div>
            </div>
            <Button
              className="control-button"
              isDisabled={readOnlySession}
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
                  <span>Nom mis à jour du projet</span>
                  <input
                    className="control-input"
                    value={editProjectName}
                    onChange={(e) => {
                      setDirtyProjectFields((prev) => ({ ...prev, name: Symbol() }));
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
                      setDirtyProjectFields((prev) => ({ ...prev, description: Symbol() }));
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
                      setDirtyProjectFields((prev) => ({ ...prev, weight: Symbol() }));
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
                  isPending={cmd.state.kind === "submitting"}
                  isDisabled={
                    readOnlySession || cmd.state.kind === "submitting" || !editProjectName.trim()
                  }
                  onPress={() => {
                    if (readOnlySession || cmd.state.kind === "submitting") return;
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
                  <SmartField
                    label="Objectif sélectionné"
                    options={goals.map((goal) => ({ value: goal.goalId, label: goal.title }))}
                    value={selectedGoal.goalId}
                    onValueChange={(id) => {
                      setSelectedGoalId(id);
                      syncGoalFormFields(goals.find((goal) => goal.goalId === id) ?? null);
                      setConflictTarget((previous) => (previous === "goal" ? null : previous));
                    }}
                  />
                  <details className="space-muted">
                    <summary>Référence technique du mandat</summary>
                    <label className="space-field">
                      <span>Référence définition / mandat</span>
                      <input
                        className="control-input mono"
                        value={editGoalDefRef}
                        onChange={(e) => {
                          setDirtyGoalFields((prev) => ({ ...prev, definitionRef: Symbol() }));
                          setEditGoalDefRef(e.currentTarget.value);
                        }}
                      />
                    </label>
                  </details>
                  <label className="space-field">
                    <span>Politique de clôture</span>
                    <select
                      className="control-input"
                      value={editGoalPolicy}
                      onChange={(e) => {
                        const val = e.currentTarget.value;
                        if (val === "mechanical" || val === "human" || val === "owner_agent") {
                          setDirtyGoalFields((prev) => ({ ...prev, completionPolicy: Symbol() }));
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
                    <span>Motif de la révision</span>
                    <input
                      className="control-input"
                      value={editGoalReason}
                      onChange={(e) => {
                        const value = e.currentTarget.value;
                        setReasons((prev) => ({ ...prev, [selectedGoal.goalId]: value }));
                      }}
                    />
                  </label>
                </div>
              ) : null}

              {selectedGoal ? (
                <div className="space-actions space-mt-2">
                  <Button
                    className="control-button"
                    isPending={cmd.state.kind === "submitting"}
                    isDisabled={
                      readOnlySession ||
                      cmd.state.kind === "submitting" ||
                      (!editGoalReason.trim() && !editGoalDefRef.trim())
                    }
                    onPress={() => {
                      if (readOnlySession || cmd.state.kind === "submitting") return;
                      const defTrim = editGoalDefRef.trim();
                      const reasonTrim = editGoalReason.trim() || "Révision de l’objectif";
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
                    Enregistrer l’objectif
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
                    Votre saisie pour cet objectif « {editGoalDefRef} » (
                    {formatEnumLabel(editGoalPolicy)}) · Valeur serveur actuelle (rév{" "}
                    {String(selectedGoal.revision)}) : « {selectedGoal.definitionRef} » (
                    {formatEnumLabel(selectedGoal.completionPolicy)})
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
    </section>
  );
}

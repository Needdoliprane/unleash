// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { decodeDaemonOverview } from "../ipc/connectedProjections";
import type { GuiQueryInput, SpaceId, TransportAdapter } from "../ipc/types";
import { type Reading, useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { AutomationsSpace } from "./AutomationsSpace";
import { SPACE_DEFINITIONS } from "./registry";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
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

export function OverviewSpace({
  transport,
  daemonStatus: externalDaemonStatus,
  onNavigateSpace,
  autoLoad = true,
  onMutation,
}: {
  transport: TransportAdapter;
  daemonStatus?: Reading<DaemonStatusSummary>;
  onNavigateSpace: (spaceId: SpaceId) => void;
  autoLoad?: boolean;
  onMutation?: () => void;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [loadedExplicitly, setLoadedExplicitly] = useState(autoLoad);
  const [showGuidedSetup, setShowGuidedSetup] = useState(false);
  const [projectName, setProjectName] = useState("");
  const [goalTitle, setGoalTitle] = useState("");
  const isLoaded = loadedExplicitly || autoLoad;

  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const internalDaemonRead = useIpcRead(
    transport,
    "GetDaemonStatus",
    externalDaemonStatus ? null : emptyReq,
    decodeDaemonStatusSummary,
    attempt,
  );
  const daemonRead = externalDaemonStatus ?? internalDaemonRead;

  const projectsDir = useProjectDirectory(transport, null, attempt, isLoaded);
  const overviewRead = useIpcRead(
    transport,
    "GetOverview",
    isLoaded ? emptyReq : null,
    decodeDaemonOverview,
    attempt,
  );
  const alertsRead = useIpcRead(
    transport,
    "ListAlerts",
    isLoaded ? emptyReq : null,
    decodeAlerts,
    attempt,
  );

  const refresh = useCallback(() => {
    setLoadedExplicitly(true);
    setAttempt((n) => n + 1);
  }, []);

  const cmd = useSpaceCommand(transport, () => {
    refresh();
    onMutation?.();
  });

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

  return (
    <section className="panel-card space-panel" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2 id={headingId} className="panel-title">
            Vue d&apos;ensemble OVPT Unleash
          </h2>
          <p className="space-subtitle">
            Santé du daemon, admission globale 5/50, approbations, alertes et démarrage guidé Q-20.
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
              setShowGuidedSetup((open) => !open);
            }}
          >
            {showGuidedSetup ? "Fermer démarrage guidé" : "Démarrage guidé Q-20"}
          </Button>
        </div>
      </div>

      <div className="space-grid">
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

      {isLoaded ? (
        <div className="space-grid space-mt-3">
          <section className="space-subcard" aria-label="Tâches et approbations en attente">
            <h3>Tâches &amp; approbations en attente</h3>
            {overviewRead.state === "ready" ? (
              <p className="mono space-muted" data-testid="overview-daemon-counters">
                Projets : {String(overviewRead.data.projectsCount)} · Goals actifs :{" "}
                {String(overviewRead.data.activeGoalsCount)} · Missions actives :{" "}
                {String(overviewRead.data.activeMissionsCount)} · Runs actifs :{" "}
                {String(overviewRead.data.activeRunsCount)}
              </p>
            ) : null}
            <QueryStateView
              reading={overviewRead}
              emptyCheck={(ov) => ov.pendingTasks.length === 0 && ov.guidedSetupDrafts.length === 0}
              emptyLabel="Aucune tâche, approbation ou brouillon guidé en attente."
              onRetry={refresh}
            >
              {(ov) => (
                <>
                  {ov.pendingTasks.length > 0 ? (
                    <ul className="space-list space-mt-2">
                      {ov.pendingTasks.map((task) => (
                        <li key={task.id} className="space-list-row">
                          <span>{task.title}</span>
                          <span className="badge badge-attention">{task.state}</span>
                        </li>
                      ))}
                    </ul>
                  ) : null}
                  {ov.guidedSetupDrafts.length > 0 ? (
                    <ul className="space-list space-mt-2">
                      {ov.guidedSetupDrafts.map((draft) => (
                        <li key={draft.draftId} className="space-list-row">
                          <span>
                            Setup guidé : {draft.name} ({draft.templateVersionId})
                          </span>
                          <span className="badge">{draft.state}</span>
                        </li>
                      ))}
                    </ul>
                  ) : null}
                </>
              )}
            </QueryStateView>
          </section>

          <section className="space-subcard" aria-label="Alertes système et métier">
            <h3>Alertes</h3>
            <QueryStateView
              reading={alertsRead}
              emptyCheck={(items) => items.length === 0}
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
                        {alert.severity}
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

      {showGuidedSetup ? (
        <AutomationsSpace
          transport={transport}
          projectId={projectsDir.selectedProjectId}
          showParityDrawer={false}
          onApplied={() => {
            refresh();
            onMutation?.();
          }}
        />
      ) : null}

      <ParityOperationDrawer
        spaceId="overview"
        transport={transport}
        projectId={projectsDir.selectedProjectId}
      />
    </section>
  );
}

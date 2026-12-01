// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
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

type OverviewSummary = {
  readonly projectsCount: number;
  readonly pendingTasks: Array<{
    readonly id: string;
    readonly title: string;
    readonly state: string;
  }>;
  readonly alerts: Array<{
    readonly id: string;
    readonly severity: string;
    readonly message: string;
  }>;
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

function decodeOverviewSummary(value: unknown): OverviewSummary {
  const obj = asRecord(value);
  const projects = Array.isArray(obj.projects) ? obj.projects : [];
  const pendingRaw = Array.isArray(obj.pending_tasks) ? obj.pending_tasks : [];
  const alertsRaw = Array.isArray(obj.alerts) ? obj.alerts : [];
  return {
    projectsCount: projects.length,
    pendingTasks: pendingRaw.map((entry, idx) => {
      const rec = asRecord(entry);
      return {
        id: readString(rec, "task_id", `task-${String(idx)}`),
        title: readString(rec, "title", "Tâche en attente"),
        state: readString(rec, "state", "pending"),
      };
    }),
    alerts: alertsRaw.map((entry, idx) => {
      const rec = asRecord(entry);
      return {
        id: readString(rec, "alert_id", `alert-${String(idx)}`),
        severity: readString(rec, "severity", "attention"),
        message: readString(rec, "message", "Alerte active"),
      };
    }),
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
}: {
  transport: TransportAdapter;
  daemonStatus?: Reading<DaemonStatusSummary>;
  onNavigateSpace: (spaceId: SpaceId) => void;
  autoLoad?: boolean;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [loadedExplicitly, setLoadedExplicitly] = useState(autoLoad);
  const [showGuidedSetup, setShowGuidedSetup] = useState(false);
  const [projectName, setProjectName] = useState("");
  const [goalTitle, setGoalTitle] = useState("");

  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const internalDaemonRead = useIpcRead(
    transport,
    "GetDaemonStatus",
    externalDaemonStatus ? null : emptyReq,
    decodeDaemonStatusSummary,
    attempt,
  );
  const daemonRead = externalDaemonStatus ?? internalDaemonRead;

  const projectsDir = useProjectDirectory(transport, null, attempt, loadedExplicitly);
  const overviewRead = useIpcRead(
    transport,
    "GetOverview",
    loadedExplicitly ? emptyReq : null,
    decodeOverviewSummary,
    attempt,
  );
  const alertsRead = useIpcRead(
    transport,
    "ListAlerts",
    loadedExplicitly ? emptyReq : null,
    decodeAlerts,
    attempt,
  );

  const refresh = useCallback(() => {
    setLoadedExplicitly(true);
    setAttempt((n) => n + 1);
  }, []);

  const cmd = useSpaceCommand(transport, () => {
    refresh();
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
            {loadedExplicitly ? "Actualiser la vue" : "Charger l'aperçu IPC"}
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
            {(status) => (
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
                    {status.activeSlots !== null ? String(status.activeSlots) : "—"} /{" "}
                    {status.configuredLimit !== null ? String(status.configuredLimit) : "—"} (max{" "}
                    {status.hardMaxLimit !== null ? String(status.hardMaxLimit) : "—"}, réserve
                    contrôle {status.controlReserve !== null ? String(status.controlReserve) : "—"})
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
            )}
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

      {loadedExplicitly ? (
        <div className="space-grid space-mt-3">
          <section className="space-subcard" aria-label="Tâches et approbations en attente">
            <h3>Tâches &amp; approbations en attente</h3>
            <QueryStateView
              reading={overviewRead}
              emptyCheck={(ov) => ov.pendingTasks.length === 0}
              emptyLabel="Aucune tâche ou approbation en attente."
              onRetry={refresh}
            >
              {(ov) => (
                <ul className="space-list">
                  {ov.pendingTasks.map((task) => (
                    <li key={task.id} className="space-list-row">
                      <span>{task.title}</span>
                      <span className="badge badge-attention">{task.state}</span>
                    </li>
                  ))}
                </ul>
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

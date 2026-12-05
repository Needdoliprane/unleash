// SPDX-License-Identifier: Apache-2.0

import { Button } from "react-aria-components";
import type {
  DaemonOverviewDraftItem,
  DaemonOverviewProjection,
} from "../ipc/connectedProjections";
import type { Reading } from "../ipc/useIpcRead";
import {
  QueryStateView,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  formatEnumLabel,
  readOptionalNumber,
  readOptionalString,
  readString,
  type ProjectSummaryItem,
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
  const record = asRecord(value);
  const mode = readString(record, "mode");
  if (!mode) throw new Error("Mode du service absent de la réponse IPC");
  const pool = asOptionalRecord(record.pool) ?? record;
  return {
    mode,
    authorityGeneration: readOptionalString(record, "authority_generation"),
    activeSlots: readOptionalNumber(pool, "active_slots"),
    configuredLimit: readOptionalNumber(pool, "configured_limit"),
    hardMaxLimit: readOptionalNumber(pool, "hard_max_limit"),
    controlReserve: readOptionalNumber(pool, "control_reserve"),
    resyncState: readOptionalString(record, "resync_state") ?? "non renseigné",
  };
}

export function decodeOverviewAlerts(value: unknown) {
  return decodeRecordList(value, ["alerts", "items"]).map((record, index) => ({
    id: readString(record, "alert_id", `alert-${String(index)}`),
    severity: readString(record, "severity", "info"),
    message: readString(record, "message", readString(record, "title", "Alerte")),
  }));
}

export function decodeOverviewRecovery(value: unknown) {
  const record = asOptionalRecord(value);
  const blockedRuns = Array.isArray(record?.blocked_runs)
    ? record.blocked_runs.filter((id): id is string => typeof id === "string" && id.length > 0)
    : [];
  const actions = decodeRecordList(value, ["items", "pending_unknown_actions"]).flatMap((row) => {
    const id = readOptionalString(row, "action_id");
    return id
      ? [
          {
            id,
            projectId: readOptionalString(row, "project_id"),
            scope:
              readOptionalString(row, "approval_scope") ?? readOptionalString(row, "scope_key"),
            classification: readString(row, "classification", "external_effect"),
            reason: readOptionalString(row, "reason"),
            state: readString(row, "state"),
          },
        ]
      : [];
  });
  return { actions, blockedRuns };
}

export function OverviewActivity({
  overview,
  alerts,
  recovery,
  projects,
  projectId,
  refresh,
  onReviewApprovals,
  onOpenActivity,
  onResumeDraft,
}: {
  overview: DaemonOverviewProjection | null;
  alerts: Reading<ReturnType<typeof decodeOverviewAlerts>>;
  recovery: Reading<ReturnType<typeof decodeOverviewRecovery>>;
  projects: readonly ProjectSummaryItem[];
  projectId: string | null;
  refresh: () => void;
  onReviewApprovals: () => void;
  onOpenActivity: () => void;
  onResumeDraft: (draft: DaemonOverviewDraftItem) => void;
}) {
  const observed = recovery.state === "ready" ? recovery.data : null;
  const approvals = (observed?.actions ?? []).filter(
    (item) =>
      item.state === "approval_required" &&
      (!item.projectId || !projectId || item.projectId === projectId),
  );
  const unknownActions = (observed?.actions ?? []).filter(
    (item) => item.state === "outcome_unknown",
  );
  const appliedConfigurations =
    overview?.guidedSetupDrafts.filter((draft) => draft.state === "applied") ?? [];
  const openDrafts = overview?.guidedSetupDrafts.filter((draft) => draft.state !== "applied") ?? [];
  const blockedRuns = observed?.blockedRuns ?? [];
  const showRecovery = unknownActions.length > 0 || blockedRuns.length > 0;

  return (
    <>
      <div className="overview-zones">
        <section className="overview-zone" aria-label="Tâches et approbations en attente">
          <h3>À examiner</h3>
          <QueryStateView
            reading={recovery}
            emptyCheck={() => approvals.length === 0}
            emptyLabel="Aucune approbation en attente."
            loadingLabel="Chargement des approbations…"
            errorLabel="Approbations indisponibles."
            onRetry={refresh}
          >
            {() => (
              <ul className="space-list">
                {approvals.map((item) => {
                  const projectName = projects.find(
                    (project) => project.id === item.projectId,
                  )?.name;
                  return (
                    <li key={item.id} className="space-list-row">
                      <div>
                        <strong>{item.reason ?? "Approbation requise"}</strong>
                        {projectName ? <div className="space-muted">{projectName}</div> : null}
                        <details className="space-muted">
                          <summary>Détails techniques</summary>
                          <div className="mono">
                            {item.classification} · {item.scope ?? "Portée non renseignée"} ·{" "}
                            {item.id}
                          </div>
                        </details>
                      </div>
                      <Button
                        className="control-button control-button-primary"
                        onPress={onReviewApprovals}
                      >
                        Examiner
                      </Button>
                    </li>
                  );
                })}
              </ul>
            )}
          </QueryStateView>

          {overview && overview.pendingTasks.length > 0 ? (
            <ul className="space-list space-mt-2" aria-label="Tâches">
              {overview.pendingTasks.map((task) => (
                <li key={task.id} className="space-list-row">
                  <span>{task.title}</span>
                  <span className="badge badge-attention">{formatEnumLabel(task.state)}</span>
                </li>
              ))}
            </ul>
          ) : null}
          {openDrafts.length > 0 ? (
            <ul className="space-list space-mt-2" aria-label="Brouillons">
              {openDrafts.map((draft) => (
                <li key={draft.draftId} className="space-list-row">
                  <div>
                    <strong>{draft.name || "Brouillon d’automatisation"}</strong>
                    <div className="space-muted">{formatEnumLabel(draft.state)}</div>
                    <details className="space-muted">
                      <summary>Détails techniques</summary>
                      <span className="mono">
                        Révision {draft.revision} · {draft.templateVersionId || draft.draftId}
                      </span>
                    </details>
                  </div>
                  <Button
                    className="control-button"
                    onPress={() => {
                      onResumeDraft(draft);
                    }}
                  >
                    Reprendre
                  </Button>
                </li>
              ))}
            </ul>
          ) : null}
        </section>
        <section className="overview-zone" aria-label="Alertes système et métier">
          <h3>Alertes</h3>
          {showRecovery ? (
            <div className="space-error-box" role="alert" data-testid="overview-blocked-runs-alert">
              <div>
                <strong>Reprise humaine requise</strong>
                <div>
                  {blockedRuns.length} exécution(s) bloquée(s) · {unknownActions.length} issue(s)
                  inconnue(s)
                </div>
                <details>
                  <summary>Détails techniques</summary>
                  {blockedRuns.length > 0 ? <p className="mono">{blockedRuns.join(", ")}</p> : null}
                  <ul>
                    {unknownActions.map((item) => (
                      <li key={item.id}>
                        {item.reason ?? "Issue inconnue"} <span className="mono">({item.id})</span>
                      </li>
                    ))}
                  </ul>
                </details>
              </div>
              <Button className="control-button" onPress={onOpenActivity}>
                Résoudre dans Activité
              </Button>
            </div>
          ) : null}
          <QueryStateView
            reading={alerts}
            emptyCheck={(items) => items.length === 0}
            emptyLabel={showRecovery ? "Aucune autre alerte." : "Aucune alerte active."}
            loadingLabel="Chargement des alertes…"
            errorLabel="Alertes indisponibles."
            onRetry={refresh}
          >
            {(items) => (
              <ul className="space-list">
                {items.map((alert) => (
                  <li key={alert.id} className="space-list-row">
                    <span>{alert.message}</span>
                    <span
                      className={`badge ${alert.severity === "danger" || alert.severity === "blocking" ? "badge-danger" : "badge-attention"}`}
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
      {appliedConfigurations.length > 0 ? (
        <details className="orchestration-disclosure">
          <summary>Configurations appliquées</summary>
          <p className="space-muted">
            Ces configurations sont déjà appliquées. Consultez-les pour retrouver leur résultat.
          </p>
          <ul className="space-list" aria-label="Configurations appliquées">
            {appliedConfigurations.map((draft) => (
              <li key={draft.draftId} className="space-list-row">
                <div>
                  <strong>{draft.name || "Configuration d’automatisation"}</strong>
                  <div className="space-muted">Appliquée</div>
                </div>
                <Button
                  className="control-button"
                  onPress={() => {
                    onResumeDraft(draft);
                  }}
                >
                  Consulter
                </Button>
              </li>
            ))}
          </ul>
        </details>
      ) : null}
    </>
  );
}

export function OverviewSystemDetails({
  daemon,
  overview,
  refresh,
}: {
  daemon: Reading<DaemonStatusSummary>;
  overview: DaemonOverviewProjection | null;
  refresh: () => void;
}) {
  return (
    <section aria-label="État daemon et capacité globale">
      {daemon.state === "error" ? (
        <QueryStateView
          reading={daemon}
          emptyCheck={() => false}
          emptyLabel=""
          errorLabel="Daemon indisponible ou déconnecté."
          onRetry={refresh}
        >
          {() => null}
        </QueryStateView>
      ) : (
        <details className="orchestration-disclosure">
          <summary>Détails techniques du service</summary>
          <QueryStateView
            reading={daemon}
            emptyCheck={() => false}
            emptyLabel="Aucune donnée daemon."
            errorLabel="Daemon indisponible ou déconnecté."
            onRetry={refresh}
          >
            {(status) => {
              const activeSlots = status.activeSlots ?? overview?.activeSlots;
              const configuredLimit = status.configuredLimit ?? overview?.configuredLimit;
              const hardMaxLimit = status.hardMaxLimit ?? overview?.hardMaxLimit;
              return (
                <dl className="space-kv-list space-mt-2">
                  <div>
                    <dt>Service</dt>
                    <dd>{formatEnumLabel(status.mode)}</dd>
                  </div>
                  <div>
                    <dt>Capacité globale</dt>
                    <dd className="mono">
                      {activeSlots ?? "—"} / {configuredLimit ?? "—"} (max {hardMaxLimit ?? "—"},
                      réserve {status.controlReserve ?? "—"})
                    </dd>
                  </div>
                  <div>
                    <dt>Reconnexion</dt>
                    <dd className="mono">{status.resyncState}</dd>
                  </div>
                  <div>
                    <dt>Lignée de l’autorité</dt>
                    <dd className="mono">{status.authorityGeneration ?? "non renseigné"}</dd>
                  </div>
                </dl>
              );
            }}
          </QueryStateView>
        </details>
      )}
    </section>
  );
}

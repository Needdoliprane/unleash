// SPDX-License-Identifier: Apache-2.0

import { useCallback, useContext, useId, useMemo, useState } from "react";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import { Button } from "react-aria-components";
import { HierarchyPanel } from "../components/HierarchyPanel";
import { SmartField } from "../components/SmartField";
import { decodeMissionRows, missionTitle } from "../components/hierarchyData";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { AgentNode, GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { MissionExchanges } from "./MissionExchanges";
import { MissionDependencies } from "./MissionDependencies";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  formatEnumLabel,
  readOptionalString,
  readString,
  useProjectDirectory,
} from "./shared";
import { isOrchestrationCommandLocked, useOrchestrationCommand } from "./useOrchestrationCommand";
import "./orchestrationSpaces.css";

const VERDICTS = [
  { value: "accept", label: "Accepter la clôture" },
  { value: "rework", label: "Demander une reprise" },
  { value: "escalate", label: "Escalader la décision" },
  { value: "fail", label: "Clore en échec" },
] as const;
type Verdict = (typeof VERDICTS)[number]["value"];

const DECISION_KIND_LABELS: Record<string, string> = {
  mission_decision: "Décision de mission",
  goal_decision: "Décision d’objectif",
  declassification: "Décision de déclassification",
  approval: "Approbation",
};

function formatDecisionTitle(record: Record<string, unknown>): string {
  const rawTitle = readString(record, "title", "").trim();
  const kind = readOptionalString(record, "decision_kind") ?? "";
  const subject = readOptionalString(record, "subject_kind") ?? "";
  const verdict = readOptionalString(record, "verdict") ?? "";
  const isMachineFallback =
    !rawTitle ||
    (kind && rawTitle === `${kind} (${subject})`) ||
    /^[a-z0-9_]+ \([a-z0-9_]+\)$/u.test(rawTitle);
  if (!isMachineFallback) {
    return rawTitle;
  }
  const kindLabel = DECISION_KIND_LABELS[kind] ?? (kind ? formatEnumLabel(kind) : "Décision");
  const verdictLabel = VERDICTS.find((v) => v.value === verdict)?.label;
  return verdictLabel ? `${kindLabel} · ${verdictLabel}` : kindLabel;
}

function decodeDecisions(value: unknown) {
  return decodeRecordList(value, ["items", "decisions"]).flatMap((record) => {
    const id = readOptionalString(record, "decision_id");
    return id
      ? [
          {
            id,
            title: formatDecisionTitle(record),
            reason: readOptionalString(record, "reason"),
            status: readString(record, "status", "unknown"),
          },
        ]
      : [];
  });
}

function decodeAlerts(value: unknown) {
  return decodeRecordList(value, ["items", "alerts"]).flatMap((record) => {
    const id = readOptionalString(record, "alert_id");
    return id
      ? [
          {
            id,
            message: readString(record, "message", "Alerte"),
            severity: readString(record, "severity", "attention"),
          },
        ]
      : [];
  });
}

export function MissionsSpace({
  transport,
  demoAgents,
  daemonReady = true,
  onNavigateSpace,
}: {
  transport: TransportAdapter;
  demoAgents?: readonly AgentNode[];
  daemonReady?: boolean;
  onNavigateSpace?: (spaceId: "activity") => void;
}) {
  const headingId = useId();
  const exchangesId = useId();
  const [attempt, setAttempt] = useState(0);
  const target = useContext(NavigationTargetContext);
  const [selection, setSelection] = useState<{ id: string; nonce: number | null }>({
    id: "",
    nonce: null,
  });
  const [filterOverride, setFilterOverride] = useState<{
    active: boolean;
    nonce: number | null;
  } | null>(null);
  const [showExchanges, setShowExchanges] = useState<boolean | null>(null);
  const [showDecisions, setShowDecisions] = useState(false);
  const [verdict, setVerdict] = useState<Verdict>("accept");
  const [reasonDraft, setReasonDraft] = useState<{ id: string; value: string } | null>(null);
  const [confirmed, setConfirmed] = useState<{ id: string; revision: number } | null>(null);
  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const projectId = projectsDir.selectedProjectId;
  const missionTarget =
    target?.kind === "mission" && (target.projectId === null || target.projectId === projectId)
      ? target
      : null;
  const selectedMissionId =
    missionTarget && missionTarget.nonce !== selection.nonce
      ? (missionTarget.id ?? "")
      : selection.id;
  const activeOnly =
    filterOverride?.nonce === (missionTarget?.nonce ?? null)
      ? filterOverride.active
      : missionTarget?.filter === "active";
  const request = useMemo<GuiQueryInput | null>(
    () => (daemonReady && projectId ? { project_id: projectId, payload: {} } : null),
    [daemonReady, projectId],
  );
  const missionsRequest = useMemo<GuiQueryInput | null>(
    () => (activeOnly && request ? { ...request, payload: { state: "active" } } : request),
    [activeOnly, request],
  );
  const missionsRead = useIpcRead(
    transport,
    "ListMissions",
    missionsRequest,
    decodeMissionRows,
    attempt,
  );
  const missionRows =
    missionsRead.state === "ready" ? missionsRead.data : (missionsRead.previousData ?? []);
  const missions = missionRows
    .filter((mission) => !activeOnly || mission.state === "active")
    .map((mission, index) => ({
      ...mission,
      title: missionTitle(mission, index, projectsDir.selectedProject?.name),
    }));
  const mission = missions.find((item) => item.id === selectedMissionId) ?? missions[0] ?? null;
  const missionId = mission?.id ?? null;
  const reason = reasonDraft?.id === missionId ? reasonDraft.value : "";
  const decisionsRequest = useMemo<GuiQueryInput | null>(
    () =>
      showDecisions && request && missionId
        ? { ...request, payload: { subject_kind: "mission", subject_id: missionId } }
        : null,
    [missionId, request, showDecisions],
  );
  const decisions = useIpcRead(
    transport,
    "ListDecisions",
    decisionsRequest,
    decodeDecisions,
    attempt,
  );
  const alerts = useIpcRead(transport, "ListAlerts", request, decodeAlerts, attempt);

  const refresh = useCallback(() => {
    setAttempt((previous) => previous + 1);
  }, []);
  const command = useOrchestrationCommand(transport, refresh);
  const confirmedRevision = Boolean(
    mission && confirmed?.id === mission.id && confirmed.revision === mission.revision,
  );
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const canDecide = Boolean(
    !readOnlySession &&
    daemonReady &&
    projectId &&
    mission &&
    missionsRead.state === "ready" &&
    reason.trim() &&
    !isOrchestrationCommandLocked(command.state),
  );

  function chooseMission(id: string) {
    setSelection({ id, nonce: missionTarget?.nonce ?? null });
    setConfirmed(null);
    setReasonDraft(null);
    setVerdict("accept");
  }

  return (
    <section
      className="panel-card space-panel space-stack orchestration-space"
      aria-labelledby={headingId}
    >
      <div className="panel-header orchestration-header">
        <h2 id={headingId} className="panel-title">
          Missions &amp; Échanges
        </h2>
        <div className="space-actions">
          <Button
            className="control-button control-button-primary"
            aria-expanded={showExchanges === true}
            aria-controls={exchangesId}
            onPress={() => {
              setShowExchanges((open) => !open);
            }}
          >
            {showExchanges ? "Fermer les échanges" : "Voir les échanges"}
          </Button>
          <Button
            className="control-button"
            aria-expanded={showDecisions}
            isDisabled={!mission}
            onPress={() => {
              setShowDecisions((open) => !open);
            }}
          >
            {showDecisions ? "Fermer les décisions" : "Examiner une décision"}
          </Button>
        </div>
      </div>

      <section className="mission-selection" aria-label="Mission active">
        {missionRows.length > 0 || activeOnly ? (
          <label className="space-checkbox">
            <input
              type="checkbox"
              checked={activeOnly}
              onChange={(event) => {
                setFilterOverride({
                  active: event.currentTarget.checked,
                  nonce: missionTarget?.nonce ?? null,
                });
              }}
            />
            <span>Missions actives uniquement</span>
          </label>
        ) : null}
        {activeOnly && missionTarget?.projectId === null ? (
          <p className="space-muted">
            Missions actives de {projectsDir.selectedProject?.name ?? "ce projet"}.
          </p>
        ) : null}
        {projectId ? (
          <QueryStateView
            reading={missionsRead}
            emptyCheck={() => missions.length === 0}
            emptyLabel={
              activeOnly
                ? "Aucune mission active dans ce projet."
                : "Aucune mission dans ce projet."
            }
            errorLabel="Impossible de charger les missions."
            onRetry={refresh}
          >
            {() =>
              missions.length > 1 ? (
                <SmartField
                  label="Mission"
                  value={missionId ?? ""}
                  options={missions.map((item) => ({
                    value: item.id,
                    label: item.title,
                    description: formatEnumLabel(item.state),
                    keywords: [item.id],
                  }))}
                  onValueChange={chooseMission}
                />
              ) : mission ? (
                <h3>{mission.title}</h3>
              ) : null
            }
          </QueryStateView>
        ) : (
          <p className="space-empty-note">Choisissez un projet pour voir ses missions.</p>
        )}
        {mission ? (
          <div className="space-actions">
            <span className="badge">{formatEnumLabel(mission.state)}</span>
            <details className="space-muted">
              <summary>Détails techniques de la mission</summary>
              <dl className="space-kv-list">
                <div>
                  <dt>Identifiant</dt>
                  <dd className="mono">{mission.id}</dd>
                </div>
                <div>
                  <dt>Révision</dt>
                  <dd>{mission.revision}</dd>
                </div>
                <div>
                  <dt>Responsable</dt>
                  <dd className="mono">{mission.ownerRef}</dd>
                </div>
              </dl>
            </details>
          </div>
        ) : null}
      </section>

      <div id={exchangesId} hidden={!showExchanges}>
        {showExchanges !== null ? (
          <MissionExchanges
            key={projectId ?? "none"}
            transport={transport}
            projectId={projectId}
            mission={mission}
            daemonReady={daemonReady}
            missionLoading={projectId !== null && missionsRead.state === "loading" && !mission}
            command={command}
            attempt={attempt}
            refresh={refresh}
          />
        ) : null}
      </div>

      <HierarchyPanel
        compactOrganization
        transport={transport}
        projectId={projectId}
        mission={missionsRead.state === "ready" ? mission : null}
        enabled={daemonReady}
        attempt={attempt}
        onRefresh={refresh}
        {...(demoAgents ? { demoAgents } : {})}
        {...(onNavigateSpace
          ? {
              onOpenActivity: () => {
                onNavigateSpace("activity");
              },
            }
          : {})}
        onOpenDecision={() => {
          setShowDecisions(true);
        }}
      />

      {mission && daemonReady ? (
        <MissionDependencies
          key={mission.id}
          transport={transport}
          mission={mission}
          missions={missions}
          attempt={attempt}
          refresh={refresh}
          onSelectMission={chooseMission}
        />
      ) : null}

      {showDecisions && mission ? (
        <section className="space-subcard space-stack" aria-label="Décisions et approbations">
          <h3>Décisions · {mission.title}</h3>
          <QueryStateView
            reading={decisions}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune décision enregistrée pour cette mission."
            onRetry={refresh}
          >
            {(items) => (
              <ul className="space-list">
                {items.map((item) => (
                  <li key={item.id} className="space-list-row">
                    <div>
                      <strong>{item.title}</strong>
                      {item.reason ? <p className="space-subtitle">{item.reason}</p> : null}
                    </div>
                    <span className="badge">{formatEnumLabel(item.status)}</span>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
          <div className="space-form-grid">
            <label className="space-field">
              <span>Décision</span>
              <select
                className="control-input"
                value={verdict}
                onChange={(event) => {
                  const next = VERDICTS.find((item) => item.value === event.currentTarget.value);
                  if (next) setVerdict(next.value);
                  setConfirmed(null);
                }}
              >
                {VERDICTS.map((item) => (
                  <option key={item.value} value={item.value}>
                    {item.label}
                  </option>
                ))}
              </select>
            </label>
            <label className="space-field">
              <span>Motif de la décision</span>
              <input
                className="control-input"
                value={reason}
                onChange={(event) => {
                  setReasonDraft({ id: mission.id, value: event.currentTarget.value });
                  setConfirmed(null);
                }}
              />
            </label>
          </div>
          <label className="space-checkbox">
            <input
              type="checkbox"
              checked={confirmedRevision}
              onChange={(event) => {
                setConfirmed(
                  event.currentTarget.checked
                    ? { id: mission.id, revision: mission.revision }
                    : null,
                );
              }}
            />
            <span>Confirmer la décision explicite pour {mission.title}</span>
          </label>
          <div className="space-actions">
            <Button
              className="control-button control-button-primary"
              isDisabled={!canDecide || !confirmedRevision}
              onPress={() => {
                if (!projectId || !canDecide || !confirmedRevision) return;
                void command
                  .submit("RecordMissionDecision", {
                    projectId,
                    aggregateId: mission.id,
                    expectedRevision: mission.revision,
                    payload: {
                      subject_id: mission.id,
                      criteria_revision: mission.revision,
                      owner_ref: mission.ownerRef,
                      owner_epoch: mission.ownerEpoch,
                      verdict,
                      evidence_bundle_id: null,
                      reviewed_revision: mission.revision,
                      reason: reason.trim(),
                      confirmed_explicitly: true,
                    },
                  })
                  .then((applied) => {
                    if (applied) setConfirmed(null);
                  });
              }}
            >
              Confirmer décision mission
            </Button>
            <Button
              className="control-button"
              isDisabled={!canDecide}
              onPress={() => {
                if (!projectId || !canDecide) return;
                void command.submit("ReviseMission", {
                  projectId,
                  aggregateId: mission.id,
                  expectedRevision: mission.revision,
                  payload: { reason: reason.trim() },
                });
              }}
            >
              Proposer une révision
            </Button>
          </div>
        </section>
      ) : null}

      {alerts.state === "ready" && alerts.data.length > 0 ? (
        <section className="space-subcard" aria-label="Alertes du projet">
          <h3>Alertes</h3>
          <ul className="space-list">
            {alerts.data.map((alert) => (
              <li key={alert.id} className="space-list-row">
                <span>{alert.message}</span>
                <span className="badge badge-attention">{formatEnumLabel(alert.severity)}</span>
              </li>
            ))}
          </ul>
        </section>
      ) : (
        <details className="orchestration-disclosure">
          <summary>État des alertes</summary>
          {projectId ? (
            <QueryStateView
              reading={alerts}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucune alerte active."
              onRetry={refresh}
            >
              {() => null}
            </QueryStateView>
          ) : (
            <p className="space-empty-note">Aucun projet sélectionné.</p>
          )}
        </details>
      )}

      <CommandFeedbackBox
        state={command.state}
        testId="missions-command-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
      <ParityOperationDrawer
        spaceId="conversations"
        transport={transport}
        projectId={projectId}
        defaultAggregateId={mission?.id ?? null}
      />
    </section>
  );
}

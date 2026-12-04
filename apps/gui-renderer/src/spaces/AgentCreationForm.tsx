// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import type { MissionRow } from "../components/hierarchyData";
import { decodeSearchEventsPage } from "../ipc/connectedProjections";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  decodeRecordList,
  formatEnumLabel,
  isValidUuid,
  readOptionalNumber,
  readOptionalString,
  readString,
  useSpaceCommand,
} from "./shared";
import { isOrchestrationCommandLocked } from "./useOrchestrationCommand";

function decodeTaskOptions(value: unknown) {
  return decodeRecordList(value, ["tasks", "pending_tasks"]).flatMap((record) => {
    const id = readOptionalString(record, "task_id");
    const missionId = readOptionalString(record, "mission_id");
    return id && missionId
      ? [
          {
            id,
            missionId,
            title: readString(record, "title", "Tâche"),
            state: readString(record, "state", "unknown"),
            revision: readOptionalNumber(record, "revision"),
          },
        ]
      : [];
  });
}

export function AgentCreationForm({
  transport,
  projectId,
  mission,
  command,
  attempt,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  mission: MissionRow | null;
  command: ReturnType<typeof useSpaceCommand>;
  attempt: number;
}) {
  const [pickedTaskId, setPickedTaskId] = useState("");
  const [technicalTaskId, setTechnicalTaskId] = useState("");
  const [technicalRevision, setTechnicalRevision] = useState("");
  const request = useMemo<GuiQueryInput | null>(
    () => (projectId ? { project_id: projectId, payload: {} } : null),
    [projectId],
  );
  const overview = useIpcRead(transport, "GetOverview", request, decodeTaskOptions, attempt);
  const tasks =
    overview.state === "ready"
      ? overview.data.filter((task) => task.missionId === mission?.id)
      : [];
  const task = tasks.find((item) => item.id === pickedTaskId) ?? null;
  const taskId = technicalTaskId.trim() || task?.id || "";
  const eventRequest = useMemo<GuiQueryInput | null>(
    () =>
      projectId && isValidUuid(taskId) && task?.revision == null
        ? { project_id: projectId, payload: { aggregate_id: taskId, page_size: 1 } }
        : null,
    [projectId, task?.revision, taskId],
  );
  const taskEvents = useIpcRead(
    transport,
    "SearchEvents",
    eventRequest,
    decodeSearchEventsPage,
    attempt,
  );
  const observedRevision =
    taskEvents.state === "ready"
      ? taskEvents.data.items.find(({ envelope }) => envelope.aggregate_id === taskId)?.envelope
          .aggregate_revision
      : undefined;
  const taskRevision = technicalRevision
    ? Number(technicalRevision)
    : (task?.revision ?? observedRevision);
  const canCreate = Boolean(
    projectId &&
    mission?.projectId === projectId &&
    isValidUuid(taskId) &&
    taskRevision !== undefined &&
    Number.isSafeInteger(taskRevision) &&
    taskRevision > 0,
  );

  return (
    <form
      className="space-subcard space-form-stack"
      aria-label="Ajouter un agent"
      onSubmit={(event) => {
        event.preventDefault();
        if (
          !canCreate ||
          !projectId ||
          !mission ||
          taskRevision === undefined ||
          isOrchestrationCommandLocked(command.state)
        )
          return;
        void command.submit("CreateAgent", {
          projectId,
          aggregateId: newUuid(),
          expectedRevision: 0,
          payload: {
            mission_id: mission.id,
            mission_revision: mission.revision,
            task_id: taskId,
            task_revision: taskRevision,
          },
        });
      }}
    >
      <h3>Choisir la tâche de l’agent</h3>
      <SmartField
        label="Tâche"
        placeholder="Rechercher par nom"
        value={pickedTaskId}
        options={tasks.map((item, index) => ({
          value: item.id,
          label:
            /\S+ \([^)]+\)$/.test(item.title) || isValidUuid(item.title) || item.title === "Tâche"
              ? `Tâche ${String(index + 1)}`
              : item.title,
          description: formatEnumLabel(item.state),
          keywords: [item.id, item.title],
        }))}
        onValueChange={(id) => {
          setPickedTaskId(id);
          setTechnicalTaskId("");
          setTechnicalRevision("");
        }}
        emptyMessage={
          overview.state === "error"
            ? "Catalogue des tâches indisponible."
            : "Aucune tâche proposée pour cette mission."
        }
      />
      {task && taskRevision === undefined && taskEvents.state !== "loading" ? (
        <p className="space-muted">
          La révision de la tâche est requise dans les détails techniques.
        </p>
      ) : null}
      <details className="space-muted">
        <summary>Détails techniques de la tâche</summary>
        <div className="space-form-grid">
          <label className="space-field">
            <span>Identifiant de tâche (task_id)</span>
            <input
              className="control-input mono"
              value={technicalTaskId || task?.id || ""}
              onChange={(event) => {
                setTechnicalTaskId(event.currentTarget.value);
                setPickedTaskId("");
                setTechnicalRevision("");
              }}
            />
          </label>
          <label className="space-field">
            <span>Révision de tâche</span>
            <input
              type="number"
              min={1}
              className="control-input mono"
              value={technicalRevision || taskRevision || ""}
              onChange={(event) => {
                setTechnicalRevision(event.currentTarget.value);
              }}
            />
          </label>
        </div>
      </details>
      <div className="space-actions">
        <Button
          type="submit"
          className="control-button control-button-primary"
          isDisabled={!canCreate || isOrchestrationCommandLocked(command.state)}
        >
          Créer agent
        </Button>
      </div>
    </form>
  );
}

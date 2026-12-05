// SPDX-License-Identifier: Apache-2.0
import { useMemo } from "react";
import { Button } from "react-aria-components";
import { ShellIcon } from "../components/ShellIcon";
import { decodeMissionRows, missionTitle } from "../components/hierarchyData";
import type { NavigationTarget } from "../ipc/navigationTarget";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { decodeRecordList, readOptionalString } from "./shared";

function decodeOpenRuns(value: unknown) {
  return decodeRecordList(value, ["items", "runs"]).flatMap((record) => {
    const id = readOptionalString(record, "run_id");
    const state = readOptionalString(record, "state");
    return id && state && ["prepared", "running", "paused", "blocked", "cancelling"].includes(state)
      ? [{ id, state }]
      : [];
  });
}

export function OverviewResume({
  transport,
  projectId,
  projectName,
  enabled,
  attempt,
  onOpenTarget,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  projectName: string | null;
  enabled: boolean;
  attempt: number;
  onOpenTarget: (target: NavigationTarget) => void;
}) {
  const request = useMemo<GuiQueryInput | null>(
    () => (enabled && projectId ? { project_id: projectId, payload: { page_size: 20 } } : null),
    [enabled, projectId],
  );
  const missionRequest = useMemo<GuiQueryInput | null>(
    () => (request ? { ...request, payload: { state: "active", page_size: 5 } } : null),
    [request],
  );
  const missions = useIpcRead(
    transport,
    "ListMissions",
    missionRequest,
    decodeMissionRows,
    attempt,
  );
  const runs = useIpcRead(transport, "ListRuns", request, decodeOpenRuns, attempt);
  const mission =
    missions.state === "ready" ? missions.data.find((item) => item.state === "active") : null;
  const run = runs.state === "ready" ? runs.data[0] : null;
  if (!mission && !run) return null;
  return (
    <section className="overview-resume" aria-label="Reprendre le travail du projet">
      <h3>Reprendre</h3>
      <div className="overview-resume-list">
        {run ? (
          <Button
            className="overview-resume-row"
            onPress={() => {
              onOpenTarget({ kind: "run", id: run.id, projectId, nonce: Date.now() });
            }}
          >
            <ShellIcon name="workflows" />
            <span>
              <strong>Exécution du workflow</strong>
              <span>
                {
                  {
                    prepared: "Prête",
                    running: "En cours",
                    paused: "En pause",
                    blocked: "Bloquée",
                    cancelling: "Annulation en cours",
                  }[run.state]
                }
              </span>
            </span>
            <span className="overview-resume-arrow" aria-hidden="true">
              ↗
            </span>
          </Button>
        ) : null}
        {mission ? (
          <Button
            className="overview-resume-row"
            onPress={() => {
              onOpenTarget({ kind: "mission", id: mission.id, projectId, nonce: Date.now() });
            }}
          >
            <ShellIcon name="conversations" />
            <span>
              <strong>{missionTitle(mission, 0, projectName ?? undefined)}</strong>
              <span>Mission active</span>
            </span>
            <span className="overview-resume-arrow" aria-hidden="true">
              ↗
            </span>
          </Button>
        ) : null}
      </div>
    </section>
  );
}

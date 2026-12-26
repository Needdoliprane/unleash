// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import type { MissionRow } from "../components/hierarchyData";
import {
  asRecord,
  decodeRecordList,
  formatEnumLabel,
  readOptionalString,
  readString,
} from "./shared";

function decodeDependencies(value: unknown) {
  const rows = decodeRecordList(value, ["items"]).flatMap((record) => {
    const id = readOptionalString(record, "dependency_id");
    const source = readOptionalString(record, "producer_mission_id");
    const destination = readOptionalString(record, "consumer_mission_id");
    return id && source && destination
      ? [
          {
            id,
            source,
            destination,
            state: readString(record, "state", "unknown"),
            evidence: readOptionalString(record, "satisfied_evidence_id"),
            resource: readOptionalString(record, "expected_resource_ref"),
          },
        ]
      : [];
  });
  return { rows, nextCursor: readOptionalString(asRecord(value), "next_cursor") };
}

export function MissionDependencies({
  transport,
  mission,
  missions,
  attempt,
  refresh,
  onSelectMission,
}: {
  transport: TransportAdapter;
  mission: MissionRow;
  missions: readonly MissionRow[];
  attempt: number;
  refresh: () => void;
  onSelectMission: (missionId: string) => void;
}) {
  const [opened, setOpened] = useState(false);
  const [selectedId, setSelectedId] = useState("");
  const [cursors, setCursors] = useState<{ from: string | null; to: string | null; page: number }>({
    from: null,
    to: null,
    page: 0,
  });
  const from = useMemo<GuiQueryInput | null>(
    () =>
      opened && (cursors.page === 0 || cursors.from)
        ? {
            project_id: mission.projectId,
            payload: {
              producer_mission_id: mission.id,
              page_size: 30,
              ...(cursors.from ? { opaque_cursor: cursors.from } : {}),
            },
          }
        : null,
    [cursors.from, cursors.page, mission.id, mission.projectId, opened],
  );
  const to = useMemo<GuiQueryInput | null>(
    () =>
      opened && (cursors.page === 0 || cursors.to)
        ? {
            project_id: mission.projectId,
            payload: {
              consumer_mission_id: mission.id,
              page_size: 30,
              ...(cursors.to ? { opaque_cursor: cursors.to } : {}),
            },
          }
        : null,
    [cursors.page, cursors.to, mission.id, mission.projectId, opened],
  );
  const outgoing = useIpcRead(transport, "ListDependencies", from, decodeDependencies, attempt);
  const incoming = useIpcRead(transport, "ListDependencies", to, decodeDependencies, attempt);
  const loading = Boolean(
    (from && outgoing.state === "loading") || (to && incoming.state === "loading"),
  );
  const failed = Boolean(
    (from && outgoing.state === "error") || (to && incoming.state === "error"),
  );
  const fromData = from && outgoing.state === "ready" ? outgoing.data : null;
  const toData = to && incoming.state === "ready" ? incoming.data : null;
  const rows = [
    ...new Map(
      [...(fromData?.rows ?? []), ...(toData?.rows ?? [])].map((row) => [row.id, row]),
    ).values(),
  ].filter((row) => row.source === mission.id || row.destination === mission.id);
  const selected = rows.find((row) => row.id === selectedId);
  const otherMission =
    selected &&
    missions.find(
      (item) =>
        item.id === (selected.source === mission.id ? selected.destination : selected.source),
    );
  function title(id: string) {
    return missions.find((item) => item.id === id)?.title ?? "Mission liée";
  }
  return (
    <details
      className="orchestration-disclosure"
      onToggle={(event) => {
        setOpened(event.currentTarget.open);
      }}
    >
      <summary>Dépendances de la mission</summary>
      {opened ? (
        <section className="space-stack space-mt-2" aria-label="Dépendances entre missions">
          {loading ? <p role="status">Chargement des dépendances…</p> : null}
          {failed ? (
            <div className="space-actions">
              <p role="alert">La lecture des dépendances est incomplète.</p>
              <Button className="control-button" onPress={refresh}>
                Réessayer
              </Button>
            </div>
          ) : null}
          {!loading && !failed && rows.length === 0 ? (
            <p>Aucune dépendance enregistrée pour cette mission.</p>
          ) : null}
          {rows.length ? (
            <ul className="mission-dependency-list">
              {rows.map((row) => (
                <li className="mission-dependency-row" key={row.id}>
                  <span>{title(row.source)}</span>
                  <Button
                    className="control-button mission-dependency-link"
                    aria-label={`Dépendance de ${title(row.source)} à ${title(row.destination)}`}
                    aria-pressed={selectedId === row.id}
                    onPress={() => {
                      setSelectedId((id) => (id === row.id ? "" : row.id));
                    }}
                  >
                    <svg width="26" height="16" viewBox="0 0 26 16" aria-hidden="true">
                      <path
                        d="M1 8h23m-6-6 6 6-6 6"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                      />
                    </svg>
                  </Button>
                  <span>{title(row.destination)}</span>
                </li>
              ))}
            </ul>
          ) : null}
          {selected ? (
            <section className="space-subcard space-stack" aria-label="Détail de la dépendance">
              <h4>
                {title(selected.source)} → {title(selected.destination)}
              </h4>
              <p>État · {formatEnumLabel(selected.state)}</p>
              {otherMission ? (
                <Button
                  className="control-button"
                  onPress={() => {
                    onSelectMission(otherMission.id);
                  }}
                >
                  Voir {otherMission.title}
                </Button>
              ) : null}
              <details className="space-muted">
                <summary>Détails techniques de la dépendance</summary>
                <dl className="space-kv-list">
                  <div>
                    <dt>Identifiant</dt>
                    <dd className="mono">{selected.id}</dd>
                  </div>
                  <div>
                    <dt>Productrice</dt>
                    <dd className="mono">{selected.source}</dd>
                  </div>
                  <div>
                    <dt>Consommatrice</dt>
                    <dd className="mono">{selected.destination}</dd>
                  </div>
                  {selected.resource ? (
                    <div>
                      <dt>Ressource attendue</dt>
                      <dd className="mono">{selected.resource}</dd>
                    </div>
                  ) : null}
                  {selected.evidence ? (
                    <div>
                      <dt>Preuve enregistrée</dt>
                      <dd className="mono">{selected.evidence}</dd>
                    </div>
                  ) : null}
                </dl>
              </details>
            </section>
          ) : null}
          {cursors.page > 0 || fromData?.nextCursor || toData?.nextCursor ? (
            <div className="space-actions">
              {cursors.page > 0 ? (
                <Button
                  className="control-button"
                  onPress={() => {
                    setSelectedId("");
                    setCursors({ from: null, to: null, page: 0 });
                  }}
                >
                  Première page
                </Button>
              ) : null}
              <Button
                className="control-button"
                isDisabled={loading || failed || !(fromData?.nextCursor || toData?.nextCursor)}
                onPress={() => {
                  setSelectedId("");
                  setCursors((previous) => ({
                    from: fromData?.nextCursor ?? null,
                    to: toData?.nextCursor ?? null,
                    page: previous.page + 1,
                  }));
                }}
              >
                Dépendances suivantes
              </Button>
            </div>
          ) : null}
        </section>
      ) : null}
    </details>
  );
}

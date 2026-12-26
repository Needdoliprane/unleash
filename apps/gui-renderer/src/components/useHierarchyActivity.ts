// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useMemo, useState } from "react";
import { buildEventPage } from "../data/m0Fixtures";
import { decodeActivitySnapshot, eventEnvelopeToTimelineItem } from "../ipc/connectedProjections";
import type {
  GuiQueryInput,
  StreamSubscription,
  TimelineEventItem,
  TransportAdapter,
} from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";

const LIMIT = 6;
const DEMO_EVENTS = buildEventPage(0, LIMIT, "", LIMIT).items;

export function useHierarchyActivity(
  transport: TransportAdapter,
  projectId: string | null,
  enabled: boolean,
  demo: boolean,
  attempt: number,
) {
  const request = useMemo<GuiQueryInput | null>(
    () => (enabled && !demo ? { project_id: projectId, payload: { limit: LIMIT } } : null),
    [demo, enabled, projectId],
  );
  const [live, setLive] = useState<{
    request: GuiQueryInput;
    events: TimelineEventItem[];
    unavailable: boolean;
    agentChanges: number;
    streamId: string | null;
    streamSnapshots: number;
    sequence: number;
    resetCount: number;
  } | null>(null);
  const current = request && live?.request === request ? live : null;
  const resetCount = current?.resetCount ?? 0;
  const readSnapshot = useCallback(
    (raw: unknown) => ({ ...decodeActivitySnapshot(raw), resetCount }),
    [resetCount],
  );
  const snapshot = useIpcRead(
    transport,
    "GetActivitySnapshot",
    request,
    readSnapshot,
    attempt + (current?.streamSnapshots ?? 0),
  );

  useEffect(() => {
    if (!request) {
      return;
    }
    const currentRequest = request;
    let active = true;
    let subscription: StreamSubscription | null = null;
    const setUnavailable = () => {
      if (active) {
        setLive((previous) => ({
          request: currentRequest,
          events: previous?.request === currentRequest ? previous.events : [],
          unavailable: true,
          agentChanges: previous?.request === currentRequest ? previous.agentChanges : 0,
          streamId: previous?.request === currentRequest ? previous.streamId : null,
          streamSnapshots: previous?.request === currentRequest ? previous.streamSnapshots : 0,
          sequence: previous?.request === currentRequest ? previous.sequence : 0,
          resetCount: previous?.request === currentRequest ? previous.resetCount : 0,
        }));
      }
    };
    void transport
      .subscribeEvents(
        { project_id: currentRequest.project_id ?? null, aggregate_id: null, batch_limit: 20 },
        (notification) => {
          if (!active) {
            return;
          }
          if (notification.kind === "disconnected") {
            setUnavailable();
            return;
          }
          if (notification.kind === "snapshot_loaded") {
            const streamId = notification.watermark.stream_id;
            setLive((previous) => {
              const scoped = previous?.request === currentRequest ? previous : null;
              const changedStream =
                scoped?.streamId !== undefined &&
                scoped.streamId !== null &&
                scoped.streamId !== streamId;
              const reset =
                changedStream ||
                Boolean(notification.resync_reason) ||
                notification.watermark.sequence < (scoped?.sequence ?? 0);
              return {
                request: currentRequest,
                sequence: notification.watermark.sequence,
                resetCount: (scoped?.resetCount ?? 0) + Number(reset),
                events: reset ? [] : (scoped?.events ?? []),
                unavailable: false,
                agentChanges: (scoped?.agentChanges ?? 0) + Number(reset),
                streamSnapshots: (scoped?.streamSnapshots ?? 0) + 1,
                streamId,
              };
            });
            return;
          }
          const streamId = notification.cursor.stream_id;
          const events = notification.events
            .filter(
              (event) =>
                event.stream_id === streamId &&
                (projectId === null || event.project_id === projectId),
            )
            .flatMap((event) => {
              const item = eventEnvelopeToTimelineItem(event);
              return item ? [item] : [];
            });
          const agentChanged = events.some(
            ({ envelope }) =>
              envelope.event_type.startsWith("Agent") ||
              envelope.event_type === "RoleVersionRevoked" ||
              typeof envelope.payload.agent_id === "string",
          );
          setLive((previous) => {
            const scoped = previous?.request === currentRequest ? previous : null;
            if (scoped?.streamId && scoped.streamId !== streamId) return previous;
            return {
              request: currentRequest,
              events: latestEvents([...events, ...(scoped?.events ?? [])]),
              unavailable: false,
              agentChanges: (scoped?.agentChanges ?? 0) + Number(agentChanged),
              streamSnapshots: scoped?.streamSnapshots ?? 0,
              sequence: notification.cursor.sequence,
              resetCount: scoped?.resetCount ?? 0,
              streamId,
            };
          });
        },
      )
      .then((created) => {
        if (active) {
          subscription = created;
        } else {
          created.close();
        }
      })
      .catch(setUnavailable);

    return () => {
      active = false;
      subscription?.close();
    };
  }, [attempt, projectId, request, transport]);

  const lastRead = snapshot.state === "ready" ? snapshot.data : snapshot.previousData;
  const snapshotEvents = lastRead?.resetCount === resetCount ? lastRead.recentEvents : [];
  const events = demo
    ? DEMO_EVENTS
    : request
      ? latestEvents([
          ...(current?.events ?? []),
          ...snapshotEvents.filter(
            ({ envelope }) =>
              (!current?.streamId || envelope.stream_id === current.streamId) &&
              (projectId === null || envelope.project_id === projectId),
          ),
        ])
      : [];

  return {
    events,
    state: demo || events.length > 0 ? "ready" : request ? snapshot.state : "idle",
    disconnected: current?.unavailable ?? false,
    resetCount,
    agentChanges: current?.agentChanges ?? 0,
    streamId: current?.streamId ?? null,
  };
}

function latestEvents(events: TimelineEventItem[]): TimelineEventItem[] {
  const byId = new Map(events.map((item) => [item.envelope.event_id, item]));
  return [...byId.values()]
    .sort((a, b) => b.envelope.sequence - a.envelope.sequence)
    .slice(0, LIMIT);
}

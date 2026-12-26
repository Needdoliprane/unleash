// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { Skeleton } from "./Skeleton";
import { Button, Input, Label, SearchField } from "react-aria-components";
import { buildEventPage, demoEventWindows } from "../data/m0Fixtures";
import {
  decodeActivitySnapshot,
  decodeSearchEventsPage,
  eventEnvelopeToTimelineItem,
} from "../ipc/connectedProjections";
import type {
  EventCursor,
  GuiQueryInput,
  StreamSubscription,
  TimelineEventItem,
  TransportAdapter,
} from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { ScrollText } from "lucide-react";
import { EmptyState } from "./ui/EmptyState";
import { StructuredDetailModal } from "./ui/StructuredDetailModal";
import { eventLabel as sharedEventLabel } from "./hierarchyData";
import { formatEnumLabel } from "../spaces/shared";
import "./VirtualRows.css";

type ConnectionStatusLabel = "connected" | "daemon non prêt" | "disconnected" | "connecting";

type TimelinePanelProps = {
  transport?: TransportAdapter;
  enabled?: boolean;
  demoMode?: boolean;
  compact?: boolean;
  connectionStatus?: ConnectionStatusLabel;
  projectId?: string | null;
  totalEvents?: number;
  pageSize?: number;
  laggingCount?: number | null;
  selectedEventId: string | null;
  onSelectEvent: (item: TimelineEventItem) => void;
  refreshSignal?: number;
};

const eventLabel = new Map([
  ["RunCreated", "Exécution préparée"],
  ["RunStarted", "Exécution démarrée"],
  ["RunPaused", "Exécution mise en pause"],
  ["RunResumed", "Exécution reprise"],
  ["RunCancelled", "Exécution annulée"],
  ["RunCompleted", "Exécution terminée"],
  ["WorkflowDraftCreated", "Brouillon créé"],
  ["WorkflowDraftValidated", "Brouillon vérifié"],
  ["WorkflowVersionPublished", "Version publiée"],
  ["MissionCreated", "Mission créée"],
  ["MissionAssigned", "Mission attribuée"],
  ["ProviderProfileConfigured", "Profil de modèle configuré"],
  ["ProjectCreated", "Projet créé"],
  ["ProjectRevised", "Projet mis à jour"],
]);

const relativeTime = new Intl.RelativeTimeFormat("fr", { numeric: "auto" });
const eventDate = new Intl.DateTimeFormat("fr", { dateStyle: "medium", timeStyle: "short" });

function TimelineEventCaption({ item, compact }: { item: TimelineEventItem; compact: boolean }) {
  const { event_type: eventType, occurred_at: date } = item.envelope;
  const badgeClass =
    item.severity === "danger"
      ? "badge-danger"
      : item.severity === "attention"
        ? "badge-attention"
        : "";
  if (!compact) {
    return (
      <>
        <span className="workflow-timeline-caption">{item.summary}</span>
        <span className={`badge ${badgeClass}`}>{formatEnumLabel(item.envelope.sensitivity)}</span>
      </>
    );
  }
  const timestamp = Date.parse(date);
  const elapsedMinutes = Math.round((timestamp - Date.now()) / 60_000);
  const when = Number.isFinite(timestamp)
    ? Math.abs(elapsedMinutes) < 60
      ? relativeTime.format(elapsedMinutes, "minute")
      : Math.abs(elapsedMinutes) < 24 * 60
        ? relativeTime.format(Math.round(elapsedMinutes / 60), "hour")
        : eventDate.format(timestamp)
    : null;
  const name = eventLabel.get(eventType) ?? sharedEventLabel(item);
  return (
    <>
      <span className="workflow-timeline-caption" title={name}>
        <span aria-hidden="true" className="workflow-event-dot" data-severity={item.severity} />
        {name}
      </span>
      {when ? (
        <time
          className="workflow-timeline-time"
          title={eventDate.format(timestamp)}
          dateTime={date}
        >
          {when}
        </time>
      ) : null}
    </>
  );
}

function DemoTimelinePanel({
  compact,
  totalEvents: sourceCount,
  pageSize: requestedSize,
  laggingCount,
  selectedEventId,
  onSelectEvent,
}: {
  compact: boolean;
  totalEvents: number;
  pageSize: number;
  laggingCount: number | null;
  selectedEventId: string | null;
  onSelectEvent: (item: TimelineEventItem) => void;
}) {
  const titleId = useId();
  const [requestedOffset, setPageOffset] = useState(0);
  const [filterInput, setFilterInput] = useState("");
  const [committedFilter, setCommittedFilter] = useState("");
  const [isComposing, setIsComposing] = useState(false);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);

  const pageSize = Math.min(200, Math.max(1, requestedSize));
  const windows = useMemo(
    () => demoEventWindows(committedFilter, sourceCount, pageSize),
    [committedFilter, sourceCount, pageSize],
  );
  const totalEvents = windows?.total ?? sourceCount;
  const lastOffset = Math.max(0, Math.floor((totalEvents - 1) / pageSize) * pageSize);
  const pageOffset = Math.min(lastOffset, Math.floor(requestedOffset / pageSize) * pageSize);
  const start = windows ? (windows.starts[pageOffset / pageSize] ?? sourceCount) : pageOffset;
  const page = useMemo(
    () => buildEventPage(start, pageSize, committedFilter, sourceCount),
    [start, pageSize, committedFilter, sourceCount],
  );

  const virtualizer = useVirtualizer({
    count: page.items.length,
    getScrollElement: () => scrollContainerRef.current,
    estimateSize: () => 38,
    getItemKey: (index) => page.items[index]?.envelope.event_id ?? index,
    measureElement: (element, entry) =>
      entry?.borderBoxSize[0]?.blockSize || element.getBoundingClientRect().height || 38,
    overscan: 10,
    initialRect: { width: 640, height: 300 },
    observeElementRect: (instance, cb) => {
      const el = instance.scrollElement;
      if (!el) {
        cb({ width: 640, height: 300 });
        return () => {};
      }
      const update = (): void => {
        const rect = el.getBoundingClientRect();
        cb(
          rect.height > 0
            ? { width: rect.width, height: rect.height }
            : { width: 640, height: 300 },
        );
      };
      update();
      const observer = new ResizeObserver(update);
      observer.observe(el);
      return () => {
        observer.disconnect();
      };
    },
  });

  const canPrev = pageOffset > 0;
  const canNext = pageOffset + pageSize < totalEvents;

  return (
    <section
      className={
        compact ? "panel-card workflow-timeline readable-timeline" : "panel-card readable-timeline"
      }
      aria-labelledby={titleId}
    >
      <div className="panel-header">
        <div>
          <h2 id={titleId} className="panel-title">
            {compact
              ? "Journal du projet"
              : `Timeline des événements (${totalEvents.toLocaleString("fr-FR")} total, page de ${String(page.items.length)})`}
          </h2>
          <div className="header-meta panel-meta-offset">
            {compact ? (
              <details className="workflow-timeline-details">
                <summary>État du journal</summary>
                <span className="badge mono">Curseur : seq {page.cursor.sequence}</span>
                <span className="badge">
                  Fenêtre : {totalEvents ? pageOffset + 1 : 0}..
                  {Math.min(totalEvents, pageOffset + pageSize)}
                </span>
              </details>
            ) : (
              <>
                <span className="badge mono">Curseur : seq {page.cursor.sequence}</span>
                <span className="badge">
                  Fenêtre : {totalEvents ? pageOffset + 1 : 0}..
                  {Math.min(totalEvents, pageOffset + pageSize)}
                </span>
              </>
            )}
            {laggingCount !== null && laggingCount > 0 ? (
              <span className="badge badge-attention" role="status">
                Flux retardé : {laggingCount} en attente
              </span>
            ) : (
              <span className="badge badge-success">Flux à jour (backpressure 0)</span>
            )}
          </div>
        </div>

        <SearchField
          aria-label="Filtrer les événements de la timeline"
          value={filterInput}
          onChange={(nextValue) => {
            setFilterInput(nextValue);
            if (!isComposing) {
              setCommittedFilter(nextValue);
              setPageOffset(0);
            }
          }}
        >
          <Label className="filter-label">Filtrer</Label>
          <Input
            className="control-input"
            placeholder="Type, lot, séquence..."
            data-testid="timeline-filter-input"
            onCompositionStart={() => {
              setIsComposing(true);
            }}
            onCompositionEnd={(event) => {
              setIsComposing(false);
              setCommittedFilter(event.currentTarget.value);
              setPageOffset(0);
            }}
          />
        </SearchField>
      </div>

      <div
        ref={scrollContainerRef}
        className="virtual-scroll"
        role="list"
        aria-label="Journal d'événements paginé"
        data-testid="timeline-scroll"
      >
        <div
          style={{
            height: `${String(virtualizer.getTotalSize())}px`,
            width: "100%",
            position: "relative",
          }}
        >
          {virtualizer.getVirtualItems().map((virtualRow) => {
            const item = page.items[virtualRow.index];
            if (!item) {
              return null;
            }
            const isSelected = item.envelope.event_id === selectedEventId;
            return (
              <div
                key={item.envelope.event_id}
                ref={virtualizer.measureElement}
                data-index={virtualRow.index}
                role="listitem"
                className="virtual-row-slot"
                style={{
                  transform: `translateY(${String(virtualRow.start)}px)`,
                }}
              >
                <button
                  type="button"
                  aria-pressed={isSelected}
                  data-selected={isSelected}
                  data-testid={`event-row-${String(item.envelope.sequence)}`}
                  className="virtual-row timeline-measured-row"
                  onClick={() => {
                    onSelectEvent(item);
                  }}
                >
                  <TimelineEventCaption item={item} compact={compact} />
                </button>
              </div>
            );
          })}
        </div>
      </div>

      <div className="timeline-pagination">
        <div className="timeline-pagination-actions">
          <Button
            className="control-button"
            isDisabled={!canPrev}
            onPress={() => {
              setPageOffset(Math.max(0, pageOffset - pageSize));
            }}
          >
            Page précédente
          </Button>
          <Button
            className="control-button"
            isDisabled={!canNext}
            onPress={() => {
              setPageOffset(Math.min(lastOffset, pageOffset + pageSize));
            }}
          >
            Page suivante
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              setPageOffset(lastOffset);
            }}
          >
            Fin ({totalEvents.toLocaleString("fr-FR").replace(/[\u202f\u00a0]/g, " ")})
          </Button>
        </div>
        {compact ? null : (
          <span className="mono">
            Cache borné : {page.items.length} / {pageSize} max par page
          </span>
        )}
      </div>
    </section>
  );
}

type TimelinePage = { cursor: string; beforeSequence: number | undefined };

function ConnectedTimelinePanel({
  compact,
  transport,
  enabled,
  connectionStatus,
  projectId,
  pageSize,
  laggingCount,
  selectedEventId,
  onSelectEvent,
  refreshSignal,
}: {
  compact: boolean;
  transport: TransportAdapter | undefined;
  enabled: boolean;
  connectionStatus: ConnectionStatusLabel;
  projectId: string | null;
  pageSize: number;
  laggingCount: number | null;
  selectedEventId: string | null;
  onSelectEvent: (item: TimelineEventItem) => void;
  refreshSignal: number;
}) {
  const titleId = useId();
  const [attempt, setAttempt] = useState(0);
  const [filterInput, setFilterInput] = useState("");
  const [committedFilter, setCommittedFilter] = useState("");
  const [isComposing, setIsComposing] = useState(false);
  const [activeCursor, setActiveCursor] = useState<TimelinePage | null>(null);
  const [cursorHistory, setCursorHistory] = useState<Array<TimelinePage | null>>([]);
  const [liveState, setLiveState] = useState<{
    key: string;
    events: TimelineEventItem[];
    watermark: EventCursor | null;
    streamStatus: "connecting" | "live" | "disconnected" | "unavailable";
    disconnectReason: string | null;
  }>(() => ({
    key: "",
    events: [],
    watermark: null,
    streamStatus: "connecting",
    disconnectReason: null,
  }));
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);

  const [inspectedItem, setInspectedItem] = useState<TimelineEventItem | null>(null);
  const [readRevision, setReadRevision] = useState(0);
  const effectiveAttempt = attempt + refreshSignal;
  const shouldRead = Boolean(transport && enabled && connectionStatus === "connected");
  const streamKey = `${projectId ?? "all"}:${String(effectiveAttempt)}`;

  const activityReq = useMemo<GuiQueryInput | null>(
    () => (shouldRead ? { project_id: projectId, payload: { limit: pageSize } } : null),
    [pageSize, projectId, shouldRead],
  );
  const searchReq = useMemo<GuiQueryInput | null>(() => {
    if (!shouldRead) {
      return null;
    }
    const payload: Record<string, unknown> = { page_size: pageSize };
    if (committedFilter.trim().length > 0) {
      payload.query = committedFilter.trim();
    }
    if (activeCursor !== null) {
      payload.opaque_cursor = activeCursor.cursor;
      if (activeCursor.beforeSequence !== undefined) {
        payload.before_sequence = activeCursor.beforeSequence;
      }
    }
    return { project_id: projectId, payload };
  }, [activeCursor, committedFilter, pageSize, projectId, shouldRead]);

  const dummyTransport = useMemo<TransportAdapter>(
    () =>
      transport ?? {
        executeQuery: () => Promise.reject(new Error("Transport IPC absent")),
        submitCommand: () => Promise.reject(new Error("Transport IPC absent")),
        subscribeEvents: () => Promise.reject(new Error("Transport IPC absent")),
        renderMarkdownAst: () => Promise.reject(new Error("Transport IPC absent")),
        listExposedOperations: () => Promise.resolve([]),
      },
    [transport],
  );

  const activityRead = useIpcRead(
    dummyTransport,
    "GetActivitySnapshot",
    activityReq,
    decodeActivitySnapshot,
    effectiveAttempt + readRevision,
  );
  const searchRead = useIpcRead(
    dummyTransport,
    "SearchEvents",
    searchReq,
    decodeSearchEventsPage,
    effectiveAttempt + readRevision,
  );

  useEffect(() => {
    if (!shouldRead || !transport) {
      return;
    }
    let cancelled = false;
    let subscription: StreamSubscription | null = null;
    let lastCursor: EventCursor | null = null;
    void transport
      .subscribeEvents(
        { project_id: projectId, aggregate_id: null, batch_limit: Math.min(200, pageSize) },
        (notification) => {
          if (cancelled) {
            return;
          }
          if (notification.kind === "snapshot_loaded") {
            const resumes =
              !notification.resync_reason &&
              lastCursor?.stream_id === notification.watermark.stream_id &&
              lastCursor.sequence <= notification.watermark.sequence;
            if (!resumes && (lastCursor !== null || notification.resync_reason)) {
              // Refresh the page independently, without opening another subscription.
              setActiveCursor(null);
              setCursorHistory([]);
              setInspectedItem(null);
              setReadRevision((revision) => revision + 1);
            }
            lastCursor = notification.watermark;
            setLiveState((prev) => ({
              key: streamKey,
              events: prev.key === streamKey && resumes ? prev.events : [],
              watermark: notification.watermark,
              streamStatus: "live",
              disconnectReason: notification.resync_reason,
            }));
          } else if (notification.kind === "events") {
            lastCursor = notification.cursor;
            const incoming = notification.events.flatMap((ev) => {
              const item = eventEnvelopeToTimelineItem(ev);
              return item ? [item] : [];
            });
            setLiveState((prev) => {
              const base = prev.key === streamKey ? prev.events : [];
              const seen = new Set(base.map((item) => item.envelope.event_id));
              const merged = [
                ...incoming.filter((i) => !seen.has(i.envelope.event_id)),
                ...base,
              ].sort((a, b) => b.envelope.sequence - a.envelope.sequence);
              return {
                key: streamKey,
                events: merged.slice(0, pageSize),
                watermark: notification.cursor,
                streamStatus: "live",
                disconnectReason: null,
              };
            });
          } else {
            setLiveState((prev) => ({
              key: streamKey,
              events: prev.key === streamKey ? prev.events : [],
              watermark: prev.key === streamKey ? prev.watermark : null,
              streamStatus: "disconnected",
              disconnectReason: notification.reason,
            }));
          }
        },
      )
      .then((sub) => {
        if (cancelled) {
          sub.close();
          return;
        }
        subscription = sub;
        lastCursor ??= sub.cursor;
        setLiveState((prev) => ({
          key: streamKey,
          events: prev.key === streamKey ? prev.events : [],
          watermark: prev.key === streamKey ? (prev.watermark ?? sub.cursor) : sub.cursor,
          streamStatus:
            prev.key === streamKey && prev.streamStatus === "disconnected"
              ? "disconnected"
              : "live",
          disconnectReason: prev.key === streamKey ? prev.disconnectReason : null,
        }));
      })
      .catch(() => {
        if (!cancelled) {
          setLiveState((prev) => ({
            key: streamKey,
            events: prev.key === streamKey ? prev.events : [],
            watermark: prev.key === streamKey ? prev.watermark : null,
            streamStatus: "unavailable",
            disconnectReason: null,
          }));
        }
      });

    return () => {
      cancelled = true;
      subscription?.close();
    };
  }, [pageSize, projectId, shouldRead, streamKey, transport]);

  const activeLiveEvents = useMemo(
    () => (liveState.key === streamKey ? liveState.events : []),
    [liveState, streamKey],
  );
  const activeWatermark = liveState.key === streamKey ? liveState.watermark : null;
  const activeStreamStatus = liveState.key === streamKey ? liveState.streamStatus : "connecting";
  const activeDisconnectReason = liveState.key === streamKey ? liveState.disconnectReason : null;

  const { items, nextCursor, isLoading, hasError } = useMemo(() => {
    if (!shouldRead) {
      return { items: [], nextCursor: null as string | null, isLoading: false, hasError: false };
    }
    const needle = committedFilter.trim().toLowerCase();
    // Match the fields searched by SearchEvents. JSON number spelling and integer
    // property order may differ after decoding in JavaScript.
    const matchesNeedle = (item: TimelineEventItem): boolean =>
      !needle ||
      [item.envelope.event_type, item.envelope.actor_ref, JSON.stringify(item.envelope.payload)]
        .join(" ")
        .toLowerCase()
        .includes(needle);

    // Both reads are newest first. A late reply can already cover the live arrivals.
    const mergeFirstPage = (page: TimelineEventItem[]): TimelineEventItem[] => {
      const first = page[0]?.envelope;
      const newer = activeLiveEvents.filter(
        (live) =>
          matchesNeedle(live) &&
          (!first ||
            live.envelope.stream_id !== first.stream_id ||
            live.envelope.sequence > first.sequence) &&
          !page.some((item) => item.envelope.event_id === live.envelope.event_id),
      );
      return [...newer, ...page];
    };
    if (searchRead.state === "ready") {
      const serverItems = searchRead.data.items;
      const merged = activeCursor === null ? mergeFirstPage(serverItems) : serverItems;
      return {
        items: merged,
        nextCursor: searchRead.data.nextCursor,
        isLoading: false,
        hasError: false,
      };
    }

    const useRecent = activeCursor === null && needle === "";
    if (useRecent && activityRead.state === "ready") {
      const merged = mergeFirstPage(activityRead.data.recentEvents);
      return {
        items: merged,
        nextCursor: null as string | null,
        isLoading: false,
        hasError: false,
      };
    }

    if (searchRead.state === "error" && (!useRecent || activityRead.state === "error")) {
      return { items: [], nextCursor: null as string | null, isLoading: false, hasError: true };
    }

    return { items: [], nextCursor: null as string | null, isLoading: true, hasError: false };
  }, [activeCursor, activeLiveEvents, activityRead, committedFilter, searchRead, shouldRead]);

  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollContainerRef.current,
    estimateSize: () => 38,
    getItemKey: (index) => items[index]?.envelope.event_id ?? index,
    measureElement: (element, entry) =>
      entry?.borderBoxSize[0]?.blockSize || element.getBoundingClientRect().height || 38,
    overscan: 10,
    initialRect: { width: 640, height: 300 },
    observeElementRect: (instance, cb) => {
      const el = instance.scrollElement;
      if (!el) {
        cb({ width: 640, height: 300 });
        return () => {};
      }
      const update = (): void => {
        const rect = el.getBoundingClientRect();
        cb(
          rect.height > 0
            ? { width: rect.width, height: rect.height }
            : { width: 640, height: 300 },
        );
      };
      update();
      const observer = new ResizeObserver(update);
      observer.observe(el);
      return () => {
        observer.disconnect();
      };
    },
  });

  const handleRetry = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);

  const activeInspectableItem = useMemo(
    () =>
      selectedEventId === null
        ? (items[0] ?? null)
        : (items.find((entry) => entry.envelope.event_id === selectedEventId) ?? null),
    [items, selectedEventId],
  );

  const watermarkSeq =
    activeWatermark?.sequence ??
    (activityRead.state === "ready" ? activityRead.data.sequence : null) ??
    items.reduce((max, item) => Math.max(max, item.envelope.sequence), 0);

  const countLabel =
    nextCursor !== null ? `${String(items.length)}+ affichés` : String(items.length);
  const eventCount = items.length.toLocaleString("fr-FR");
  const eventPlural = items.length > 1 ? "s" : "";
  const compactEventCountLabel =
    `${eventCount} événement${eventPlural}` +
    (nextCursor !== null ? ` affiché${eventPlural} · suite disponible` : "");

  const metadata = (
    <>
      <span className="badge mono">
        Curseur : seq {connectionStatus === "connected" ? String(watermarkSeq) : "—"}
      </span>
      {activityRead.state === "ready" ? (
        <span className="badge mono">
          Exécutions : {String(activityRead.data.activeRuns)} · Terminaux :{" "}
          {String(activityRead.data.activeTerminals)} · Issues inconnues :{" "}
          {String(activityRead.data.unknownOutcomeActions)}
        </span>
      ) : null}
    </>
  );

  return (
    <section
      className={
        compact ? "panel-card workflow-timeline readable-timeline" : "panel-card readable-timeline"
      }
      aria-labelledby={titleId}
    >
      <div className="panel-header">
        <div>
          <h2 id={titleId} className="panel-title">
            {compact ? "Journal du projet" : `Timeline des événements (${countLabel})`}
          </h2>
          <div className="header-meta panel-meta-offset">
            {compact ? (
              <details className="workflow-timeline-details">
                <summary>État du journal</summary>
                <span className="badge">{compactEventCountLabel}</span>
                {metadata}
              </details>
            ) : (
              metadata
            )}
            {connectionStatus === "disconnected" || activeStreamStatus === "disconnected" ? (
              <span className="badge badge-danger" role="status">
                Flux interrompu
                {activeDisconnectReason ? ` : ${activeDisconnectReason}` : " (service déconnecté)"}
              </span>
            ) : connectionStatus === "connected" && activeStreamStatus === "unavailable" ? (
              <span className="badge badge-attention" role="status">
                Flux temps réel indisponible
              </span>
            ) : laggingCount !== null && laggingCount > 0 ? (
              <span className="badge badge-attention" role="status">
                Flux retardé : {laggingCount} en attente
              </span>
            ) : connectionStatus === "connected" && activeStreamStatus === "live" ? (
              <span className="badge badge-success">Flux temps réel actif</span>
            ) : connectionStatus === "connected" ? (
              <span className="badge" role="status">
                Connexion au flux…
              </span>
            ) : (
              <span className="badge">
                {connectionStatus === "connecting" ? "Connexion…" : "Service en démarrage"}
              </span>
            )}
          </div>
        </div>

        <div className="header-meta">
          <SearchField
            aria-label="Filtrer les événements de la timeline"
            value={filterInput}
            onChange={(nextValue) => {
              setFilterInput(nextValue);
              if (!isComposing) {
                setCommittedFilter(nextValue);
                setActiveCursor(null);
                setCursorHistory([]);
              }
            }}
          >
            <Label className="filter-label">Filtrer</Label>
            <Input
              className="control-input"
              placeholder="Type, acteur, contenu..."
              data-testid="timeline-filter-input"
              onCompositionStart={() => {
                setIsComposing(true);
              }}
              onCompositionEnd={(event) => {
                setIsComposing(false);
                setCommittedFilter(event.currentTarget.value);
                setActiveCursor(null);
                setCursorHistory([]);
              }}
            />
          </SearchField>
          {shouldRead ? (
            <Button className="control-button" onPress={handleRetry}>
              Actualiser
            </Button>
          ) : null}
          {activeInspectableItem ? (
            <Button
              className="control-button"
              data-testid="structured-detail-open-event"
              onPress={() => {
                setInspectedItem(activeInspectableItem);
              }}
            >
              Inspecter
            </Button>
          ) : selectedEventId && items.length > 0 ? (
            <span className="space-muted" role="status">
              Événement sélectionné hors de cette page.
            </span>
          ) : null}
        </div>
      </div>

      {connectionStatus === "disconnected" ? (
        <div className="space-error-box" role="alert" data-testid="timeline-disconnected">
          <span>Journal indisponible : service local déconnecté.</span>
        </div>
      ) : connectionStatus !== "connected" ? (
        <p className="space-empty-note" role="status" data-testid="timeline-waiting">
          {connectionStatus === "connecting"
            ? "Connexion au service local en cours pour charger les événements…"
            : "Service local en cours de préparation — lecture des événements en attente."}
        </p>
      ) : isLoading ? (
        <Skeleton variant="list" label="Chargement des événements…" testId="timeline-loading" />
      ) : hasError ? (
        <div className="space-error-box" role="alert" data-testid="timeline-error">
          <span>Journal indisponible : impossible de lire les événements.</span>
          <Button className="control-button" onPress={handleRetry}>
            Réessayer la lecture
          </Button>
        </div>
      ) : items.length === 0 ? (
        <div role="status" data-testid="timeline-empty">
          <EmptyState
            compact
            icon={<ScrollText size={18} strokeWidth={1.75} />}
            title={
              committedFilter.trim().length > 0
                ? `Aucun événement ne correspond au filtre « ${committedFilter.trim()} ».`
                : "Aucun événement enregistré pour le moment."
            }
            description={
              committedFilter.trim().length > 0
                ? "Essayez un autre mot-clé ou effacez le filtre."
                : "Les actions et exécutions du projet apparaîtront ici en temps réel."
            }
          />
        </div>
      ) : (
        <div
          ref={scrollContainerRef}
          className={items.length <= 5 ? "virtual-scroll virtual-scroll-compact" : "virtual-scroll"}
          style={
            items.length <= 5
              ? { height: `${String(Math.max(54, virtualizer.getTotalSize() + 8))}px` }
              : undefined
          }
          role="list"
          aria-label="Journal d'événements paginé"
          data-testid="timeline-scroll"
        >
          <div
            style={{
              height: `${String(virtualizer.getTotalSize())}px`,
              width: "100%",
              position: "relative",
            }}
          >
            {virtualizer.getVirtualItems().map((virtualRow) => {
              const item = items[virtualRow.index];
              if (!item) {
                return null;
              }
              const isSelected = item.envelope.event_id === selectedEventId;
              return (
                <div
                  key={item.envelope.event_id}
                  ref={virtualizer.measureElement}
                  data-index={virtualRow.index}
                  role="listitem"
                  className="virtual-row-slot"
                  style={{
                    transform: `translateY(${String(virtualRow.start)}px)`,
                  }}
                >
                  <button
                    type="button"
                    aria-pressed={isSelected}
                    data-selected={isSelected}
                    data-testid={`event-row-${String(item.envelope.sequence)}`}
                    className="virtual-row timeline-measured-row"
                    onClick={() => {
                      onSelectEvent(item);
                    }}
                  >
                    <TimelineEventCaption item={item} compact={compact} />
                  </button>
                </div>
              );
            })}
          </div>
        </div>
      )}

      <div className="timeline-pagination">
        <div className="timeline-pagination-actions">
          <Button
            className="control-button"
            isDisabled={cursorHistory.length === 0}
            onPress={() => {
              const prevCursor = cursorHistory[cursorHistory.length - 1] ?? null;
              setCursorHistory((hist) => hist.slice(0, -1));
              setActiveCursor(prevCursor);
            }}
          >
            Page précédente
          </Button>
          <Button
            className="control-button"
            isDisabled={nextCursor === null}
            onPress={() => {
              if (nextCursor === null) {
                return;
              }
              setCursorHistory((hist) => [...hist, activeCursor]);
              // Anchor the offset to the first server page, excluding newer live arrivals.
              const beforeSequence =
                activeCursor?.beforeSequence ??
                (searchRead.state === "ready"
                  ? searchRead.data.items[0]?.envelope.sequence
                  : undefined);
              setActiveCursor({ cursor: nextCursor, beforeSequence });
            }}
          >
            Page suivante
          </Button>
        </div>
        {compact ? null : (
          <span className="mono">
            Cache borné : {items.length} / {pageSize} max par page
          </span>
        )}
      </div>
      {inspectedItem ? (
        <StructuredDetailModal
          isOpen
          onClose={() => {
            setInspectedItem(null);
          }}
          title={
            eventLabel.get(inspectedItem.envelope.event_type) ?? sharedEventLabel(inspectedItem)
          }
          subtitle={inspectedItem.summary}
          badges={[
            {
              label:
                inspectedItem.severity === "danger"
                  ? "Critique"
                  : inspectedItem.severity === "attention"
                    ? "Attention"
                    : "Information",
              tone:
                inspectedItem.severity === "danger"
                  ? "danger"
                  : inspectedItem.severity === "attention"
                    ? "attention"
                    : "info",
            },
            {
              label: `Sensibilité : ${formatEnumLabel(inspectedItem.envelope.sensitivity)}`,
              tone: "default",
            },
          ]}
          fields={[
            { label: "Séquence", value: `#${String(inspectedItem.envelope.sequence)}` },
            { label: "Horodatage", value: null, timestamp: inspectedItem.envelope.occurred_at },
            { label: "Résumé", value: inspectedItem.summary },
            {
              label: "Type d’événement",
              value: formatEnumLabel(inspectedItem.envelope.event_type),
            },
          ]}
          rawData={inspectedItem.envelope}
        />
      ) : null}
    </section>
  );
}

export function TimelinePanel({
  transport,
  enabled = true,
  demoMode = false,
  compact = false,
  connectionStatus = "connected",
  projectId = null,
  totalEvents = 100_000,
  pageSize = 200,
  laggingCount = null,
  selectedEventId,
  onSelectEvent,
  refreshSignal = 0,
}: TimelinePanelProps) {
  if (demoMode) {
    return (
      <DemoTimelinePanel
        compact={compact}
        totalEvents={totalEvents}
        pageSize={pageSize}
        laggingCount={laggingCount}
        selectedEventId={selectedEventId}
        onSelectEvent={onSelectEvent}
      />
    );
  }

  if (!enabled && connectionStatus === "connected") {
    return <p role="status">Lecture du journal en attente.</p>;
  }

  return (
    <ConnectedTimelinePanel
      compact={compact}
      transport={transport}
      enabled={enabled}
      connectionStatus={connectionStatus}
      projectId={projectId}
      pageSize={pageSize}
      laggingCount={laggingCount}
      selectedEventId={selectedEventId}
      onSelectEvent={onSelectEvent}
      refreshSignal={refreshSignal}
    />
  );
}

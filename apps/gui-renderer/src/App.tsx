// SPDX-License-Identifier: Apache-2.0

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import { Button, Dialog, Modal, ModalOverlay } from "react-aria-components";
import { AgentTreePanel } from "./components/AgentTreePanel";
import { DiffAndReportPanel } from "./components/DiffAndReportPanel";
import { InspectorPanel } from "./components/InspectorPanel";
import { TerminalPanel } from "./components/TerminalPanel";
import { TimelinePanel } from "./components/TimelinePanel";
import {
  buildAgentTree,
  buildInitialReportAst,
  buildTenThousandLineDiff,
  M0_MISSION_SUMMARY,
  M0_SAMPLE_MARKDOWN_REPORT,
  M0_TERMINAL_INITIAL,
} from "./data/m0Fixtures";
import {
  decodeAgentTreeNodes,
  decodeConnectedGoals,
  decodeConnectedMissions,
  decodeDaemonOverview,
  decodeProcessTerminals,
  decodeReportSummaryList,
  decodeWorkspaceDiffOutcome,
  reportSnapshotToMarkdownAst,
  reportSummaryToMarkdownAst,
  resolveMissionDisplayHeading,
} from "./ipc/connectedProjections";
import { createTauriTransportAdapter, isDemoQueryParamEnabled } from "./ipc/tauriBridge";
import type {
  AgentNode,
  GuiQueryInput,
  MarkdownDocumentAst,
  PoolStatus,
  SpaceId,
  ThemeMode,
  TimelineEventItem,
  TransportAdapter,
} from "./ipc/types";
import { useIpcRead } from "./ipc/useIpcRead";
import {
  UI_PREFERENCES_CHANGED_EVENT,
  readShortcutModePreference,
  readUiScalePreference,
  type SpaceShortcutMode,
  type UiScalePercent,
} from "./ipc/uiPreferences";
import { AgentsSpace } from "./spaces/AgentsSpace";
import { KnowledgeSpace } from "./spaces/KnowledgeSpace";
import { MissionsSpace } from "./spaces/MissionsSpace";
import { OverviewSpace, decodeDaemonStatusSummary } from "./spaces/OverviewSpace";
import { ReportsSpace } from "./spaces/ReportsSpace";
import { SettingsSpace } from "./spaces/SettingsSpace";
import { StudioSpace } from "./spaces/StudioSpace";
import { TerminalsSpace } from "./spaces/TerminalsSpace";
import { WorkflowsSpace } from "./spaces/WorkflowsSpace";
import { WorkspacesSpace } from "./spaces/WorkspacesSpace";
import { PARITY_GROUPS, SPACE_DEFINITIONS, getSpaceDefinition } from "./spaces/registry";
import {
  asOptionalRecord,
  decodeRecordList,
  extractErrorDetails,
  formatEnumLabel,
  readOptionalString,
  useProjectDirectory,
} from "./spaces/shared";

const DAEMON_STATUS_REQUEST: GuiQueryInput = { project_id: null, payload: {} };
const DAEMON_HEALTH_POLL_MS = 3000;
const RECONNECT_BACKOFF_MS = [1500, 3000, 5000, 10_000] as const;

type HeaderConnectionState = "connected" | "daemon non prêt" | "disconnected" | "connecting";

function formatHeaderConnectionLabel(state: HeaderConnectionState): string {
  switch (state) {
    case "connected":
      return "connecté";
    case "daemon non prêt":
      return "daemon non prêt";
    case "disconnected":
      return "déconnecté";
    case "connecting":
      return "connexion…";
  }
}

function isTransportDisconnectError(error: unknown): boolean {
  const details = extractErrorDetails(error);
  if (details.code === "ServiceUnavailable" || details.code === "OutcomeUnknown") {
    return true;
  }
  if (details.code !== null && details.code !== "InternalFailure") {
    return false;
  }
  return /(?:connexion ipc|délai dépassé sur l'opération ipc|timeout ipc|client daemon non initialisé|erreur i\/o client ipc|issue inconnue pour la commande|erreur ipc backend|service indisponible|econnrefused|epipe|broken pipe|connection refused|socket[_ ]closed)/i.test(
    details.message,
  );
}

type RecoveryModeSummary = {
  readonly latestRestoreId: string | null;
  readonly latestBackupId: string | null;
  readonly latestRestoreState: string | null;
  readonly blockedReason: string | null;
  readonly targetAuthorityGeneration: string | null;
  readonly manifestCommandId: string | null;
  readonly frozenScopesCount: number;
  readonly recoveryReason: string | null;
};

function decodeRecoveryModeSummary(value: unknown): RecoveryModeSummary {
  const root = asOptionalRecord(value) ?? {};
  const rawRequests = Array.isArray(root.restore_requests)
    ? root.restore_requests
    : Array.isArray(root.requests)
      ? root.requests
      : null;
  const requests = rawRequests ? decodeRecordList(rawRequests) : [];
  const latestReq = requests.length > 0 ? (requests[requests.length - 1] ?? null) : null;
  const imports = Array.isArray(root.restore_imports) ? decodeRecordList(root.restore_imports) : [];
  const latestImport = imports.length > 0 ? (imports[imports.length - 1] ?? null) : null;
  const manifest = asOptionalRecord(root.maintenance_manifest);
  const frozenScopes = Array.isArray(root.frozen_scopes)
    ? decodeRecordList(root.frozen_scopes)
    : [];
  return {
    latestRestoreId: latestReq ? readOptionalString(latestReq, "restore_id") : null,
    latestBackupId: latestReq ? readOptionalString(latestReq, "backup_id") : null,
    latestRestoreState: latestReq ? readOptionalString(latestReq, "state") : null,
    blockedReason: latestReq ? readOptionalString(latestReq, "blocked_reason") : null,
    targetAuthorityGeneration: latestImport
      ? readOptionalString(latestImport, "target_authority_generation")
      : null,
    manifestCommandId: manifest ? readOptionalString(manifest, "command_id") : null,
    frozenScopesCount: frozenScopes.length,
    recoveryReason: readOptionalString(root, "reason"),
  };
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }
  if (target.isContentEditable) {
    return true;
  }
  const tag = target.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
    return true;
  }
  return Boolean(target.closest('[contenteditable="true"], .cm-editor, .xterm'));
}

function readNarrowNavMatches(): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  if (typeof window.matchMedia === "function" && window.matchMedia("(max-width: 800px)").matches) {
    return true;
  }
  return window.innerWidth > 0 && window.innerWidth <= 800;
}

function connectionBadgeClass(state: HeaderConnectionState): string {
  switch (state) {
    case "connected":
      return "badge badge-success";
    case "daemon non prêt":
      return "badge badge-attention";
    case "disconnected":
      return "badge badge-danger";
    case "connecting":
      return "badge";
  }
}

export type AppProps = {
  transport?: TransportAdapter;
  initialTheme?: ThemeMode;
  demoMode?: boolean;
  agentCount?: number;
  eventTotalCount?: number;
  diffLineCount?: number;
  initialReportAst?: MarkdownDocumentAst;
};

export function App({
  transport: providedTransport,
  initialTheme = "light",
  demoMode,
  agentCount = 1000,
  eventTotalCount = 100_000,
  diffLineCount = 10_000,
  initialReportAst,
}: AppProps) {
  const effectiveDemoMode = demoMode ?? isDemoQueryParamEnabled();
  const baseTransport = useMemo(
    () => providedTransport ?? createTauriTransportAdapter({ demoMode: effectiveDemoMode }),
    [effectiveDemoMode, providedTransport],
  );
  const [theme, setTheme] = useState<ThemeMode>(initialTheme);
  const [uiScale, setUiScale] = useState<UiScalePercent>(() => readUiScalePreference());
  const [shortcutMode, setShortcutMode] = useState<SpaceShortcutMode>(() =>
    readShortcutModePreference(),
  );
  const [activeSpace, setActiveSpace] = useState<SpaceId>("overview");
  const [connectedAttempt, setConnectedAttempt] = useState(0);
  const [healthProbeAttempt, setHealthProbeAttempt] = useState(0);
  const [transportDisconnectDetected, setTransportDisconnectDetected] = useState(false);
  const transportFailureSeqRef = useRef(0);
  const reconnectTimerRef = useRef<number | null>(null);
  const reconnectBackoffIndexRef = useRef(0);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteQuery, setPaletteQuery] = useState("");
  const [isNarrowNav, setIsNarrowNav] = useState<boolean>(() => readNarrowNavMatches());
  const [settingsSubView, setSettingsSubView] = useState<
    "profiles" | "guard_isolation" | "secrets" | "connectors" | "accessibility" | "maintenance"
  >("profiles");
  const [overviewFocusReq, setOverviewFocusReq] = useState<{
    readonly target: "create_project";
    readonly nonce: number;
  } | null>(null);
  const tabRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const paletteInputRef = useRef<HTMLInputElement | null>(null);
  const paletteDialogRef = useRef<HTMLDivElement | null>(null);
  const paletteOpenerRef = useRef<HTMLElement | null>(null);
  const wasPaletteOpenRef = useRef(false);

  const scheduleHealthProbe = useCallback((delayMs: number) => {
    if (reconnectTimerRef.current !== null) {
      return;
    }
    reconnectTimerRef.current = window.setTimeout(() => {
      reconnectTimerRef.current = null;
      setHealthProbeAttempt((n) => n + 1);
    }, delayMs);
  }, []);

  useEffect(
    () => () => {
      if (reconnectTimerRef.current !== null) {
        window.clearTimeout(reconnectTimerRef.current);
        reconnectTimerRef.current = null;
      }
    },
    [],
  );

  const transport = useMemo<TransportAdapter>(() => {
    const flagTransportDrop = (probeDelayMs: number): void => {
      transportFailureSeqRef.current += 1;
      setTransportDisconnectDetected(true);
      if (!effectiveDemoMode) {
        scheduleHealthProbe(probeDelayMs);
      }
    };
    return {
      async executeQuery(operation, request) {
        if (operation === "GetDaemonStatus") {
          const seqBefore = transportFailureSeqRef.current;
          try {
            const res = await baseTransport.executeQuery(operation, request);
            if (transportFailureSeqRef.current === seqBefore) {
              setTransportDisconnectDetected(false);
            }
            return res;
          } catch (error) {
            setTransportDisconnectDetected(true);
            throw error;
          }
        }
        try {
          return await baseTransport.executeQuery(operation, request);
        } catch (error) {
          if (isTransportDisconnectError(error)) {
            flagTransportDrop(80);
          }
          throw error;
        }
      },
      async submitCommand(operation, request) {
        try {
          return await baseTransport.submitCommand(operation, request);
        } catch (error) {
          if (isTransportDisconnectError(error)) {
            flagTransportDrop(80);
          }
          throw error;
        }
      },
      async subscribeEvents(request, onNotification) {
        try {
          return await baseTransport.subscribeEvents(request, (notification) => {
            onNotification(notification);
            if (notification.kind === "disconnected") {
              flagTransportDrop(150);
            }
          });
        } catch (error) {
          if (isTransportDisconnectError(error)) {
            flagTransportDrop(80);
          }
          throw error;
        }
      },
      renderMarkdownAst(markdown) {
        return baseTransport.renderMarkdownAst(markdown);
      },
      listExposedOperations() {
        return baseTransport.listExposedOperations();
      },
      ...(baseTransport.completeNativeSecretImport
        ? {
            completeNativeSecretImport(spec) {
              if (!baseTransport.completeNativeSecretImport) {
                return Promise.reject(new Error("Canal d'import natif indisponible."));
              }
              return baseTransport.completeNativeSecretImport(spec);
            },
          }
        : {}),
    };
  }, [baseTransport, effectiveDemoMode, scheduleHealthProbe]);

  useLayoutEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
  }, [theme]);

  useLayoutEffect(() => {
    document.documentElement.setAttribute("data-ui-scale", String(uiScale));
  }, [uiScale]);

  useEffect(() => {
    const syncPreferences = (): void => {
      setUiScale(readUiScalePreference());
      setShortcutMode(readShortcutModePreference());
    };
    window.addEventListener(UI_PREFERENCES_CHANGED_EVENT, syncPreferences);
    window.addEventListener("storage", syncPreferences);
    return () => {
      window.removeEventListener(UI_PREFERENCES_CHANGED_EVENT, syncPreferences);
      window.removeEventListener("storage", syncPreferences);
    };
  }, []);

  useEffect(() => {
    const updateOrientation = (): void => {
      setIsNarrowNav(readNarrowNavMatches());
    };
    updateOrientation();
    const media =
      typeof window.matchMedia === "function" ? window.matchMedia("(max-width: 800px)") : null;
    media?.addEventListener("change", updateOrientation);
    window.addEventListener("resize", updateOrientation);
    return () => {
      media?.removeEventListener("change", updateOrientation);
      window.removeEventListener("resize", updateOrientation);
    };
  }, []);

  const hasInspector =
    activeSpace === "overview" ||
    activeSpace === "agents" ||
    activeSpace === "conversations" ||
    activeSpace === "activity";

  const daemonStatus = useIpcRead(
    transport,
    "GetDaemonStatus",
    DAEMON_STATUS_REQUEST,
    decodeDaemonStatusSummary,
    connectedAttempt + healthProbeAttempt,
  );
  // Préserve le dernier statut prêt/mode lors des sondages de fond (loading + previousData)
  // afin de ne pas faire clignoter l'en-tête ni démonter/rouvrir TimelinePanel toutes les 3 s.
  const effectiveDaemonStatusData =
    daemonStatus.state === "ready"
      ? daemonStatus.data
      : daemonStatus.state === "loading"
        ? (daemonStatus.previousData ?? null)
        : null;
  const baseConnectionState: HeaderConnectionState =
    effectiveDaemonStatusData !== null
      ? effectiveDaemonStatusData.mode === "ready"
        ? "connected"
        : "daemon non prêt"
      : daemonStatus.state === "error"
        ? "disconnected"
        : "connecting";
  const connectionState: HeaderConnectionState = transportDisconnectDetected
    ? "disconnected"
    : baseConnectionState;
  const daemonReady = connectionState === "connected";

  const isReadOnlyRecovery =
    !effectiveDemoMode &&
    !transportDisconnectDetected &&
    effectiveDaemonStatusData?.mode === "read_only_recovery";
  const recoveryStatusReq = useMemo<GuiQueryInput | null>(
    () => (isReadOnlyRecovery ? DAEMON_STATUS_REQUEST : null),
    [isReadOnlyRecovery],
  );
  const recoveryStatusRead = useIpcRead(
    transport,
    "InspectRecovery",
    recoveryStatusReq,
    decodeRecoveryModeSummary,
    connectedAttempt + healthProbeAttempt,
  );

  const [demoReportAstOverride, setDemoReportAstOverride] = useState<MarkdownDocumentAst | null>(
    null,
  );
  const [liveStatus, setLiveStatus] = useState("OVPT Unleash prêt");

  const demoAgents = useMemo(
    () => (effectiveDemoMode ? buildAgentTree(agentCount) : []),
    [agentCount, effectiveDemoMode],
  );
  const demoDiff = useMemo(
    () => (effectiveDemoMode ? buildTenThousandLineDiff(diffLineCount) : null),
    [diffLineCount, effectiveDemoMode],
  );
  const demoReportAst = useMemo(
    () =>
      effectiveDemoMode
        ? (demoReportAstOverride ?? initialReportAst ?? buildInitialReportAst())
        : null,
    [demoReportAstOverride, effectiveDemoMode, initialReportAst],
  );

  // Projections réelles du daemon en mode connecté (désactivées si demoMode=true ou avant mode ready)
  const shouldFetchConnectedHome = !effectiveDemoMode && daemonReady;
  const connectedProjectsDir = useProjectDirectory(
    transport,
    null,
    connectedAttempt,
    shouldFetchConnectedHome,
  );
  const selectedProjectId = connectedProjectsDir.selectedProjectId;
  const selectedRepoId = connectedProjectsDir.selectedProject?.repositories[0]?.repoId ?? null;

  const connectedRootReq = useMemo<GuiQueryInput | null>(
    () => (shouldFetchConnectedHome ? { project_id: null, payload: {} } : null),
    [shouldFetchConnectedHome],
  );
  const connectedScopedReq = useMemo<GuiQueryInput | null>(
    () => (shouldFetchConnectedHome ? { project_id: selectedProjectId, payload: {} } : null),
    [selectedProjectId, shouldFetchConnectedHome],
  );

  const connectedOverviewRead = useIpcRead(
    transport,
    "GetOverview",
    connectedRootReq,
    decodeDaemonOverview,
    connectedAttempt,
  );
  const connectedGoalsRead = useIpcRead(
    transport,
    "ListGoals",
    connectedScopedReq,
    decodeConnectedGoals,
    connectedAttempt,
  );
  const connectedMissionsRead = useIpcRead(
    transport,
    "ListMissions",
    connectedScopedReq,
    decodeConnectedMissions,
    connectedAttempt,
  );
  const connectedAgentsRead = useIpcRead(
    transport,
    "ListAgents",
    connectedScopedReq,
    decodeAgentTreeNodes,
    connectedAttempt,
  );
  const connectedReportsRead = useIpcRead(
    transport,
    "ListReports",
    connectedScopedReq,
    decodeReportSummaryList,
    connectedAttempt,
  );
  const connectedProcessesRead = useIpcRead(
    transport,
    "ListProcesses",
    connectedScopedReq,
    decodeProcessTerminals,
    connectedAttempt,
  );

  const primaryConnectedMission =
    connectedMissionsRead.state === "ready" ? (connectedMissionsRead.data[0] ?? null) : null;
  const firstConnectedReport =
    connectedReportsRead.state === "ready" ? (connectedReportsRead.data[0] ?? null) : null;

  const connectedSnapshotReq = useMemo<GuiQueryInput | null>(() => {
    if (!shouldFetchConnectedHome || initialReportAst || !firstConnectedReport) {
      return null;
    }
    return {
      project_id: selectedProjectId,
      payload: { report_id: firstConnectedReport.reportId },
    };
  }, [firstConnectedReport, initialReportAst, selectedProjectId, shouldFetchConnectedHome]);
  const connectedSnapshotRead = useIpcRead(
    transport,
    "GetReportSnapshot",
    connectedSnapshotReq,
    reportSnapshotToMarkdownAst,
    connectedAttempt,
  );

  const connectedDiffReq = useMemo<GuiQueryInput | null>(() => {
    const worktreeId = primaryConnectedMission?.worktreeId ?? null;
    if (!shouldFetchConnectedHome || (!selectedRepoId && !worktreeId)) {
      return null;
    }
    const payload: Record<string, unknown> = {};
    if (selectedRepoId) {
      payload.repo_id = selectedRepoId;
    }
    if (worktreeId) {
      payload.worktree_id = worktreeId;
    }
    return { project_id: selectedProjectId, payload };
  }, [
    primaryConnectedMission?.worktreeId,
    selectedProjectId,
    selectedRepoId,
    shouldFetchConnectedHome,
  ]);
  const selectedProjectName = connectedProjectsDir.selectedProject?.name ?? null;
  const decodeConnectedDiff = useCallback(
    (value: unknown) => decodeWorkspaceDiffOutcome(value, selectedProjectName),
    [selectedProjectName],
  );
  const connectedDiffRead = useIpcRead(
    transport,
    "GetWorkspaceDiff",
    connectedDiffReq,
    decodeConnectedDiff,
    connectedAttempt,
  );

  const connectedAgents = useMemo(
    () => (connectedAgentsRead.state === "ready" ? connectedAgentsRead.data : []),
    [connectedAgentsRead],
  );
  const effectiveAgents = effectiveDemoMode ? demoAgents : connectedAgents;

  const connectedOverviewSummary =
    connectedOverviewRead.state === "ready"
      ? connectedOverviewRead.data
      : (connectedOverviewRead.previousData ?? null);

  const connectedPool = useMemo<PoolStatus | null>(() => {
    const ds = daemonStatus.state === "ready" ? daemonStatus.data : null;
    const ov = connectedOverviewSummary;
    const activeSlots = ov?.activeSlots ?? ds?.activeSlots ?? null;
    const configuredLimit = ov?.configuredLimit ?? ds?.configuredLimit ?? null;
    const hardMaxLimit = ov?.hardMaxLimit ?? ds?.hardMaxLimit ?? null;
    if (activeSlots === null || configuredLimit === null || hardMaxLimit === null) {
      return null;
    }
    return {
      activeSlots,
      configuredLimit,
      hardMaxLimit,
      controlReserve: ds?.controlReserve ?? null,
      queuedCount: null,
    };
  }, [connectedOverviewSummary, daemonStatus]);
  const effectivePool = effectiveDemoMode ? M0_MISSION_SUMMARY.pool : connectedPool;

  const connectedDiffOutcome =
    connectedDiffRead.state === "ready"
      ? connectedDiffRead.data
      : (connectedDiffRead.previousData ?? null);
  const effectiveDiff = effectiveDemoMode
    ? demoDiff
    : connectedDiffOutcome?.kind === "diff"
      ? connectedDiffOutcome.diff
      : null;

  const connectedReportAst = useMemo<MarkdownDocumentAst | null>(() => {
    if (initialReportAst) {
      return initialReportAst;
    }
    if (connectedSnapshotRead.state === "ready") {
      return connectedSnapshotRead.data;
    }
    if (firstConnectedReport) {
      return reportSummaryToMarkdownAst(firstConnectedReport);
    }
    return null;
  }, [connectedSnapshotRead, firstConnectedReport, initialReportAst]);
  const effectiveReportAst = effectiveDemoMode ? demoReportAst : connectedReportAst;

  const connectedTerminal = useMemo(
    () =>
      connectedProcessesRead.state === "ready" ? (connectedProcessesRead.data[0] ?? null) : null,
    [connectedProcessesRead],
  );
  const effectiveTerminal = effectiveDemoMode ? M0_TERMINAL_INITIAL : connectedTerminal;

  const [userSelectedAgent, setUserSelectedAgent] = useState<AgentNode | null>(null);
  const [selectedEvent, setSelectedEvent] = useState<TimelineEventItem | null>(null);

  const effectiveSelectedAgent = useMemo(() => {
    if (userSelectedAgent) {
      const stillPresent = effectiveAgents.find((a) => a.id === userSelectedAgent.id);
      if (stillPresent) {
        return stillPresent;
      }
      if (effectiveDemoMode) {
        return userSelectedAgent;
      }
    }
    if (effectiveDemoMode) {
      return effectiveAgents[0] ?? null;
    }
    return null;
  }, [effectiveAgents, effectiveDemoMode, userSelectedAgent]);

  const refreshConnectedHome = useCallback(() => {
    setConnectedAttempt((n) => n + 1);
  }, []);

  const prevConnectionStateRef = useRef<HeaderConnectionState>(connectionState);
  useEffect(() => {
    const prev = prevConnectionStateRef.current;
    prevConnectionStateRef.current = connectionState;
    if (
      !effectiveDemoMode &&
      connectionState === "connected" &&
      (prev === "disconnected" || prev === "daemon non prêt")
    ) {
      refreshConnectedHome();
    }
  }, [connectionState, effectiveDemoMode, refreshConnectedHome]);

  useEffect(() => {
    if (effectiveDemoMode || daemonStatus.state === "loading") {
      return;
    }
    const isHealthy = connectionState === "connected";
    if (isHealthy) {
      reconnectBackoffIndexRef.current = 0;
    }
    const delayMs = isHealthy
      ? DAEMON_HEALTH_POLL_MS
      : (RECONNECT_BACKOFF_MS[
          Math.min(reconnectBackoffIndexRef.current, RECONNECT_BACKOFF_MS.length - 1)
        ] ?? 5000);
    const timer = window.setTimeout(() => {
      if (!isHealthy) {
        reconnectBackoffIndexRef.current = Math.min(
          reconnectBackoffIndexRef.current + 1,
          RECONNECT_BACKOFF_MS.length - 1,
        );
      }
      setHealthProbeAttempt((n) => n + 1);
    }, delayMs);
    return () => {
      window.clearTimeout(timer);
    };
  }, [
    connectionState,
    daemonStatus.state,
    effectiveDemoMode,
    healthProbeAttempt,
    connectedAttempt,
  ]);

  const selectSpace = useCallback((spaceId: SpaceId) => {
    const def = getSpaceDefinition(spaceId);
    setActiveSpace(spaceId);
    setLiveStatus(`Espace actif : ${def.label}`);
  }, []);

  const openPalette = useCallback(() => {
    const activeEl = document.activeElement;
    paletteOpenerRef.current = activeEl instanceof HTMLElement ? activeEl : null;
    setPaletteOpen(true);
  }, []);

  const closePalette = useCallback(() => {
    setPaletteOpen(false);
  }, []);

  useEffect(() => {
    const onGlobalKeyDown = (event: globalThis.KeyboardEvent): void => {
      const keyLower = event.key.toLowerCase();
      if ((event.ctrlKey || event.metaKey) && (keyLower === "k" || keyLower === "p")) {
        event.preventDefault();
        if (paletteOpen) {
          closePalette();
        } else {
          openPalette();
        }
        return;
      }
      if (event.key === "Escape" && paletteOpen) {
        event.preventDefault();
        closePalette();
        return;
      }
      if (shortcutMode !== "disabled" && !paletteOpen && !isEditableTarget(event.target)) {
        const matchesModifier =
          shortcutMode === "single_key"
            ? !event.ctrlKey && !event.metaKey && !event.altKey
            : event.altKey && !event.ctrlKey && !event.metaKey;
        if (matchesModifier) {
          const digitMatch = /^Digit([0-9])$/.exec(event.code);
          const candidateKey = digitMatch ? digitMatch[1] : event.key;
          const matchedSpace = SPACE_DEFINITIONS.find((space) => space.shortcut === candidateKey);
          if (matchedSpace) {
            event.preventDefault();
            selectSpace(matchedSpace.id);
          }
        }
      }
    };
    window.addEventListener("keydown", onGlobalKeyDown);
    return () => {
      window.removeEventListener("keydown", onGlobalKeyDown);
    };
  }, [closePalette, openPalette, paletteOpen, selectSpace, shortcutMode]);

  useLayoutEffect(() => {
    if (paletteOpen) {
      wasPaletteOpenRef.current = true;
      paletteInputRef.current?.focus();
    } else if (wasPaletteOpenRef.current) {
      wasPaletteOpenRef.current = false;
      paletteOpenerRef.current?.focus();
    }
  }, [paletteOpen]);

  useEffect(() => {
    if (!paletteOpen) {
      return;
    }
    const dialogEl = paletteDialogRef.current;
    if (!dialogEl) {
      return;
    }
    const onDialogKeyDown = (event: globalThis.KeyboardEvent): void => {
      if (event.key !== "Tab") {
        return;
      }
      const focusables = Array.from(
        dialogEl.querySelectorAll<HTMLElement>(
          'button:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])',
        ),
      );
      if (focusables.length === 0) {
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last?.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first?.focus();
      }
    };
    dialogEl.addEventListener("keydown", onDialogKeyDown);
    return () => {
      dialogEl.removeEventListener("keydown", onDialogKeyDown);
    };
  }, [paletteOpen]);

  const handleTabKeyDown = (index: number, event: KeyboardEvent<HTMLButtonElement>): void => {
    let nextIndex: number | null = null;
    if (event.key === "ArrowDown" || event.key === "ArrowRight") {
      nextIndex = (index + 1) % SPACE_DEFINITIONS.length;
    } else if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
      nextIndex = (index - 1 + SPACE_DEFINITIONS.length) % SPACE_DEFINITIONS.length;
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = SPACE_DEFINITIONS.length - 1;
    }
    if (nextIndex === null) {
      return;
    }
    event.preventDefault();
    const targetSpace = SPACE_DEFINITIONS[nextIndex];
    if (targetSpace) {
      selectSpace(targetSpace.id);
      tabRefs.current[nextIndex]?.focus();
    }
  };

  const handleRefreshAstFromHost = async (): Promise<void> => {
    const parsed = await transport.renderMarkdownAst(M0_SAMPLE_MARKDOWN_REPORT);
    setDemoReportAstOverride(parsed);
    setLiveStatus(`AST Markdown recalculé côté hôte (${String(parsed.total_nodes)} nœuds)`);
  };

  const filteredPaletteGroups = useMemo(() => {
    const needle = paletteQuery.trim().toLowerCase().replace(/[éèê]/g, "e");
    if (!needle) {
      return PARITY_GROUPS.slice(0, 12);
    }
    return PARITY_GROUPS.filter((group) => {
      const normalizedTitle = group.title.toLowerCase().replace(/[éèê]/g, "e");
      return (
        group.id.toLowerCase().includes(needle) ||
        normalizedTitle.includes(needle) ||
        group.spaceId.toLowerCase().includes(needle) ||
        group.operations.some((op) => op.operation.toLowerCase().includes(needle)) ||
        (group.id === "PAR-OVERVIEW-01" &&
          (needle.includes("creer projet") || needle.includes("nouveau projet")))
      );
    }).slice(0, 15);
  }, [paletteQuery]);

  const activeSpaceDef = getSpaceDefinition(activeSpace);

  const overviewSummary = connectedOverviewSummary;
  const overviewError = connectedOverviewRead.state === "error";
  const projectsError = connectedProjectsDir.projectsRead.state === "error";
  const countersUnavailable = overviewError || projectsError;
  const connectedReportWithCost =
    connectedReportsRead.state === "ready"
      ? (connectedReportsRead.data.find((rep) => rep.costSummary !== null) ?? null)
      : null;

  const connectedCostLabel = (() => {
    if (overviewSummary?.cost) {
      const c = overviewSummary.cost;
      return `Coût : est. ${c.estimatedUsd} / eng. ${c.committedUsd} / conf. ${c.confirmedUsd}${c.hasUnknownUsage ? " (+ usage inconnu)" : ""}`;
    }
    if (overviewSummary?.costSummaryText) {
      return `Coût : ${overviewSummary.costSummaryText}`;
    }
    if (connectedReportWithCost?.costSummary) {
      return `Coût : ${connectedReportWithCost.costSummary}`;
    }
    return "Coût inconnu";
  })();

  const connectedMissionHeading = useMemo(() => {
    if (!primaryConnectedMission) {
      return null;
    }
    const goals = connectedGoalsRead.state === "ready" ? connectedGoalsRead.data : [];
    return resolveMissionDisplayHeading(primaryConnectedMission, selectedProjectName, goals);
  }, [connectedGoalsRead, primaryConnectedMission, selectedProjectName]);

  return (
    <div className="app-shell" data-theme={theme}>
      <header className="top-header">
        <div className="brand-group">
          <h1 className="brand-title">OVPT Unleash</h1>
          <span
            className={connectionBadgeClass(connectionState)}
            aria-live="polite"
            title="Protocole local unleash.ipc.v2"
            data-testid="connection-status-badge"
          >
            Connexion locale · {formatHeaderConnectionLabel(connectionState)}
          </span>
          {effectiveDemoMode ? (
            <span className="badge" data-testid="daemon-mode-badge">
              Mode : {formatEnumLabel(M0_MISSION_SUMMARY.mode)}
            </span>
          ) : daemonStatus.state === "ready" ? (
            <span className="badge" data-testid="daemon-mode-badge">
              Mode daemon : {formatEnumLabel(daemonStatus.data.mode)}
            </span>
          ) : null}
        </div>

        <div className="header-meta">
          <span
            className={effectiveDemoMode && activeSpace === "overview" ? "mono" : "sr-only"}
            role="status"
            aria-live="polite"
            data-testid="app-live-status"
          >
            {liveStatus}
          </span>
          {effectiveDemoMode && activeSpace === "overview" ? (
            <Button
              className="control-button"
              onPress={() => {
                void handleRefreshAstFromHost();
              }}
            >
              Rafraîchir AST Rust
            </Button>
          ) : null}
          <Button
            className="control-button"
            onPress={() => {
              openPalette();
            }}
          >
            Palette (Ctrl+K)
          </Button>
          <Button
            className="control-button"
            data-testid="theme-toggle"
            onPress={() => {
              setTheme((prev) => (prev === "light" ? "dark" : "light"));
            }}
          >
            Thème : {theme === "light" ? "Clair" : "Sombre"}
          </Button>
        </div>
      </header>

      {effectiveDemoMode ? (
        <div className="demo-mode-banner" role="note" data-testid="demo-mode-banner">
          <span className="badge badge-attention">Mode démo — données synthétiques</span>
          <span>
            Affichage explicite des fixtures M0 hors daemon (arbre, journal et diff synthétiques).
          </span>
        </div>
      ) : null}

      <ModalOverlay
        className="palette-backdrop"
        data-theme={theme}
        isOpen={paletteOpen}
        onOpenChange={(open) => {
          if (!open) {
            closePalette();
          }
        }}
        isDismissable
      >
        <Modal className="palette-modal" data-theme={theme}>
          <Dialog aria-label="Palette de commandes OVPT Unleash">
            <div ref={paletteDialogRef} data-theme={theme} className="palette-dialog panel-card">
              <div className="panel-header">
                <h2 className="panel-title">Palette de commandes et espaces</h2>
                <Button className="control-button" onPress={closePalette}>
                  Fermer (Échap)
                </Button>
              </div>
              <label className="space-field">
                <span>Filtrer un espace ou une action</span>
                <input
                  ref={paletteInputRef}
                  type="search"
                  className="control-input"
                  placeholder="Ex : Paramètres, Workflows, import de secret…"
                  value={paletteQuery}
                  onChange={(e) => {
                    setPaletteQuery(e.currentTarget.value);
                  }}
                />
              </label>
              <div className="palette-section">
                <h3>Espaces</h3>
                <div className="space-shortcuts">
                  {SPACE_DEFINITIONS.filter((s) => {
                    const q = paletteQuery.trim().toLowerCase();
                    return (
                      !q ||
                      s.label.toLowerCase().includes(q) ||
                      s.description.toLowerCase().includes(q) ||
                      s.parityGroupIds.some((id) => id.toLowerCase().includes(q))
                    );
                  }).map((space) => (
                    <Button
                      key={space.id}
                      className="control-button"
                      onPress={() => {
                        selectSpace(space.id);
                        closePalette();
                      }}
                    >
                      {space.label}
                    </Button>
                  ))}
                </div>
              </div>
              <div className="palette-section">
                <h3>Actions et commandes disponibles</h3>
                <ul className="space-list">
                  {filteredPaletteGroups.map((group) => (
                    <li key={group.id} className="space-list-row">
                      <div>
                        <span>{group.title}</span>
                        <details className="space-muted">
                          <summary>Détails techniques</summary>
                          <span className="mono">
                            {group.id} · {group.operations.map((op) => op.operation).join(", ")}
                          </span>
                        </details>
                      </div>
                      <Button
                        className="control-button"
                        onPress={() => {
                          selectSpace(group.spaceId);
                          if (group.id === "PAR-OVERVIEW-01") {
                            setOverviewFocusReq({ target: "create_project", nonce: Date.now() });
                          }
                          closePalette();
                        }}
                      >
                        Aller à {getSpaceDefinition(group.spaceId).label}
                      </Button>
                    </li>
                  ))}
                </ul>
              </div>
            </div>
          </Dialog>
        </Modal>
      </ModalOverlay>

      <div className="workspace-grid" data-space={activeSpace}>
        <nav className="sidebar-nav" aria-label="Espaces principaux OVPT Unleash">
          <div
            className="nav-list"
            role="tablist"
            aria-orientation={isNarrowNav ? "horizontal" : "vertical"}
          >
            {SPACE_DEFINITIONS.map((space, index) => {
              const isSelected = space.id === activeSpace;
              return (
                <button
                  key={space.id}
                  id={`space-tab-${space.id}`}
                  ref={(el) => {
                    tabRefs.current[index] = el;
                  }}
                  type="button"
                  role="tab"
                  aria-selected={isSelected}
                  aria-controls={`space-panel-${space.id}`}
                  tabIndex={isSelected ? 0 : -1}
                  data-selected={isSelected}
                  className="nav-button"
                  onKeyDown={(event) => {
                    handleTabKeyDown(index, event);
                  }}
                  onClick={() => {
                    selectSpace(space.id);
                  }}
                >
                  <span>{space.label}</span>
                  <kbd className="nav-shortcut" aria-hidden="true">
                    {space.shortcut}
                  </kbd>
                </button>
              );
            })}
          </div>
        </nav>

        <main className="main-column" aria-label={`Espace ${activeSpaceDef.label}`}>
          {SPACE_DEFINITIONS.map((space) => {
            const isActive = space.id === activeSpace;
            return (
              <div
                key={space.id}
                id={`space-panel-${space.id}`}
                role="tabpanel"
                aria-labelledby={`space-tab-${space.id}`}
                hidden={!isActive}
                className="space-tabpanel"
              >
                {!isActive ? null : space.id === "overview" ? (
                  <>
                    {effectiveDemoMode ? (
                      <section className="mission-header-card" aria-labelledby="mission-heading">
                        <h2 id="mission-heading" className="mission-title">
                          {M0_MISSION_SUMMARY.title}
                        </h2>
                        <p className="mission-objective">{M0_MISSION_SUMMARY.objective}</p>
                        <div className="status-strip">
                          <span className="badge">
                            Responsable : {M0_MISSION_SUMMARY.ownerLabel}
                          </span>
                          <span className="badge badge-danger">
                            {M0_MISSION_SUMMARY.blockedIntegrationNote}
                          </span>
                          <span className="badge badge-attention">
                            {M0_MISSION_SUMMARY.staleDocumentNote}
                          </span>
                          <span className="badge badge-unknown">
                            Coût : est. {M0_MISSION_SUMMARY.cost.estimatedUsd} / eng.{" "}
                            {M0_MISSION_SUMMARY.cost.committedUsd} / conf.{" "}
                            {M0_MISSION_SUMMARY.cost.confirmedUsd}
                            {M0_MISSION_SUMMARY.cost.hasUnknownUsage ? " (+ usage inconnu)" : ""}
                          </span>
                        </div>
                      </section>
                    ) : (
                      <section
                        className="mission-header-card"
                        aria-labelledby="mission-heading"
                        data-testid="connected-home-summary"
                      >
                        {connectionState === "disconnected" ? (
                          <>
                            <h2 id="mission-heading" className="mission-title">
                              Daemon Unleash déconnecté
                            </h2>
                            <p className="mission-objective">
                              Impossible de joindre le daemon local via <code>unleash.ipc.v2</code>.
                              Aucune métrique de mission ou de coût n&apos;est fabriquée hors
                              connexion.
                            </p>
                            <div className="status-strip" role="alert">
                              <span className="badge badge-danger">
                                Déconnecté — données indisponibles
                              </span>
                              <span className="badge badge-unknown">Coût : indisponible</span>
                              <Button className="control-button" onPress={refreshConnectedHome}>
                                Réessayer la connexion
                              </Button>
                            </div>
                          </>
                        ) : connectionState === "connecting" ? (
                          <>
                            <h2 id="mission-heading" className="mission-title">
                              Connexion au daemon Unleash…
                            </h2>
                            <p className="mission-objective">
                              Chargement de l&apos;état réel du daemon et de l&apos;accueil projet.
                            </p>
                            <div className="status-strip" role="status">
                              <span className="badge">Synchronisation initiale en cours</span>
                              <span className="badge">Coût : en attente</span>
                            </div>
                          </>
                        ) : connectionState === "daemon non prêt" ? (
                          isReadOnlyRecovery ? (
                            (() => {
                              const rec =
                                recoveryStatusRead.state === "ready"
                                  ? recoveryStatusRead.data
                                  : null;
                              const restoreStateLabel = rec?.latestRestoreState
                                ? formatEnumLabel(rec.latestRestoreState)
                                : "Reprise en lecture seule";
                              const restoredLocation = rec?.manifestCommandId
                                ? `data/restored/${rec.manifestCommandId}/`
                                : "data/restored/<command_id>/";
                              return (
                                <div data-testid="read-only-recovery-card">
                                  <h2 id="mission-heading" className="mission-title">
                                    Daemon verrouillé en reprise après restauration (lecture seule)
                                  </h2>
                                  <p className="mission-objective">
                                    {rec?.latestRestoreState === "handed_over"
                                      ? `La restauration est remise (handed_over) vers ${restoredLocation}${rec.targetAuthorityGeneration ? ` · nouvelle lignée ${rec.targetAuthorityGeneration}` : ""}. Cette instance reste en lecture seule et ne repasse pas automatiquement à Prêt : arrêtez ce daemon et redémarrez-le sur la base restaurée pour poursuivre les opérations.`
                                      : rec?.latestRestoreState === "blocked"
                                        ? `La restauration est bloquée : ${rec.blockedReason ?? "vérifiez l'inventaire des exécuteurs et les scopes gelés."}`
                                        : "Le daemon fonctionne exclusivement en mode reprise (lecture seule). Les mutations et créations sont suspendues jusqu'à la bascule manuelle et au redémarrage sur la lignée restaurée."}
                                  </p>
                                  <div className="status-strip" role="status">
                                    <span className="badge badge-attention">
                                      {restoreStateLabel}
                                    </span>
                                    <span className="badge">
                                      Mutations suspendues (lecture seule)
                                    </span>
                                    {rec && rec.frozenScopesCount > 0 ? (
                                      <span className="badge badge-danger">
                                        Scopes gelés : {String(rec.frozenScopesCount)}
                                      </span>
                                    ) : null}
                                    <Button
                                      className="control-button"
                                      onPress={() => {
                                        selectSpace("activity");
                                      }}
                                    >
                                      Ouvrir Activité &amp; Sauvegardes
                                    </Button>
                                    <Button
                                      className="control-button"
                                      onPress={refreshConnectedHome}
                                    >
                                      Actualiser l&apos;état
                                    </Button>
                                  </div>
                                  {rec ? (
                                    <details className="space-muted space-mt-2">
                                      <summary>Détails techniques</summary>
                                      <span className="mono">
                                        mode=read_only_recovery
                                        {rec.latestRestoreState
                                          ? ` · state=${rec.latestRestoreState}`
                                          : ""}
                                        {rec.recoveryReason
                                          ? ` · reason=${rec.recoveryReason}`
                                          : ""}
                                        {rec.latestRestoreId
                                          ? ` · restore_id=${rec.latestRestoreId}`
                                          : ""}
                                        {rec.latestBackupId
                                          ? ` · backup_id=${rec.latestBackupId}`
                                          : ""}
                                        {rec.targetAuthorityGeneration
                                          ? ` · target_lineage=${rec.targetAuthorityGeneration}`
                                          : ""}
                                      </span>
                                    </details>
                                  ) : null}
                                </div>
                              );
                            })()
                          ) : (
                            <>
                              <h2 id="mission-heading" className="mission-title">
                                Daemon en transition (
                                {daemonStatus.state === "ready"
                                  ? formatEnumLabel(daemonStatus.data.mode)
                                  : "non prêt"}
                                )
                              </h2>
                              <p className="mission-objective">
                                Les projections d&apos;accueil seront lues dès la disponibilité du
                                daemon.
                              </p>
                              <div className="status-strip" role="status">
                                <span className="badge badge-attention">
                                  En attente de disponibilité
                                </span>
                                <span className="badge">Coût : en attente</span>
                              </div>
                            </>
                          )
                        ) : (
                          <>
                            <h2 id="mission-heading" className="mission-title">
                              {primaryConnectedMission && connectedMissionHeading
                                ? connectedMissionHeading.displayTitle
                                : countersUnavailable && !overviewSummary
                                  ? "État des projets indisponible"
                                  : (overviewSummary?.projectsCount ??
                                        connectedProjectsDir.projects.length) === 0
                                    ? "Aucun projet ni mission active"
                                    : `Accueil connecté — ${String(overviewSummary?.projectsCount ?? connectedProjectsDir.projects.length)} projet(s)`}
                            </h2>
                            <p className="mission-objective">
                              {primaryConnectedMission
                                ? `Mission ${formatEnumLabel(primaryConnectedMission.state)} · propriétaire : ${primaryConnectedMission.ownerRef} (${formatEnumLabel(primaryConnectedMission.ownerKind)}) · complétion : ${formatEnumLabel(primaryConnectedMission.completionPolicy)}`
                                : countersUnavailable && !overviewSummary
                                  ? "Lecture des compteurs impossible depuis le daemon ; aucune valeur de remplacement n'est fabriquée."
                                  : "Aucune mission active dans la projection daemon. Créez un projet ou préparez une automatisation ci-dessous."}
                            </p>
                            {primaryConnectedMission ? (
                              <details className="space-muted" style={{ marginBottom: "8px" }}>
                                <summary>Détails techniques</summary>
                                <span className="mono">
                                  mission_id={primaryConnectedMission.missionId} · state=
                                  {primaryConnectedMission.state} · owner_kind=
                                  {primaryConnectedMission.ownerKind} · completion_policy=
                                  {primaryConnectedMission.completionPolicy} · rév{" "}
                                  {String(primaryConnectedMission.revision)}
                                </span>
                              </details>
                            ) : null}
                            <div className="status-strip">
                              {overviewSummary ? (
                                <span className="badge">
                                  Projets : {String(overviewSummary.projectsCount)} · Goals :{" "}
                                  {String(overviewSummary.activeGoalsCount)} · Missions :{" "}
                                  {String(overviewSummary.activeMissionsCount)} · Runs :{" "}
                                  {String(overviewSummary.activeRunsCount)}
                                  {countersUnavailable ? " (périmé)" : ""}
                                </span>
                              ) : !countersUnavailable ? (
                                <span className="badge" role="status">
                                  Chargement des compteurs…
                                </span>
                              ) : null}
                              {countersUnavailable ? (
                                <span className="badge badge-danger" role="alert">
                                  <span>Compteurs indisponibles · </span>
                                  <Button className="control-button" onPress={refreshConnectedHome}>
                                    Réessayer
                                  </Button>
                                </span>
                              ) : null}
                              {effectivePool ? (
                                <span className="badge badge-attention">
                                  Pool global : {effectivePool.activeSlots}/
                                  {effectivePool.configuredLimit} (max {effectivePool.hardMaxLimit})
                                </span>
                              ) : (
                                <span className="badge">Pool global : indisponible</span>
                              )}
                              {overviewSummary ? (
                                <span
                                  className={`badge ${
                                    overviewSummary.alerts.length > 0 ? "badge-danger" : ""
                                  }`}
                                >
                                  Alertes : {String(overviewSummary.alerts.length)}
                                </span>
                              ) : countersUnavailable ? (
                                <span className="badge">Alertes : indisponibles</span>
                              ) : null}
                              <span className="badge badge-unknown">{connectedCostLabel}</span>
                            </div>
                          </>
                        )}
                      </section>
                    )}

                    <OverviewSpace
                      transport={transport}
                      daemonStatus={daemonStatus}
                      onNavigateSpace={selectSpace}
                      onOpenApprovals={() => {
                        setSettingsSubView("guard_isolation");
                        selectSpace("settings");
                      }}
                      focusRequest={overviewFocusReq}
                      refreshSignal={connectedAttempt}
                      onRefresh={refreshConnectedHome}
                      autoLoad={!effectiveDemoMode && daemonReady}
                      onMutation={refreshConnectedHome}
                    />

                    <AgentTreePanel
                      agents={effectiveAgents}
                      pool={effectivePool}
                      loading={shouldFetchConnectedHome && connectedAgentsRead.state === "loading"}
                      errorMessage={
                        shouldFetchConnectedHome && connectedAgentsRead.state === "error"
                          ? `Agents indisponibles${connectedAgentsRead.code ? ` (${connectedAgentsRead.code})` : ""}`
                          : null
                      }
                      selectedAgentId={effectiveSelectedAgent?.id ?? null}
                      onSelectAgent={(agent) => {
                        setUserSelectedAgent(agent);
                        setLiveStatus(`Agent sélectionné : ${agent.name}`);
                      }}
                    />

                    <TimelinePanel
                      transport={transport}
                      demoMode={effectiveDemoMode}
                      enabled={daemonReady}
                      connectionStatus={connectionState}
                      projectId={selectedProjectId}
                      totalEvents={eventTotalCount}
                      laggingCount={effectiveDemoMode ? 0 : null}
                      selectedEventId={selectedEvent?.envelope.event_id ?? null}
                      onSelectEvent={(item) => {
                        setSelectedEvent(item);
                        setLiveStatus(`Événement sélectionné : #${String(item.envelope.sequence)}`);
                      }}
                      refreshSignal={connectedAttempt}
                    />

                    <DiffAndReportPanel
                      diff={effectiveDiff}
                      reportAst={effectiveReportAst}
                      diffErrorLabel={
                        shouldFetchConnectedHome &&
                        connectedDiffReq !== null &&
                        connectedDiffRead.state === "error"
                          ? `Diff indisponible${connectedDiffRead.code ? ` (${connectedDiffRead.code})` : ""}`
                          : null
                      }
                      diffBadgeLabel={
                        connectedDiffOutcome?.kind === "empty" ? "Aucun changement" : undefined
                      }
                      diffSubtitle={
                        connectedDiffOutcome?.kind === "empty"
                          ? "Comparaison Git / worktree à jour"
                          : undefined
                      }
                      diffEmptyLabel={
                        connectedDiffOutcome?.kind === "empty"
                          ? connectedDiffOutcome.emptyLabel
                          : !effectiveDemoMode && !daemonReady
                            ? "Diff indisponible tant que le daemon n'est pas connecté."
                            : "Aucun diff d'espace de travail disponible (aucun dépôt ou worktree ciblé)."
                      }
                      reportEmptyLabel={
                        !effectiveDemoMode && !daemonReady
                          ? "Rapport indisponible tant que le daemon n'est pas connecté."
                          : "Aucun rapport généré par le daemon."
                      }
                    />

                    <TerminalPanel
                      terminal={effectiveTerminal}
                      transport={transport}
                      emptyLabel={
                        !effectiveDemoMode && !daemonReady
                          ? "Terminal indisponible tant que le daemon n'est pas connecté."
                          : "Aucun terminal PTY actif rattaché au daemon."
                      }
                    />
                  </>
                ) : space.id === "agents" ? (
                  <AgentsSpace
                    transport={transport}
                    {...(effectiveDemoMode ? { agents: effectiveAgents } : {})}
                    pool={effectivePool}
                    demoMode={effectiveDemoMode}
                    daemonReady={effectiveDemoMode || daemonReady}
                    selectedAgentId={effectiveSelectedAgent?.id ?? null}
                    onSelectAgent={(agent) => {
                      setUserSelectedAgent(agent);
                      setLiveStatus(`Agent sélectionné : ${agent.name}`);
                    }}
                  />
                ) : space.id === "conversations" ? (
                  <MissionsSpace transport={transport} />
                ) : space.id === "workspaces" ? (
                  <WorkspacesSpace
                    transport={transport}
                    {...(effectiveDemoMode
                      ? { diff: demoDiff, reportAst: effectiveReportAst }
                      : initialReportAst
                        ? { reportAst: initialReportAst }
                        : {})}
                    demoMode={effectiveDemoMode}
                    daemonReady={effectiveDemoMode || daemonReady}
                  />
                ) : space.id === "workflows" ? (
                  <WorkflowsSpace
                    transport={transport}
                    demoMode={effectiveDemoMode}
                    daemonReady={effectiveDemoMode || daemonReady}
                    connectionStatus={connectionState}
                    totalEvents={eventTotalCount}
                    laggingCount={effectiveDemoMode ? 0 : null}
                    selectedEventId={selectedEvent?.envelope.event_id ?? null}
                    onSelectEvent={(item) => {
                      setSelectedEvent(item);
                      setLiveStatus(`Événement sélectionné : #${String(item.envelope.sequence)}`);
                    }}
                    onApplied={refreshConnectedHome}
                    onMutation={refreshConnectedHome}
                  />
                ) : space.id === "skills" ? (
                  <StudioSpace transport={transport} />
                ) : space.id === "knowledge" ? (
                  <KnowledgeSpace
                    transport={transport}
                    {...(effectiveDemoMode
                      ? { diff: demoDiff, reportAst: effectiveReportAst }
                      : initialReportAst
                        ? { reportAst: initialReportAst }
                        : {})}
                    demoMode={effectiveDemoMode}
                    daemonReady={effectiveDemoMode || daemonReady}
                  />
                ) : space.id === "activity" ? (
                  <>
                    <TerminalsSpace
                      transport={transport}
                      demoMode={effectiveDemoMode}
                      daemonReady={effectiveDemoMode || daemonReady}
                      showActivityHeading
                      onMutation={refreshConnectedHome}
                    />
                    <TimelinePanel
                      transport={transport}
                      demoMode={effectiveDemoMode}
                      enabled={daemonReady}
                      connectionStatus={connectionState}
                      projectId={selectedProjectId}
                      totalEvents={eventTotalCount}
                      laggingCount={effectiveDemoMode ? 0 : null}
                      selectedEventId={selectedEvent?.envelope.event_id ?? null}
                      onSelectEvent={(item) => {
                        setSelectedEvent(item);
                        setLiveStatus(`Événement sélectionné : #${String(item.envelope.sequence)}`);
                      }}
                      refreshSignal={connectedAttempt}
                    />
                    <AgentTreePanel
                      agents={effectiveAgents}
                      pool={effectivePool}
                      loading={shouldFetchConnectedHome && connectedAgentsRead.state === "loading"}
                      errorMessage={
                        shouldFetchConnectedHome && connectedAgentsRead.state === "error"
                          ? `Agents indisponibles${connectedAgentsRead.code ? ` (${connectedAgentsRead.code})` : ""}`
                          : null
                      }
                      selectedAgentId={effectiveSelectedAgent?.id ?? null}
                      onSelectAgent={(agent) => {
                        setUserSelectedAgent(agent);
                        setLiveStatus(`Agent sélectionné : ${agent.name}`);
                      }}
                    />
                  </>
                ) : space.id === "reports" ? (
                  <ReportsSpace
                    transport={transport}
                    {...(effectiveDemoMode
                      ? { diff: demoDiff, reportAst: effectiveReportAst }
                      : initialReportAst
                        ? { reportAst: initialReportAst }
                        : {})}
                    demoMode={effectiveDemoMode}
                    daemonReady={effectiveDemoMode || daemonReady}
                  />
                ) : (
                  <SettingsSpace
                    transport={transport}
                    initialSubView={settingsSubView}
                    onMutation={refreshConnectedHome}
                  />
                )}
              </div>
            );
          })}
        </main>

        {hasInspector ? (
          <InspectorPanel selectedAgent={effectiveSelectedAgent} selectedEvent={selectedEvent} />
        ) : null}
      </div>

      {effectiveDemoMode && activeSpace === "overview" ? (
        <footer className="footer-bar">
          <span>OVPT Unleash — 10 espaces complets</span>
          <span className="mono">Sans règle métier locale · Accessibilité WCAG 2.2 AA</span>
        </footer>
      ) : null}
    </div>
  );
}

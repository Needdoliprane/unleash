// SPDX-License-Identifier: Apache-2.0

import {
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Button } from "react-aria-components";
import { ChatSpace } from "./spaces/ChatSpace";
import { operatorUidFromDaemonStatus } from "./spaces/chat/chatViews";
import { NavigationTargetContext, type NavigationTarget } from "./ipc/navigationTarget";
import { CommandPalette } from "./components/CommandPalette";
import { Icon } from "./components/Icons";
import { PersistentWorkspaceBanner } from "./components/PersistentWorkspaceBanner";
import { RemoteAuthGate } from "./components/RemoteAuthGate";
import { Skeleton } from "./components/Skeleton";
import { SpaceErrorBoundary } from "./components/SpaceErrorBoundary";
import { TopBar } from "./components/TopBar";
import { GlobalHealthPill } from "./components/ui/GlobalHealthPill";
import { RuntimeContext, type RuntimeContextValue } from "./ipc/runtimeContext";
import {
  ShellNavigation,
  destinations,
  destinationLabel,
  type Destination,
} from "./components/ShellNavigation";
import { ProjectContext, type WorkspaceChoice } from "./ipc/projectContext";
import { useWorkspaceCatalog } from "./ipc/useWorkspaceCatalog";
import { AgentTreePanel } from "./components/AgentTreePanel";
import {
  HomeConnectionNotice,
  type ConnectionNoticeState,
} from "./components/HomeConnectionNotice";
import { HomeDiagnostics } from "./components/HomeDiagnostics";
import { InspectorPanel } from "./components/InspectorPanel";
import { TimelinePanel } from "./components/TimelinePanel";
import {
  buildAgentTree,
  buildInitialReportAst,
  buildTenThousandLineDiff,
  M0_MISSION_SUMMARY,
  M0_SAMPLE_MARKDOWN_REPORT,
} from "./data/m0Fixtures";
import { decodeAgentTreeNodes, decodeDaemonOverview } from "./ipc/connectedProjections";
import {
  createTauriTransportAdapter,
  hasTauriInternals,
  isDemoQueryParamEnabled,
} from "./ipc/tauriBridge";
import {
  createWebTransportAdapter,
  sanitizeHttpsUrl,
  type WebAuthStatus,
  type WebLogoutRevocationPropagation,
  type WebTransportAdapter,
} from "./ipc/webBridge";
import type {
  AgentNode,
  GuiQueryInput,
  MarkdownDocumentAst,
  PoolStatus,
  ThemeMode,
  TimelineEventItem,
  TransportAdapter,
} from "./ipc/types";
import { useIpcRead } from "./ipc/useIpcRead";
import {
  UI_PREFERENCES_CHANGED_EVENT,
  readShortcutModePreference,
  readSystemDarkPreference,
  readThemePreference,
  readUiScalePreference,
  resolveThemePreference,
  writeThemePreference,
  type SpaceShortcutMode,
  type ThemePreference,
  type UiScalePercent,
} from "./ipc/uiPreferences";
import { OverviewSpace, decodeDaemonStatusSummary } from "./spaces/OverviewSpace";
import {
  ConnectorsSpace,
  AgentsSpace,
  KnowledgeSpace,
  MissionsSpace,
  ReportsSpace,
  SettingsSpace,
  StudioSpace,
  TerminalsSpace,
  WorkflowsSpace,
  WorkspacesSpace,
} from "./spaces/lazySpaces";
import { SPACE_DEFINITIONS } from "./spaces/registry";
import {
  asOptionalRecord,
  decodeRecordList,
  extractErrorDetails,
  formatEnumLabel,
  readOptionalString,
  useProjectDirectory,
} from "./spaces/shared";

function decodeAppDaemonStatus(value: unknown) {
  return { ...decodeDaemonStatusSummary(value), operatorUid: operatorUidFromDaemonStatus(value) };
}

const DAEMON_STATUS_REQUEST: GuiQueryInput = { project_id: null, payload: {} };
const DAEMON_HEALTH_POLL_MS = 3000;
const RECONNECT_BACKOFF_MS = [1500, 3000, 5000, 10_000] as const;

function decodeTopBarWorktrees(value: unknown) {
  return decodeRecordList(value, ["items", "worktrees"]).flatMap((record) => {
    const path = readOptionalString(record, "path");
    if (!path) return [];
    const status = record.dirty;
    const dirty: "clean" | "dirty" | "unknown" =
      status === "clean" || status === "dirty" ? status : "unknown";
    return [
      { path, dirty, branch: readOptionalString(asOptionalRecord(record) ?? {}, "branch_ref") },
    ];
  });
}

function formatHeaderConnectionLabel(state: ConnectionNoticeState): string {
  switch (state) {
    case "connected":
      return "connecté";
    case "daemon non prêt":
      return "service en transition";
    case "disconnected":
      return "déconnecté";
    case "connecting":
      return "connexion…";
  }
}

function getHttpErrorStatus(error: unknown): number | null {
  if (
    error !== null &&
    typeof error === "object" &&
    "status" in error &&
    typeof (error as { status?: unknown }).status === "number"
  ) {
    return (error as { status: number }).status;
  }
  return null;
}

type WebAuthProbeState = "pending" | "ready" | "unreachable";

export function isTransportDisconnectError(error: unknown): boolean {
  const details = extractErrorDetails(error);
  if (details.code === "OutcomeUnknown") {
    return details.reasonCode === null;
  }
  if (details.code !== null && details.code !== "InternalFailure") {
    return false;
  }
  return /(?:connexion ipc|délai dépassé sur l'opération ipc|timeout ipc|client daemon non initialisé|erreur i\/o client ipc|issue inconnue pour la commande|erreur ipc backend|service indisponible|non démarré|no such file or directory|econnrefused|epipe|broken pipe|connection refused|socket[_ ]closed)/i.test(
    details.message,
  );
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

function readNarrowNavMatches(scale: UiScalePercent): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  const breakpoint = (800 * scale) / 100;
  if (
    typeof window.matchMedia === "function" &&
    window.matchMedia(`(max-width: ${String(breakpoint)}px)`).matches
  ) {
    return true;
  }
  return window.innerWidth > 0 && window.innerWidth <= breakpoint;
}

function connectionBadgeClass(state: ConnectionNoticeState): string {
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
  initialTheme,
  demoMode,
  agentCount = 1000,
  eventTotalCount = 100_000,
  diffLineCount = 10_000,
  initialReportAst,
}: AppProps) {
  const effectiveDemoMode = demoMode ?? isDemoQueryParamEnabled();
  const isAutoWebMode = !providedTransport && !effectiveDemoMode && !hasTauriInternals();
  const authRequiredHandlerRef = useRef<() => void>(() => {});
  const webTransport = useMemo<WebTransportAdapter | null>(() => {
    if (!isAutoWebMode) {
      return null;
    }
    return createWebTransportAdapter({
      onAuthRequired: () => {
        authRequiredHandlerRef.current();
      },
    });
  }, [isAutoWebMode]);
  const baseTransport = useMemo<TransportAdapter>(
    () =>
      providedTransport ??
      webTransport ??
      createTauriTransportAdapter({ demoMode: effectiveDemoMode }),
    [effectiveDemoMode, providedTransport, webTransport],
  );
  const [webAuthStatus, setWebAuthStatus] = useState<WebAuthStatus | null>(null);
  const [webAuthProbeState, setWebAuthProbeState] = useState<WebAuthProbeState>(() =>
    isAutoWebMode ? "pending" : "ready",
  );
  const [authProbeNonce, setAuthProbeNonce] = useState(0);
  const [loggingOut, setLoggingOut] = useState(false);
  const [postLogoutEndSessionUrl, setPostLogoutEndSessionUrl] = useState<string | null>(null);
  const [postLogoutPropagation, setPostLogoutPropagation] =
    useState<WebLogoutRevocationPropagation | null>(null);
  const webAuthStatusRef = useRef<WebAuthStatus | null>(null);
  const webAuthProbeStateRef = useRef<WebAuthProbeState>(isAutoWebMode ? "pending" : "ready");
  const loggingOutRef = useRef(false);
  const authProbeInFlightRef = useRef(false);
  const unreachableAutoRecoveryDoneRef = useRef(false);
  const retryDaemonAfterUnreachableProbeRef = useRef(false);
  const isWebAuthBlocked = isAutoWebMode && webAuthStatus !== null && !webAuthStatus.authenticated;
  const isWebAuthBlockedRef = useRef(isWebAuthBlocked);
  isWebAuthBlockedRef.current = isWebAuthBlocked;
  const isWebAuthPending = isAutoWebMode && webAuthProbeState === "pending";
  const blockAutoDaemonReads = isWebAuthPending || isWebAuthBlocked || loggingOut;
  const [themePreference, setThemePreference] = useState<ThemePreference>(
    () => initialTheme ?? readThemePreference() ?? "system",
  );
  const [systemDark, setSystemDark] = useState<boolean>(() => readSystemDarkPreference());
  const theme = resolveThemePreference(themePreference, systemDark);
  const [uiScale, setUiScale] = useState<UiScalePercent>(() => readUiScalePreference());
  const [shortcutMode, setShortcutMode] = useState<SpaceShortcutMode>(() =>
    readShortcutModePreference(),
  );
  const [composeRequest, setComposeRequest] = useState(0);
  const [chatModelSwitchRequest, setChatModelSwitchRequest] = useState(0);
  const [providerWizardRequest, setProviderWizardRequest] = useState(0);
  const [workflowWizardRequest, setWorkflowWizardRequest] = useState(0);
  const [workspaceCreateRequest, setWorkspaceCreateRequest] = useState(0);
  const [workflowIntent, setWorkflowIntent] = useState<{
    intent: string;
    sourceRef: string;
    nonce: number;
  }>();
  const [agentCreationRequest, setAgentCreationRequest] = useState<{
    level: AgentNode["level"];
    sequence: number;
  }>();
  const [terminalSelection, setTerminalSelection] = useState<{
    id: string;
    projectId: string | null;
    nonce: number;
  }>();
  const [navigationTarget, setNavigationTarget] = useState<NavigationTarget | null>(null);
  const [activeSpace, setActiveSpace] = useState<Destination>("overview");
  const [connectedAttempt, setConnectedAttempt] = useState(0);
  const [healthProbeAttempt, setHealthProbeAttempt] = useState(0);
  const [transportDisconnectDetected, setTransportDisconnectDetected] = useState(false);
  const [transportDisconnectMessage, setTransportDisconnectMessage] = useState<string | null>(null);
  const transportFailureSeqRef = useRef(0);
  const reconnectTimerRef = useRef<number | null>(null);
  const reconnectBackoffIndexRef = useRef(0);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [isNarrowNav, setIsNarrowNav] = useState<boolean>(() => readNarrowNavMatches(uiScale));
  const [settingsSubView, setSettingsSubView] = useState<
    "profiles" | "guard_isolation" | "secrets" | "connectors" | "accessibility" | "maintenance"
  >("profiles");
  const [settingsSubViewRequest, setSettingsSubViewRequest] = useState(0);
  const navigateSettingsSubView = useCallback(
    (
      next:
        "profiles" | "guard_isolation" | "secrets" | "connectors" | "accessibility" | "maintenance",
    ) => {
      setSettingsSubView(next);
      setSettingsSubViewRequest((n) => n + 1);
    },
    [],
  );
  const [overviewFocusReq, setOverviewFocusReq] = useState<{
    readonly target: "create_project";
    readonly nonce: number;
  } | null>(null);
  const [desktopExpanded, setDesktopExpanded] = useState(true);
  const [mobileExpanded, setMobileExpanded] = useState(false);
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

  const triggerUnreachableAuthRecovery = useCallback(() => {
    if (
      !isAutoWebMode ||
      webAuthStatusRef.current !== null ||
      webAuthProbeStateRef.current !== "unreachable" ||
      authProbeInFlightRef.current ||
      unreachableAutoRecoveryDoneRef.current
    ) {
      return;
    }
    unreachableAutoRecoveryDoneRef.current = true;
    authProbeInFlightRef.current = true;
    webAuthProbeStateRef.current = "pending";
    setWebAuthProbeState("pending");
    setAuthProbeNonce((n) => n + 1);
  }, [isAutoWebMode]);

  const transport = useMemo<TransportAdapter>(() => {
    const flagTransportDrop = (probeDelayMs: number, message?: string): void => {
      transportFailureSeqRef.current += 1;
      setTransportDisconnectDetected(true);
      if (message) {
        setTransportDisconnectMessage(message);
      }
      if (!effectiveDemoMode) {
        scheduleHealthProbe(probeDelayMs);
      }
    };
    const maybeRecoverUnreachableAuth = (error: unknown): void => {
      const status = getHttpErrorStatus(error);
      if (status === 401 || status === 403) {
        triggerUnreachableAuthRecovery();
      }
    };
    const rejectIfAuthBlocked = (): Promise<never> | null => {
      if (isWebAuthBlockedRef.current || loggingOutRef.current) {
        return Promise.reject(
          Object.assign(new Error("Requête annulée"), {
            code: "ClientCancelled",
            retry_class: "never",
          }),
        );
      }
      return null;
    };
    return {
      async executeQuery(operation, request) {
        const blocked = rejectIfAuthBlocked();
        if (blocked) {
          return blocked;
        }
        if (operation === "GetDaemonStatus") {
          const seqBefore = transportFailureSeqRef.current;
          try {
            const res = await baseTransport.executeQuery(operation, request);
            if (transportFailureSeqRef.current === seqBefore) {
              setTransportDisconnectDetected(false);
              setTransportDisconnectMessage(null);
            }
            return res;
          } catch (error) {
            if (extractErrorDetails(error).code !== "ClientCancelled") {
              maybeRecoverUnreachableAuth(error);
              setTransportDisconnectDetected(true);
              setTransportDisconnectMessage(extractErrorDetails(error).message);
            }
            throw error;
          }
        }
        try {
          return await baseTransport.executeQuery(operation, request);
        } catch (error) {
          if (extractErrorDetails(error).code !== "ClientCancelled") {
            maybeRecoverUnreachableAuth(error);
            if (isTransportDisconnectError(error)) {
              flagTransportDrop(80, extractErrorDetails(error).message);
            }
          }
          throw error;
        }
      },
      async submitCommand(operation, request) {
        const blocked = rejectIfAuthBlocked();
        if (blocked) {
          return blocked;
        }
        try {
          return await baseTransport.submitCommand(operation, request);
        } catch (error) {
          if (extractErrorDetails(error).code !== "ClientCancelled") {
            maybeRecoverUnreachableAuth(error);
            if (isTransportDisconnectError(error)) {
              flagTransportDrop(80, extractErrorDetails(error).message);
            }
          }
          throw error;
        }
      },
      async subscribeEvents(request, onNotification) {
        const blocked = rejectIfAuthBlocked();
        if (blocked) {
          return blocked;
        }
        try {
          return await baseTransport.subscribeEvents(request, (notification) => {
            onNotification(notification);
            if (notification.kind === "disconnected") {
              flagTransportDrop(150, notification.reason);
            }
          });
        } catch (error) {
          if (extractErrorDetails(error).code !== "ClientCancelled") {
            maybeRecoverUnreachableAuth(error);
            if (isTransportDisconnectError(error)) {
              flagTransportDrop(80, extractErrorDetails(error).message);
            }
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
  }, [baseTransport, effectiveDemoMode, scheduleHealthProbe, triggerUnreachableAuthRecovery]);

  useLayoutEffect(() => {
    const viewport = document.scrollingElement;
    if (viewport) {
      viewport.scrollTop = 0;
      viewport.scrollLeft = 0;
    }
  }, [activeSpace]);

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
      const storedTheme = readThemePreference();
      if (storedTheme !== null) {
        setThemePreference(storedTheme);
      }
    };
    window.addEventListener(UI_PREFERENCES_CHANGED_EVENT, syncPreferences);
    window.addEventListener("storage", syncPreferences);
    return () => {
      window.removeEventListener(UI_PREFERENCES_CHANGED_EVENT, syncPreferences);
      window.removeEventListener("storage", syncPreferences);
    };
  }, []);

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
      return;
    }
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onSchemeChange = (): void => {
      setSystemDark(media.matches);
    };
    onSchemeChange();
    media.addEventListener("change", onSchemeChange);
    return () => {
      media.removeEventListener("change", onSchemeChange);
    };
  }, []);

  useEffect(() => {
    const updateOrientation = (): void => {
      setIsNarrowNav(readNarrowNavMatches(uiScale));
    };
    updateOrientation();
    const media =
      typeof window.matchMedia === "function"
        ? window.matchMedia(`(max-width: ${String((800 * uiScale) / 100)}px)`)
        : null;
    media?.addEventListener("change", updateOrientation);
    window.addEventListener("resize", updateOrientation);
    return () => {
      media?.removeEventListener("change", updateOrientation);
      window.removeEventListener("resize", updateOrientation);
    };
  }, [uiScale]);

  const hasInspector =
    activeSpace === "overview" ||
    activeSpace === "agents" ||
    activeSpace === "conversations" ||
    activeSpace === "activity";
  const inspectorDetailsRef = useRef<HTMLDetailsElement>(null);

  useEffect(() => {
    if (!hasInspector) return;
    function closeInspectorOnEscape(event: KeyboardEvent) {
      const details = inspectorDetailsRef.current;
      if (event.key !== "Escape" || event.defaultPrevented || !details?.open) return;
      details.open = false;
      details.querySelector("summary")?.focus();
    }
    function closeInspectorOnOutsidePointerDown(event: PointerEvent) {
      const details = inspectorDetailsRef.current;
      if (details?.open && event.target instanceof Node && !details.contains(event.target)) {
        details.open = false;
      }
    }
    document.addEventListener("keydown", closeInspectorOnEscape);
    document.addEventListener("pointerdown", closeInspectorOnOutsidePointerDown);
    return () => {
      document.removeEventListener("keydown", closeInspectorOnEscape);
      document.removeEventListener("pointerdown", closeInspectorOnOutsidePointerDown);
    };
  }, [hasInspector]);

  useEffect(() => {
    authRequiredHandlerRef.current = () => {
      webTransport?.setCsrfToken(null);
      if (webAuthStatusRef.current === null) {
        triggerUnreachableAuthRecovery();
        return;
      }
      isWebAuthBlockedRef.current = isAutoWebMode;
      setWebAuthStatus((prev) => {
        const next = prev ? { ...prev, authenticated: false, csrf_token: null } : prev;
        webAuthStatusRef.current = next;
        return next;
      });
      setAuthProbeNonce((n) => n + 1);
    };
  }, [isAutoWebMode, triggerUnreachableAuthRecovery, webTransport]);

  useEffect(() => {
    if (!isAutoWebMode || !webTransport) {
      webAuthProbeStateRef.current = "ready";
      setWebAuthProbeState("ready");
      return;
    }
    let cancelled = false;
    authProbeInFlightRef.current = true;
    void webTransport
      .fetchAuthStatus()
      .then((status) => {
        if (cancelled) {
          return;
        }
        if (status === null) {
          webAuthProbeStateRef.current = "unreachable";
          setWebAuthProbeState("unreachable");
          if (retryDaemonAfterUnreachableProbeRef.current) {
            retryDaemonAfterUnreachableProbeRef.current = false;
            setConnectedAttempt((n) => n + 1);
          }
          return;
        }
        retryDaemonAfterUnreachableProbeRef.current = false;
        unreachableAutoRecoveryDoneRef.current = false;
        webTransport.setCsrfToken(status.csrf_token);
        webAuthStatusRef.current = status;
        isWebAuthBlockedRef.current = !status.authenticated;
        webAuthProbeStateRef.current = "ready";
        setWebAuthStatus(status);
        setWebAuthProbeState("ready");
        if (status.authenticated) {
          setPostLogoutEndSessionUrl(null);
          setPostLogoutPropagation(null);
          setTransportDisconnectDetected(false);
          setTransportDisconnectMessage(null);
          setConnectedAttempt((n) => n + 1);
          setHealthProbeAttempt((n) => n + 1);
        }
      })
      .finally(() => {
        if (!cancelled) {
          authProbeInFlightRef.current = false;
        }
      });
    return () => {
      cancelled = true;
    };
  }, [authProbeNonce, isAutoWebMode, webTransport]);

  const daemonStatus = useIpcRead(
    transport,
    "GetDaemonStatus",
    blockAutoDaemonReads ? null : DAEMON_STATUS_REQUEST,
    decodeAppDaemonStatus,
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
  const baseConnectionState: ConnectionNoticeState =
    effectiveDaemonStatusData !== null
      ? effectiveDaemonStatusData.mode === "ready"
        ? "connected"
        : "daemon non prêt"
      : daemonStatus.state === "error"
        ? "disconnected"
        : "connecting";
  const connectionState: ConnectionNoticeState = transportDisconnectDetected
    ? "disconnected"
    : baseConnectionState;
  const daemonReady = connectionState === "connected" && !blockAutoDaemonReads;

  const [demoReportAstOverride, setDemoReportAstOverride] = useState<MarkdownDocumentAst | null>(
    null,
  );
  const [liveStatus, setLiveStatus] = useState("OVPT Unleash prêt");
  const [logoutError, setLogoutError] = useState<string | null>(null);
  const [sseConnectedLive, setSseConnectedLive] = useState(true);

  useEffect(() => {
    if (!isAutoWebMode || !webTransport?.onSseConnectionChange) {
      return;
    }
    return webTransport.onSseConnectionChange((live) => {
      setSseConnectedLive(live);
    });
  }, [isAutoWebMode, webTransport]);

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

  // Projections réelles du daemon en mode connecté (désactivées si demoMode=true, sonde/auth bloquée ou avant mode ready)
  const shouldFetchConnectedHome = !effectiveDemoMode && !blockAutoDaemonReads && daemonReady;
  const contextCatalogueEnabled = effectiveDemoMode || (!blockAutoDaemonReads && daemonReady);
  const connectedProjectsDir = useProjectDirectory(
    transport,
    null,
    connectedAttempt,
    contextCatalogueEnabled,
  );
  const selectedProjectId = connectedProjectsDir.selectedProjectId;
  const catalog = useWorkspaceCatalog(transport, contextCatalogueEnabled, connectedAttempt);
  const [workspaceSelection, setWorkspaceSelection] = useState<{
    choice: WorkspaceChoice;
    source: TransportAdapter;
  } | null>(null);
  const choice =
    workspaceSelection?.source === transport &&
    workspaceSelection.choice.projectId === selectedProjectId
      ? workspaceSelection.choice
      : null;
  const listedWorkspace = choice
    ? catalog.items.find((item) => item.id === choice.id && item.projectId === selectedProjectId)
    : null;
  const workspace = listedWorkspace ?? choice;
  const workspaceChoices = useMemo(
    () => (choice && !listedWorkspace ? [...catalog.items, choice] : catalog.items),
    [catalog.items, choice, listedWorkspace],
  );
  const selectProject = connectedProjectsDir.setSelectedProjectId;
  const setGlobalProject = useCallback(
    (id: string | null) => {
      setWorkspaceSelection(null);
      selectProject(id);
    },
    [selectProject],
  );
  const globalContext = useMemo(
    () => ({
      projectId: selectedProjectId,
      setProjectId: setGlobalProject,
      workspace,
      setWorkspace: (next: WorkspaceChoice | null) => {
        if (next && next.projectId !== selectedProjectId) selectProject(next.projectId);
        setWorkspaceSelection(next ? { choice: next, source: transport } : null);
      },
    }),
    [selectedProjectId, setGlobalProject, workspace, selectProject, transport],
  );
  const activeRepoId =
    workspace?.repoId ?? connectedProjectsDir.selectedProject?.repositories[0]?.repoId ?? null;
  const activeRootPath =
    workspace?.rootPath ?? connectedProjectsDir.selectedProject?.primaryRootPath ?? null;
  const gitRequest = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && activeRepoId
        ? {
            project_id: selectedProjectId,
            payload: { repo_id: activeRepoId },
          }
        : null,
    [daemonReady, activeRepoId, selectedProjectId],
  );
  const gitRead = useIpcRead(
    transport,
    "ListWorktrees",
    gitRequest,
    decodeTopBarWorktrees,
    connectedAttempt,
  );
  const gitObservation =
    gitRead.state === "ready" ? gitRead.data.find((item) => item.path === activeRootPath) : null;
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
  const connectedAgentsRead = useIpcRead(
    transport,
    "ListAgents",
    connectedScopedReq,
    decodeAgentTreeNodes,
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
    if (isAutoWebMode && webAuthProbeStateRef.current === "unreachable") {
      unreachableAutoRecoveryDoneRef.current = false;
      retryDaemonAfterUnreachableProbeRef.current = true;
      webAuthProbeStateRef.current = "pending";
      setWebAuthProbeState("pending");
      setAuthProbeNonce((n) => n + 1);
      return;
    }
    setConnectedAttempt((n) => n + 1);
  }, [isAutoWebMode]);

  const prevConnectionStateRef = useRef<ConnectionNoticeState>(connectionState);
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
    if (effectiveDemoMode || blockAutoDaemonReads || daemonStatus.state === "loading") {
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
    blockAutoDaemonReads,
    connectionState,
    daemonStatus.state,
    effectiveDemoMode,
    healthProbeAttempt,
    connectedAttempt,
  ]);

  const selectSpace = useCallback((spaceId: Destination) => {
    setNavigationTarget(null);
    setActiveSpace(spaceId);
    setLiveStatus(`Espace actif : ${destinationLabel(spaceId)}`);
  }, []);
  const openTarget = useCallback(
    (target: NavigationTarget) => {
      if (target.projectId && target.projectId !== selectedProjectId)
        setGlobalProject(target.projectId);
      const destinationsByKind: Record<NavigationTarget["kind"], Destination> = {
        project: "overview",
        goal: "overview",
        mission: "conversations",
        run: "workflows",
        workflow: "workflows",
        model: "settings",
        report: "reports",
        workspace: "workspaces",
        event: "activity",
      };
      if (target.kind === "model") navigateSettingsSubView("profiles");
      selectSpace(destinationsByKind[target.kind]);
      setNavigationTarget(target);
    },
    [navigateSettingsSubView, selectedProjectId, setGlobalProject, selectSpace],
  );

  const openPalette = useCallback(() => {
    const activeEl = document.activeElement;
    paletteOpenerRef.current = activeEl instanceof HTMLElement ? activeEl : null;
    setMobileExpanded(false);
    setPaletteOpen(true);
  }, []);

  const closePalette = useCallback(() => {
    setPaletteOpen(false);
  }, []);

  useEffect(() => {
    const onGlobalKeyDown = (event: globalThis.KeyboardEvent): void => {
      if (isWebAuthBlocked) {
        return;
      }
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
  }, [closePalette, isWebAuthBlocked, openPalette, paletteOpen, selectSpace, shortcutMode]);

  useLayoutEffect(() => {
    if (paletteOpen) {
      wasPaletteOpenRef.current = true;
    } else if (wasPaletteOpenRef.current) {
      wasPaletteOpenRef.current = false;
      paletteOpenerRef.current?.focus();
    }
  }, [paletteOpen]);

  const handleWebLogout = useCallback(() => {
    if (!webTransport || loggingOut || loggingOutRef.current) {
      return;
    }
    loggingOutRef.current = true;
    setLoggingOut(true);
    void webTransport
      .logout()
      .then((result) => {
        webTransport.setCsrfToken(null);
        const safeEndSession =
          result.end_session_url !== null ? sanitizeHttpsUrl(result.end_session_url) : null;
        setPostLogoutEndSessionUrl(safeEndSession);
        setPostLogoutPropagation(result.revocation_propagation);
        isWebAuthBlockedRef.current = isAutoWebMode;
        setWebAuthStatus((prev) => {
          const next = prev
            ? { ...prev, authenticated: false, actor_label: null, csrf_token: null }
            : prev;
          webAuthStatusRef.current = next;
          return next;
        });
        setLiveStatus(
          result.revocation_propagation === "confirmed"
            ? "Session distante fermée et propagée au registre partagé"
            : result.revocation_propagation === "local_only"
              ? "Session locale fermée"
              : result.revocation_propagation === "pending_propagation"
                ? "Session locale fermée — propagation partagée en attente de confirmation"
                : "Session locale fermée — propagation partagée non confirmée",
        );
        setLogoutError(null);
        setAuthProbeNonce((n) => n + 1);
      })
      .catch((error: unknown) => {
        const details = extractErrorDetails(error);
        const msg = `Échec de déconnexion : ${details.message}`;
        setLogoutError(msg);
        setLiveStatus(msg);
      })
      .finally(() => {
        loggingOutRef.current = false;
        setLoggingOut(false);
      });
  }, [isAutoWebMode, loggingOut, webTransport]);

  const handleRefreshAstFromHost = async (): Promise<void> => {
    try {
      const parsed = await transport.renderMarkdownAst(M0_SAMPLE_MARKDOWN_REPORT);
      setDemoReportAstOverride(parsed);
      setLiveStatus(`Rendu Markdown actualisé côté hôte (${String(parsed.total_nodes)} blocs)`);
    } catch (error: unknown) {
      setLiveStatus(
        `Impossible d’actualiser le rendu Markdown : ${extractErrorDetails(error).message}`,
      );
    }
  };

  const projectsError = connectedProjectsDir.projectsRead.state === "error";

  const openProviderSettings = useCallback(() => {
    navigateSettingsSubView("profiles");
    selectSpace("settings");
  }, [navigateSettingsSubView, selectSpace]);

  const openProviderWizard = useCallback(() => {
    if (webAuthStatusRef.current?.read_only === true) {
      openProviderSettings();
      return;
    }
    navigateSettingsSubView("profiles");
    selectSpace("settings");
    setProviderWizardRequest((n) => n + 1);
  }, [navigateSettingsSubView, openProviderSettings, selectSpace]);

  const openWorkflowWizard = useCallback(() => {
    if (webAuthStatusRef.current?.read_only === true) return;
    selectSpace("workflows");
    setWorkflowWizardRequest((n) => n + 1);
  }, [selectSpace]);

  const openQuickModelSwitch = useCallback(() => {
    if (webAuthStatusRef.current?.read_only === true) return;
    selectSpace("chat");
    setChatModelSwitchRequest((n) => n + 1);
  }, [selectSpace]);

  const openSecurityGuard = useCallback(() => {
    navigateSettingsSubView("guard_isolation");
    selectSpace("settings");
  }, [navigateSettingsSubView, selectSpace]);

  const openDiffWorkspace = useCallback(() => {
    selectSpace("workspaces");
  }, [selectSpace]);

  const openTerminalActivity = useCallback(() => {
    selectSpace("activity");
  }, [selectSpace]);

  const persistentWorkspace = webAuthStatus?.persistent_workspace ?? null;
  const dataWorkspaceScope = webAuthStatus?.data_workspace_scope ?? null;
  const scribePublicUrl = webAuthStatus?.scribe_public_url ?? null;
  const allowLocalApiKeys = persistentWorkspace ? persistentWorkspace.allow_local_api_keys : true;

  // AUD-P5-UNLEASH-012 : sonde réelle ReadGuardHealth pour PersistentWorkspaceBanner
  // (jamais de badge vert GuardPort v1.1 actif fondé uniquement sur unleashd).
  const persistentGuardRead = useIpcRead(
    transport,
    "ReadGuardHealth",
    persistentWorkspace && daemonReady ? DAEMON_STATUS_REQUEST : null,
    (value): "healthy" | "degraded" | "unavailable" | "unknown" => {
      const rec =
        typeof value === "object" && value !== null && !Array.isArray(value)
          ? (value as Record<string, unknown>)
          : null;
      const hs = typeof rec?.health_status === "string" ? rec.health_status : "unknown";
      if (hs === "healthy" || hs === "degraded" || hs === "unavailable") {
        return hs;
      }
      return "unknown";
    },
    connectedAttempt,
  );
  const persistentGuardHealth: "healthy" | "degraded" | "unavailable" | "unknown" =
    persistentGuardRead.state === "ready"
      ? persistentGuardRead.data
      : persistentGuardRead.state === "error"
        ? "unavailable"
        : "unknown";

  const runtimeContextValue = useMemo<RuntimeContextValue>(
    () => ({
      runtimeMode: effectiveDemoMode ? "demo" : isAutoWebMode ? "web" : "tauri",
      remoteSession: webAuthStatus,
      persistentWorkspace,
      dataWorkspaceScope,
      scribePublicUrl,
      allowLocalApiKeys,
      hasNativeSecretChannel: Boolean(transport.completeNativeSecretImport),
      hasAifmConfigured: Boolean(persistentWorkspace?.c14_relay_configured),
      localOnlyEnforced: webAuthStatus?.capabilities.local_only_enforced === true,
      openrouterFreeOnly: webAuthStatus?.capabilities.openrouter_free_only === true,
      sseConnected: isAutoWebMode
        ? sseConnectedLive && !transportDisconnectDetected && connectionState === "connected"
        : !transportDisconnectDetected && connectionState === "connected",
      openProviderWizard,
      openProviderSettings,
      openWorkflowWizard,
      openQuickModelSwitch,
      openSecurityGuard,
      openDiffWorkspace,
      openTerminalActivity,
    }),
    [
      allowLocalApiKeys,
      connectionState,
      dataWorkspaceScope,
      effectiveDemoMode,
      isAutoWebMode,
      openDiffWorkspace,
      openProviderSettings,
      openProviderWizard,
      openQuickModelSwitch,
      openSecurityGuard,
      openTerminalActivity,
      openWorkflowWizard,
      persistentWorkspace,
      scribePublicUrl,
      sseConnectedLive,
      transport.completeNativeSecretImport,
      transportDisconnectDetected,
      webAuthStatus,
    ],
  );

  const [selectedDataWorkspace, setSelectedDataWorkspace] = useState<string | null>(null);
  const activeDataWorkspace =
    selectedDataWorkspace &&
    webAuthStatus?.data_workspace_scope?.authorized_workspaces.includes(selectedDataWorkspace)
      ? selectedDataWorkspace
      : (webAuthStatus?.data_workspace_scope?.slug ?? null);

  useEffect(() => {
    webTransport?.setActiveWorkspace?.(activeDataWorkspace);
  }, [activeDataWorkspace, webTransport]);

  if (isWebAuthBlocked && webTransport !== null) {
    return (
      <RemoteAuthGate
        authStatus={webAuthStatus}
        theme={theme}
        onToggleTheme={() => {
          const next: ThemeMode = theme === "light" ? "dark" : "light";
          setThemePreference(next);
          writeThemePreference(next);
        }}
        onSubmitLogin={(payload) => webTransport.login(payload)}
        onAuthenticated={(nextStatus) => {
          webTransport.setCsrfToken(nextStatus.csrf_token);
          unreachableAutoRecoveryDoneRef.current = false;
          isWebAuthBlockedRef.current = false;
          webAuthStatusRef.current = nextStatus;
          webAuthProbeStateRef.current = "ready";
          setPostLogoutEndSessionUrl(null);
          setPostLogoutPropagation(null);
          setWebAuthStatus(nextStatus);
          setWebAuthProbeState("ready");
          setTransportDisconnectDetected(false);
          setTransportDisconnectMessage(null);
          setConnectedAttempt((n) => n + 1);
          setHealthProbeAttempt((n) => n + 1);
          setLiveStatus("Session distante authentifiée");
        }}
        onRetryStatus={() => {
          setAuthProbeNonce((n) => n + 1);
        }}
        postLogoutEndSessionUrl={postLogoutEndSessionUrl}
        postLogoutPropagation={postLogoutPropagation}
      />
    );
  }

  const isReadOnlySession = webAuthStatus?.read_only === true;

  return (
    <RuntimeContext.Provider value={runtimeContextValue}>
      <ProjectContext.Provider value={globalContext}>
        <NavigationTargetContext.Provider value={navigationTarget}>
          <div
            className="app-shell"
            data-theme={theme}
            data-compact-nav={isNarrowNav}
            data-readonly-session={isReadOnlySession ? "true" : undefined}
          >
            <TopBar
              projects={connectedProjectsDir.projects}
              workspaces={workspaceChoices}
              projectId={selectedProjectId}
              workspace={workspace}
              onSelect={(id, choice) => {
                selectProject(id);
                setWorkspaceSelection(choice ? { choice, source: transport } : null);
              }}
              onCreate={() => {
                selectSpace("overview");
                setOverviewFocusReq({ target: "create_project", nonce: Date.now() });
              }}
              onCreateWorkspace={() => {
                selectSpace("workspaces");
                setWorkspaceCreateRequest((value) => value + 1);
              }}
              gitState={gitObservation?.dirty ?? "unknown"}
              gitBranch={gitObservation?.branch ?? null}
              onMenu={() => {
                if (isNarrowNav) setMobileExpanded((value) => !value);
                else setDesktopExpanded((value) => !value);
              }}
              navExpanded={isNarrowNav ? mobileExpanded : desktopExpanded}
              onPalette={openPalette}
              theme={theme}
              onTheme={() => {
                const next: ThemeMode = theme === "light" ? "dark" : "light";
                setThemePreference(next);
                writeThemePreference(next);
              }}
              status={formatHeaderConnectionLabel(connectionState)}
              statusClass={connectionBadgeClass(connectionState)}
              projectsError={projectsError}
              workspacesError={catalog.error || Boolean(choice && !listedWorkspace)}
              liveStatus={liveStatus}
              remoteSession={webAuthStatus}
              activeDataWorkspace={activeDataWorkspace}
              onSelectDataWorkspace={(slug) => {
                setSelectedDataWorkspace(slug);
                webTransport?.setActiveWorkspace?.(slug);
                setConnectedAttempt((n) => n + 1);
                setLiveStatus(`Workspace actif basculé sur ${slug}`);
              }}
              healthPill={
                <GlobalHealthPill
                  transport={transport}
                  connectionState={connectionState}
                  enabled={!effectiveDemoMode && !blockAutoDaemonReads && daemonReady}
                  refreshSignal={connectedAttempt}
                />
              }
              {...(webTransport ? { onLogout: handleWebLogout, loggingOut } : {})}
              diagnostics={
                <>
                  {effectiveDemoMode ? (
                    <>
                      <span data-testid="daemon-mode-badge">
                        Mode : {formatEnumLabel(M0_MISSION_SUMMARY.mode)}
                      </span>
                      <Button
                        className="control-button"
                        onPress={() => {
                          void handleRefreshAstFromHost();
                        }}
                      >
                        Actualiser le rendu
                      </Button>
                    </>
                  ) : (
                    effectiveDaemonStatusData && (
                      <span data-testid="daemon-mode-badge">
                        Service local : {formatEnumLabel(effectiveDaemonStatusData.mode)}
                      </span>
                    )
                  )}
                </>
              }
            />
            {persistentWorkspace ? (
              <PersistentWorkspaceBanner
                workspace={persistentWorkspace}
                dataWorkspaceScope={dataWorkspaceScope}
                connected={connectionState === "connected"}
                guardHealthStatus={persistentGuardHealth}
              />
            ) : null}
            {logoutError ? (
              <div
                className="remote-unauthenticated-banner"
                role="alert"
                data-testid="web-logout-error-banner"
              >
                <Icon name="alert" />
                <span>{logoutError}</span>
                <Button
                  className="control-button"
                  onPress={() => {
                    setLogoutError(null);
                  }}
                >
                  Fermer
                </Button>
              </div>
            ) : null}
            {effectiveDemoMode && (
              <div className="demo-mode-banner" role="note" data-testid="demo-mode-banner">
                Mode démo — données synthétiques
              </div>
            )}
            {webAuthStatus?.unauthenticated_remote_warning && (
              <div
                className="remote-unauthenticated-banner"
                role="alert"
                data-testid="remote-unauthenticated-banner"
              >
                <Icon name="alert" />
                <span>
                  Accès Web distant sans authentification applicative (mode <code>none</code>) —
                  assurez-vous que cette instance est strictement isolée derrière un tunnel privé ou
                  un proxy authentifiant.
                </span>
              </div>
            )}

            {isReadOnlySession && (
              <div className="demo-mode-banner" role="status" data-testid="remote-readonly-banner">
                Session en lecture seule (viewer) — les actions de modification sont désactivées.
              </div>
            )}

            {paletteOpen && (
              <CommandPalette
                theme={theme}
                readOnly={isReadOnlySession}
                selectSpace={selectSpace}
                closePalette={closePalette}
                onCreate={() => {
                  if (isReadOnlySession) return;
                  setOverviewFocusReq({ target: "create_project", nonce: Date.now() });
                }}
                {...(isReadOnlySession
                  ? {}
                  : {
                      onSwitchModel: openQuickModelSwitch,
                      onAddProvider: openProviderWizard,
                      onCreateWorkflow: openWorkflowWizard,
                    })}
                onOpenSecurityGuard={openSecurityGuard}
                onOpenDiffTerminal={openDiffWorkspace}
              />
            )}

            <div
              className="workspace-grid redesigned-grid"
              data-space={activeSpace}
              data-collapsed={!desktopExpanded}
            >
              <ShellNavigation
                active={activeSpace}
                narrow={isNarrowNav}
                expanded={isNarrowNav ? mobileExpanded : desktopExpanded}
                onSelect={selectSpace}
                onClose={() => {
                  setMobileExpanded(false);
                }}
              />
              <main className="main-column" aria-label={`Espace ${destinationLabel(activeSpace)}`}>
                {!effectiveDemoMode && (
                  <HomeConnectionNotice
                    status={connectionState}
                    mode={effectiveDaemonStatusData?.mode ?? null}
                    disconnectReason={
                      transportDisconnectMessage ??
                      (daemonStatus.state === "error" ? (daemonStatus.message ?? null) : null)
                    }
                    transport={transport}
                    refreshSignal={connectedAttempt + healthProbeAttempt}
                    onRefresh={refreshConnectedHome}
                    onOpenActivity={() => {
                      selectSpace("activity");
                    }}
                  />
                )}
                {destinations.map((id) => {
                  const isActive = id === activeSpace;
                  return (
                    <div
                      key={
                        id === "overview" ||
                        id === "chat" ||
                        id === "workflows" ||
                        id === "settings"
                          ? id
                          : id + "/" + (selectedProjectId ?? "") + "/" + (choice?.id ?? "")
                      }
                      id={`space-panel-${id}`}
                      role="tabpanel"
                      aria-labelledby={
                        isNarrowNav
                          ? undefined
                          : `space-tab-${id === "automations" ? "workflows" : id}`
                      }
                      aria-label={isNarrowNav ? destinationLabel(id) : undefined}
                      hidden={!isActive}
                      className="space-tabpanel"
                    >
                      <SpaceErrorBoundary
                        spaceLabel={destinationLabel(id)}
                        resetKey={`${id}:${selectedProjectId ?? ""}`}
                        onReturnHome={() => {
                          selectSpace("overview");
                        }}
                      >
                        <Suspense
                          fallback={
                            <Skeleton
                              variant="space"
                              label="Ouverture de l’espace…"
                              className="space-loading"
                            />
                          }
                        >
                          {id === "chat" ? (
                            <ChatSpace
                              active={isActive}
                              {...(composeRequest > 0 ? { composeRequest } : {})}
                              {...(chatModelSwitchRequest > 0
                                ? { modelSwitchRequest: chatModelSwitchRequest }
                                : {})}
                              onOpenJourney={(destination, source) => {
                                selectSpace(destination);
                                if (destination === "workflows" && source) {
                                  setWorkflowIntent((current) => ({
                                    intent: source.intent,
                                    sourceRef: `message:${source.sourceMessageId}`,
                                    nonce: (current?.nonce ?? 0) + 1,
                                  }));
                                }
                              }}
                              transport={transport}
                              projectId={selectedProjectId}
                              operatorUid={effectiveDaemonStatusData?.operatorUid ?? null}
                              daemonReady={daemonReady}
                              demoMode={effectiveDemoMode}
                              onConfigureModel={() => {
                                navigateSettingsSubView("profiles");
                                selectSpace("settings");
                              }}
                            />
                          ) : !isActive ? null : id === "connectors" ? (
                            <ConnectorsSpace
                              transport={transport}
                              projectId={selectedProjectId}
                              projectName={connectedProjectsDir.selectedProject?.name ?? null}
                            />
                          ) : id === "overview" ? (
                            <>
                              <OverviewSpace
                                transport={transport}
                                daemonStatus={daemonStatus}
                                onNavigateSpace={(id) => {
                                  if (id === "chat") setComposeRequest((n) => n + 1);
                                  selectSpace(id);
                                }}
                                onConfigureModel={() => {
                                  navigateSettingsSubView("profiles");
                                  selectSpace("settings");
                                }}
                                onOpenApprovals={() => {
                                  navigateSettingsSubView("guard_isolation");
                                  selectSpace("settings");
                                }}
                                focusRequest={overviewFocusReq}
                                refreshSignal={connectedAttempt}
                                onRefresh={refreshConnectedHome}
                                autoLoad={
                                  !effectiveDemoMode && !blockAutoDaemonReads && daemonReady
                                }
                                onMutation={refreshConnectedHome}
                                onOpenTarget={openTarget}
                                onCreateAgent={(level) => {
                                  selectSpace("agents");
                                  setAgentCreationRequest((current) => ({
                                    level: level ?? "N+2",
                                    sequence: (current?.sequence ?? 0) + 1,
                                  }));
                                }}
                                {...(effectiveDemoMode ? { demoAgents: effectiveAgents } : {})}
                              />
                              <HomeDiagnostics
                                status={connectionState}
                                transport={transport}
                                refreshSignal={connectedAttempt}
                                onRefresh={refreshConnectedHome}
                                projectId={selectedProjectId}
                                project={connectedProjectsDir.selectedProject}
                                projects={connectedProjectsDir.projectsRead}
                                workspace={workspace}
                                overview={connectedOverviewRead}
                                initialReportAst={initialReportAst ?? null}
                                demo={
                                  effectiveDemoMode
                                    ? { diff: demoDiff, reportAst: demoReportAst }
                                    : null
                                }
                                agentTree={{
                                  agents: effectiveAgents,
                                  pool: effectivePool,
                                  loading:
                                    shouldFetchConnectedHome &&
                                    connectedAgentsRead.state === "loading",
                                  errorMessage:
                                    shouldFetchConnectedHome &&
                                    connectedAgentsRead.state === "error"
                                      ? `Agents indisponibles${connectedAgentsRead.code ? ` (${connectedAgentsRead.code})` : ""}`
                                      : null,
                                  selectedAgentId: effectiveSelectedAgent?.id ?? null,
                                  onSelectAgent: (agent) => {
                                    setUserSelectedAgent(agent);
                                    setLiveStatus(`Agent sélectionné : ${agent.name}`);
                                  },
                                }}
                                timeline={{
                                  totalEvents: eventTotalCount,
                                  selectedEventId: selectedEvent?.envelope.event_id ?? null,
                                  onSelectEvent: (item) => {
                                    setSelectedEvent(item);
                                    setLiveStatus(
                                      `Événement sélectionné : #${String(item.envelope.sequence)}`,
                                    );
                                  },
                                }}
                              />
                            </>
                          ) : id === "agents" ? (
                            <AgentsSpace
                              onOpenRun={(runId) => {
                                openTarget({
                                  kind: "run",
                                  id: runId,
                                  projectId: selectedProjectId,
                                  nonce: Date.now(),
                                });
                              }}
                              onOpenTerminal={(terminalId) => {
                                setTerminalSelection({
                                  id: terminalId,
                                  projectId: selectedProjectId,
                                  nonce: Date.now(),
                                });
                                selectSpace("activity");
                              }}
                              {...(agentCreationRequest
                                ? { creationRequest: agentCreationRequest }
                                : {})}
                              onNavigateSpace={selectSpace}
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
                          ) : id === "conversations" ? (
                            <MissionsSpace
                              transport={transport}
                              onNavigateSpace={selectSpace}
                              daemonReady={effectiveDemoMode || daemonReady}
                              {...(effectiveDemoMode ? { demoAgents: effectiveAgents } : {})}
                            />
                          ) : id === "workspaces" ? (
                            <WorkspacesSpace
                              transport={transport}
                              createRequest={workspaceCreateRequest}
                              {...(effectiveDemoMode
                                ? { diff: demoDiff, reportAst: demoReportAst }
                                : initialReportAst
                                  ? { reportAst: initialReportAst }
                                  : {})}
                              demoMode={effectiveDemoMode}
                              daemonReady={effectiveDemoMode || daemonReady}
                            />
                          ) : id === "workflows" || id === "automations" ? (
                            <WorkflowsSpace
                              {...(id === "workflows" && workflowIntent
                                ? {
                                    initialIntent: workflowIntent.intent,
                                    intentRequest: workflowIntent.nonce,
                                    sourceRef: workflowIntent.sourceRef,
                                  }
                                : {})}
                              {...(workflowWizardRequest > 0
                                ? { wizardRequest: workflowWizardRequest }
                                : {})}
                              onOpenMissions={() => {
                                selectSpace("conversations");
                              }}
                              {...(id === "automations"
                                ? { initialView: "automations" as const }
                                : {})}
                              transport={transport}
                              demoMode={effectiveDemoMode}
                              daemonReady={effectiveDemoMode || daemonReady}
                              connectionStatus={connectionState}
                              totalEvents={eventTotalCount}
                              laggingCount={effectiveDemoMode ? 0 : null}
                              selectedEventId={selectedEvent?.envelope.event_id ?? null}
                              onSelectEvent={(item) => {
                                setSelectedEvent(item);
                                setLiveStatus(
                                  `Événement sélectionné : #${String(item.envelope.sequence)}`,
                                );
                              }}
                              onApplied={refreshConnectedHome}
                              onMutation={refreshConnectedHome}
                            />
                          ) : id === "skills" ? (
                            <StudioSpace transport={transport} />
                          ) : id === "knowledge" ? (
                            <KnowledgeSpace
                              transport={transport}
                              {...(effectiveDemoMode
                                ? { diff: demoDiff, reportAst: demoReportAst }
                                : initialReportAst
                                  ? { reportAst: initialReportAst }
                                  : {})}
                              demoMode={effectiveDemoMode}
                              daemonReady={effectiveDemoMode || daemonReady}
                            />
                          ) : id === "activity" ? (
                            <>
                              <TerminalsSpace
                                {...(terminalSelection?.projectId === selectedProjectId
                                  ? {
                                      selectedTerminalId: terminalSelection.id,
                                      selectionRequest: terminalSelection.nonce,
                                    }
                                  : {})}
                                transport={transport}
                                demoMode={effectiveDemoMode}
                                daemonReady={effectiveDemoMode || daemonReady}
                                showActivityHeading
                                onMutation={refreshConnectedHome}
                              />
                              <TimelinePanel
                                compact
                                transport={transport}
                                demoMode={effectiveDemoMode}
                                enabled={daemonReady}
                                connectionStatus={connectionState}
                                projectId={selectedProjectId}
                                totalEvents={eventTotalCount}
                                laggingCount={effectiveDemoMode ? 0 : null}
                                selectedEventId={
                                  navigationTarget?.kind === "event"
                                    ? (navigationTarget.id ?? null)
                                    : (selectedEvent?.envelope.event_id ?? null)
                                }
                                onSelectEvent={(item) => {
                                  setSelectedEvent(item);
                                  setLiveStatus(
                                    `Événement sélectionné : #${String(item.envelope.sequence)}`,
                                  );
                                }}
                                refreshSignal={connectedAttempt}
                              />
                              <AgentTreePanel
                                compact
                                agents={effectiveAgents}
                                pool={effectivePool}
                                loading={
                                  shouldFetchConnectedHome &&
                                  connectedAgentsRead.state === "loading"
                                }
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
                          ) : id === "reports" ? (
                            <ReportsSpace
                              transport={transport}
                              {...(effectiveDemoMode
                                ? { diff: demoDiff, reportAst: demoReportAst }
                                : initialReportAst
                                  ? { reportAst: initialReportAst }
                                  : {})}
                              demoMode={effectiveDemoMode}
                              daemonReady={effectiveDemoMode || daemonReady}
                            />
                          ) : (
                            <SettingsSpace
                              transport={transport}
                              activeProject={selectedProjectId}
                              initialSubView={settingsSubView}
                              subViewRequest={settingsSubViewRequest}
                              {...(providerWizardRequest > 0 ? { providerWizardRequest } : {})}
                              onMutation={refreshConnectedHome}
                            />
                          )}
                        </Suspense>
                      </SpaceErrorBoundary>
                    </div>
                  );
                })}
              </main>

              {hasInspector ? (
                <details
                  ref={inspectorDetailsRef}
                  className="shell-inspection inspector-disclosure"
                >
                  <summary>Inspecter la sélection</summary>
                  <InspectorPanel
                    selectedAgent={effectiveSelectedAgent}
                    selectedEvent={
                      selectedEvent?.envelope.project_id === selectedProjectId || effectiveDemoMode
                        ? selectedEvent
                        : null
                    }
                  />
                </details>
              ) : null}
            </div>
          </div>
        </NavigationTargetContext.Provider>
      </ProjectContext.Provider>
    </RuntimeContext.Provider>
  );
}

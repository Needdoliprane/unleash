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
import { createTauriTransportAdapter } from "./ipc/tauriBridge";
import type {
  AgentNode,
  GuiQueryInput,
  MarkdownDocumentAst,
  SpaceId,
  ThemeMode,
  TimelineEventItem,
  TransportAdapter,
} from "./ipc/types";
import { useIpcRead } from "./ipc/useIpcRead";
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

const DAEMON_STATUS_REQUEST: GuiQueryInput = { project_id: null, payload: {} };

type HeaderConnectionState = "connected" | "daemon non prêt" | "disconnected" | "connecting";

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
  agentCount?: number;
  eventTotalCount?: number;
  diffLineCount?: number;
  initialReportAst?: MarkdownDocumentAst;
};

export function App({
  transport: providedTransport,
  initialTheme = "light",
  agentCount = 1000,
  eventTotalCount = 100_000,
  diffLineCount = 10_000,
  initialReportAst,
}: AppProps) {
  const transport = useMemo(
    () => providedTransport ?? createTauriTransportAdapter(),
    [providedTransport],
  );
  const [theme, setTheme] = useState<ThemeMode>(initialTheme);
  const [activeSpace, setActiveSpace] = useState<SpaceId>("overview");
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteQuery, setPaletteQuery] = useState("");
  const tabRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const paletteInputRef = useRef<HTMLInputElement | null>(null);
  const paletteDialogRef = useRef<HTMLDivElement | null>(null);
  const paletteOpenerRef = useRef<HTMLElement | null>(null);
  const wasPaletteOpenRef = useRef(false);

  const hasInspector =
    activeSpace === "overview" ||
    activeSpace === "agents" ||
    activeSpace === "conversations" ||
    activeSpace === "activity";
  const showsMissionFixture = activeSpace === "overview";

  const daemonStatus = useIpcRead(
    transport,
    "GetDaemonStatus",
    DAEMON_STATUS_REQUEST,
    decodeDaemonStatusSummary,
  );
  const connectionState: HeaderConnectionState =
    daemonStatus.state === "ready"
      ? daemonStatus.data.mode === "ready"
        ? "connected"
        : "daemon non prêt"
      : daemonStatus.state === "error"
        ? "disconnected"
        : "connecting";

  const [reportAst, setReportAst] = useState<MarkdownDocumentAst>(
    () => initialReportAst ?? buildInitialReportAst(),
  );
  const [liveStatus, setLiveStatus] = useState("OVPT Unleash prêt");

  const agents = useMemo(() => buildAgentTree(agentCount), [agentCount]);
  const diff = useMemo(() => buildTenThousandLineDiff(diffLineCount), [diffLineCount]);

  const [selectedAgent, setSelectedAgent] = useState<AgentNode | null>(() => agents[0] ?? null);
  const [selectedEvent, setSelectedEvent] = useState<TimelineEventItem | null>(null);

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
      } else if (event.key === "Escape" && paletteOpen) {
        event.preventDefault();
        closePalette();
      }
    };
    window.addEventListener("keydown", onGlobalKeyDown);
    return () => {
      window.removeEventListener("keydown", onGlobalKeyDown);
    };
  }, [closePalette, openPalette, paletteOpen]);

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
    setReportAst(parsed);
    setLiveStatus(`AST Markdown recalculé côté hôte (${String(parsed.total_nodes)} nœuds)`);
  };

  const filteredPaletteGroups = useMemo(() => {
    const needle = paletteQuery.trim().toLowerCase();
    if (!needle) {
      return PARITY_GROUPS.slice(0, 12);
    }
    return PARITY_GROUPS.filter(
      (group) =>
        group.id.toLowerCase().includes(needle) ||
        group.title.toLowerCase().includes(needle) ||
        group.spaceId.toLowerCase().includes(needle) ||
        group.operations.some((op) => op.operation.toLowerCase().includes(needle)),
    ).slice(0, 15);
  }, [paletteQuery]);

  const activeSpaceDef = getSpaceDefinition(activeSpace);

  return (
    <div className="app-shell" data-theme={theme}>
      <header className="top-header">
        <div className="brand-group">
          <h1 className="brand-title">OVPT Unleash</h1>
          <span className={connectionBadgeClass(connectionState)} aria-live="polite">
            IPC unleash.ipc.v2 · {connectionState}
          </span>
          {showsMissionFixture ? (
            <span className="badge">Mode : {M0_MISSION_SUMMARY.mode}</span>
          ) : null}
        </div>

        <div className="header-meta">
          <span
            className={showsMissionFixture ? "mono" : "sr-only"}
            role="status"
            aria-live="polite"
            data-testid="app-live-status"
          >
            {liveStatus}
          </span>
          {showsMissionFixture ? (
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

      <ModalOverlay
        className="palette-backdrop"
        isOpen={paletteOpen}
        onOpenChange={(open) => {
          if (!open) {
            closePalette();
          }
        }}
        isDismissable
      >
        <Modal className="palette-modal">
          <Dialog aria-label="Palette de commandes OVPT Unleash">
            <div ref={paletteDialogRef} className="palette-dialog panel-card">
              <div className="panel-header">
                <h2 className="panel-title">Palette — 10 espaces &amp; 58 groupes PAR</h2>
                <Button className="control-button" onPress={closePalette}>
                  Fermer (Échap)
                </Button>
              </div>
              <label className="space-field">
                <span>Filtrer espace, groupe PAR ou opération</span>
                <input
                  ref={paletteInputRef}
                  type="search"
                  className="control-input"
                  placeholder="Ex : PAR-SKILLS-01, Settings, BeginSecretImport…"
                  value={paletteQuery}
                  onChange={(e) => {
                    setPaletteQuery(e.currentTarget.value);
                  }}
                />
              </label>
              <div className="palette-section">
                <h3>Espaces GUI</h3>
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
                      {space.label} ({space.groupCountLabel})
                    </Button>
                  ))}
                </div>
              </div>
              <div className="palette-section">
                <h3>Groupes de parité correspondants</h3>
                <ul className="space-list">
                  {filteredPaletteGroups.map((group) => (
                    <li key={group.id} className="space-list-row">
                      <div>
                        <strong className="mono">{group.id}</strong> — {group.title}
                      </div>
                      <Button
                        className="control-button"
                        onPress={() => {
                          selectSpace(group.spaceId);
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
          <div className="nav-list" role="tablist" aria-orientation="vertical">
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
                  {showsMissionFixture ? (
                    <span className="mono">{space.groupCountLabel}</span>
                  ) : null}
                </button>
              );
            })}
          </div>
        </nav>

        <main className="main-column" aria-label={`Espace ${activeSpaceDef.label}`}>
          <div
            id={`space-panel-${activeSpace}`}
            role="tabpanel"
            aria-labelledby={`space-tab-${activeSpace}`}
            className="space-tabpanel"
          >
            {activeSpace === "overview" ? (
              <>
                <section className="mission-header-card" aria-labelledby="mission-heading">
                  <h2 id="mission-heading" className="mission-title">
                    {M0_MISSION_SUMMARY.title}
                  </h2>
                  <p className="mission-objective">{M0_MISSION_SUMMARY.objective}</p>
                  <div className="status-strip">
                    <span className="badge">Responsable : {M0_MISSION_SUMMARY.ownerLabel}</span>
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

                <OverviewSpace
                  transport={transport}
                  daemonStatus={daemonStatus}
                  onNavigateSpace={selectSpace}
                  autoLoad={false}
                />

                <AgentTreePanel
                  agents={agents}
                  pool={M0_MISSION_SUMMARY.pool}
                  selectedAgentId={selectedAgent?.id ?? null}
                  onSelectAgent={(agent) => {
                    setSelectedAgent(agent);
                    setLiveStatus(`Agent sélectionné : ${agent.name}`);
                  }}
                />

                <TimelinePanel
                  totalEvents={eventTotalCount}
                  laggingCount={0}
                  selectedEventId={selectedEvent?.envelope.event_id ?? null}
                  onSelectEvent={(item) => {
                    setSelectedEvent(item);
                    setLiveStatus(`Événement sélectionné : #${String(item.envelope.sequence)}`);
                  }}
                />

                <DiffAndReportPanel diff={diff} reportAst={reportAst} />

                <TerminalPanel terminal={M0_TERMINAL_INITIAL} transport={transport} />
              </>
            ) : null}

            {activeSpace === "agents" ? (
              <AgentsSpace
                transport={transport}
                agents={agents}
                pool={M0_MISSION_SUMMARY.pool}
                selectedAgentId={selectedAgent?.id ?? null}
                onSelectAgent={(agent) => {
                  setSelectedAgent(agent);
                  setLiveStatus(`Agent sélectionné : ${agent.name}`);
                }}
              />
            ) : null}

            {activeSpace === "conversations" ? <MissionsSpace transport={transport} /> : null}

            {activeSpace === "workspaces" ? (
              <WorkspacesSpace transport={transport} diff={diff} reportAst={reportAst} />
            ) : null}

            {activeSpace === "workflows" ? (
              <WorkflowsSpace
                transport={transport}
                totalEvents={eventTotalCount}
                laggingCount={0}
                selectedEventId={selectedEvent?.envelope.event_id ?? null}
                onSelectEvent={(item) => {
                  setSelectedEvent(item);
                  setLiveStatus(`Événement sélectionné : #${String(item.envelope.sequence)}`);
                }}
              />
            ) : null}

            {activeSpace === "skills" ? <StudioSpace transport={transport} /> : null}

            {activeSpace === "knowledge" ? (
              <KnowledgeSpace transport={transport} diff={diff} reportAst={reportAst} />
            ) : null}

            {activeSpace === "activity" ? (
              <>
                <TerminalsSpace transport={transport} showActivityHeading />
                <TimelinePanel
                  totalEvents={eventTotalCount}
                  laggingCount={0}
                  selectedEventId={selectedEvent?.envelope.event_id ?? null}
                  onSelectEvent={(item) => {
                    setSelectedEvent(item);
                    setLiveStatus(`Événement sélectionné : #${String(item.envelope.sequence)}`);
                  }}
                />
                <AgentTreePanel
                  agents={agents}
                  pool={M0_MISSION_SUMMARY.pool}
                  selectedAgentId={selectedAgent?.id ?? null}
                  onSelectAgent={(agent) => {
                    setSelectedAgent(agent);
                    setLiveStatus(`Agent sélectionné : ${agent.name}`);
                  }}
                />
              </>
            ) : null}

            {activeSpace === "reports" ? (
              <ReportsSpace transport={transport} diff={diff} reportAst={reportAst} />
            ) : null}

            {activeSpace === "settings" ? <SettingsSpace transport={transport} /> : null}
          </div>
        </main>

        {hasInspector ? (
          <InspectorPanel selectedAgent={selectedAgent} selectedEvent={selectedEvent} />
        ) : null}
      </div>

      {showsMissionFixture ? (
        <footer className="footer-bar">
          <span>OVPT Unleash — 10 espaces complets (Tauri 2 + React 19 + TS strict)</span>
          <span className="mono">
            58 groupes PAR · 0 règle métier dans le renderer · WCAG 2.2 AA cible
          </span>
        </footer>
      ) : null}
    </div>
  );
}

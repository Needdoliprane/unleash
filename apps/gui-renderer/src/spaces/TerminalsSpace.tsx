// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import { TerminalPanel } from "../components/TerminalPanel";
import { M0_TERMINAL_INITIAL } from "../data/m0Fixtures";
import { buildSendTerminalInputCommand } from "../ipc/terminalInput";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { GuiQueryInput, TerminalProjection, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  formatApprovalReason,
  formatEnumLabel,
  isValidUuid,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";
import { BackupsPanel } from "./terminals/BackupsPanel";
import {
  decodeProcesses,
  decodeRecovery,
  decodeTerminalLog,
  formatPlainTerminalLog,
  formatProcessObservationTime,
  formatProcessState,
  isActiveProcessState,
  processSessionOptions,
  type HumanDispositionChoice,
  type ReconcileOutcomeChoice,
} from "./terminals/terminalReads";
import "../styles/settings-terminals.css";

const EMPTY_TERMINAL_LINES: string[] = [];

export function TerminalsSpace({
  transport,
  terminal: providedTerminal,
  demoMode = false,
  daemonReady = true,
  onMutation,
  selectedTerminalId: requestedTerminalId = null,
  selectionRequest = 0,
}: {
  transport: TransportAdapter;
  terminal?: TerminalProjection | null;
  showActivityHeading?: boolean;
  demoMode?: boolean;
  daemonReady?: boolean;
  onMutation?: () => void;
  selectedTerminalId?: string | null;
  selectionRequest?: number;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [manualSelection, setManualSelection] = useState<{
    uuid: string;
    forId: string | null;
    forRequest: number;
  } | null>(null);
  const clearedExternal =
    manualSelection !== null &&
    manualSelection.forId === requestedTerminalId &&
    manualSelection.forRequest === selectionRequest;
  const externalTarget = clearedExternal ? null : requestedTerminalId;
  const selectedProcessUuid = clearedExternal ? manualSelection.uuid : null;
  const [selectedActionId, setSelectedActionId] = useState<string | null>(null);
  const [logs, setLogs] = useState<{ key: string; offset: number } | null>(null);
  const [tail, setTail] = useState<{ key: string; head: number } | null>(null);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [inputSeqs, setInputSeqs] = useState<Record<string, number>>({});
  const [backupsOpened, setBackupsOpened] = useState(false);
  const [rows, setRows] = useState(24);
  const [cols, setCols] = useState(100);
  const [recoveryFilter, setRecoveryFilter] = useState("");
  const ptyInputRef = useRef<HTMLInputElement | null>(null);
  const [reconcileOutcome, setReconcileOutcome] = useState<ReconcileOutcomeChoice | "">("");
  const [reconcileReason, setReconcileReason] = useState(
    "Réconciliation explicite après inspection",
  );
  const [humanDisposition, setHumanDisposition] = useState<HumanDispositionChoice>("");
  const [humanOutcomeReason, setHumanOutcomeReason] = useState(
    "Décision humaine enregistrée sans fabriquer de succès",
  );
  const [confirmResolveOutcome, setConfirmResolveOutcome] = useState(false);

  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const activeProject = projectsDir.selectedProjectId;

  const processReq = useMemo<GuiQueryInput | null>(
    () => (daemonReady && activeProject ? { project_id: activeProject, payload: {} } : null),
    [activeProject, daemonReady],
  );
  const recoveryReq = useMemo<GuiQueryInput | null>(
    () => (daemonReady ? { project_id: null, payload: {} } : null),
    [daemonReady],
  );
  const processesRead = useIpcRead(
    transport,
    "ListProcesses",
    processReq,
    decodeProcesses,
    attempt,
  );
  const recoveryRead = useIpcRead(
    transport,
    "InspectRecovery",
    recoveryReq,
    decodeRecovery,
    attempt,
  );
  const selectedProcess = useMemo(() => {
    const processes =
      processesRead.state === "ready" ? processesRead.data : (processesRead.previousData ?? []);
    if (externalTarget) {
      return processes.find((process) => process.terminalId === externalTarget) ?? null;
    }
    if (selectedProcessUuid) {
      const match = processes.find((p) => p.processRunUuid === selectedProcessUuid);
      if (match) {
        return match;
      }
    }
    return (
      processes.find((process) => process.terminalId && isActiveProcessState(process.state)) ??
      processes.find((process) => process.terminalId) ??
      processes[0] ??
      null
    );
  }, [processesRead, selectedProcessUuid, externalTarget]);
  const lastObservation = formatProcessObservationTime(selectedProcess?.lastObservedAtMs ?? null);

  const terminalKey = selectedProcess
    ? `${activeProject ?? ""}:${selectedProcess.processRunUuid}:${String(selectedProcess.fence)}`
    : "";
  const ptyInput = drafts[terminalKey] ?? "";
  const browsingHistory = logs?.key === terminalKey;
  const logOffset = browsingHistory
    ? logs.offset
    : Math.max(0, (tail?.key === terminalKey ? tail.head : 0) - 4096);
  const selectedTerminalId = selectedProcess?.terminalId ?? null;
  const logReq = useMemo<GuiQueryInput | null>(() => {
    if (!activeProject || !selectedTerminalId) return null;
    return {
      project_id: activeProject,
      payload: {
        terminal_id: selectedTerminalId,
        after_offset: logOffset,
        max_bytes: 4096,
      },
    };
  }, [activeProject, logOffset, selectedTerminalId]);
  const decodeLogPage = useCallback(
    (value: unknown) => ({
      ...decodeTerminalLog(value),
      requestedTerminalId: selectedTerminalId,
      requestedOffset: logOffset,
    }),
    [logOffset, selectedTerminalId],
  );
  const logRead = useIpcRead(transport, "ReadTerminalLog", logReq, decodeLogPage, attempt);
  const recentLog = logRead.state === "ready" ? logRead.data : logRead.previousData;
  const logLines =
    recentLog?.requestedTerminalId === selectedTerminalId && recentLog.requestedOffset === logOffset
      ? recentLog.lines
      : EMPTY_TERMINAL_LINES;

  useEffect(() => {
    if (
      !browsingHistory &&
      logRead.state === "ready" &&
      logRead.data.requestedTerminalId === selectedTerminalId &&
      logRead.data.headOffset !== undefined
    ) {
      const head = logRead.data.headOffset;
      setTail((previous) =>
        previous?.key === terminalKey && previous.head === head
          ? previous
          : { key: terminalKey, head },
      );
    }
  }, [browsingHistory, logRead, selectedTerminalId, terminalKey]);

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  // The event stream does not publish volatile PTY bytes. Read only while this
  // selected process is live, and wait for each response before scheduling again.
  useEffect(() => {
    if (
      !daemonReady ||
      !selectedTerminalId ||
      !selectedProcess ||
      !isActiveProcessState(selectedProcess.state) ||
      processesRead.state !== "ready" ||
      logRead.state === "loading"
    )
      return;
    const timer = window.setTimeout(refresh, 1000);
    return () => {
      window.clearTimeout(timer);
    };
  }, [daemonReady, selectedTerminalId, selectedProcess, processesRead.state, logRead, refresh]);

  const cmd = useSpaceCommand(transport, (op) => {
    if (op === "ReconcileAction" || op === "ResolveActionOutcome" || op === "StopProcess") {
      onMutation?.();
    }
    refresh();
  });

  const recoveryItems = useMemo(() => {
    const raw =
      recoveryRead.state === "ready" ? recoveryRead.data : (recoveryRead.previousData ?? []);
    const needle = recoveryFilter.trim().toLowerCase();
    if (!needle) {
      return raw;
    }
    return raw.filter(
      (item) =>
        item.actionId.toLowerCase().includes(needle) ||
        item.reason.toLowerCase().includes(needle) ||
        item.classification.toLowerCase().includes(needle),
    );
  }, [recoveryFilter, recoveryRead]);
  const selectedRecoveryItem = useMemo(() => {
    if (selectedActionId) {
      const match = recoveryItems.find((item) => item.actionId === selectedActionId);
      if (match) {
        return match;
      }
    }
    return recoveryItems[0] ?? null;
  }, [recoveryItems, selectedActionId]);

  const effectiveInputSeq = Math.max(
    inputSeqs[terminalKey] ?? 1,
    selectedProcess?.nextInputSeq ?? 1,
  );
  const liveTerminal = useMemo<TerminalProjection | null>(() => {
    if (!selectedProcess?.terminalId) return null;
    return {
      processRunUuid: selectedProcess.processRunUuid,
      terminalId: selectedProcess.terminalId,
      projectId: activeProject,
      worktree: selectedProcess.worktree,
      leaseId: selectedProcess.leaseId,
      fence: selectedProcess.fence,
      controlRevision: selectedProcess.controlRevision,
      nextInputSeq: selectedProcess.nextInputSeq,
      attached: isActiveProcessState(selectedProcess.state) && selectedProcess.leaseId !== null,
      initialLines: logLines,
    };
  }, [activeProject, logLines, selectedProcess]);
  const terminal =
    providedTerminal !== undefined
      ? providedTerminal
      : demoMode
        ? M0_TERMINAL_INITIAL
        : liveTerminal;
  const hasTerminalTarget = Boolean(
    activeProject &&
    (processesRead.state === "ready" ||
      (processesRead.state === "loading" && processesRead.previousData !== undefined)) &&
    selectedProcess?.terminalId &&
    isValidUuid(selectedProcess.processRunUuid),
  );
  const submitting = cmd.state.kind === "submitting";
  const isProcessActive = selectedProcess ? isActiveProcessState(selectedProcess.state) : false;
  const canAcquireControl =
    !readOnlySession &&
    !submitting &&
    hasTerminalTarget &&
    (isProcessActive || selectedProcess?.state === "suspect");
  const actionRevision = selectedProcess?.actionRevision ?? null;
  const hasControlLease = Boolean(selectedProcess?.leaseId);
  const canUseLease = !readOnlySession && hasTerminalTarget && isProcessActive && hasControlLease;
  const canReconcileProcess = Boolean(
    !readOnlySession &&
    !submitting &&
    hasTerminalTarget &&
    selectedRecoveryItem &&
    selectedRecoveryItem.lastDispatchId &&
    isValidUuid(selectedRecoveryItem.lastDispatchId),
  );
  const canResolveOutcome = Boolean(
    !readOnlySession &&
    !submitting &&
    selectedRecoveryItem &&
    humanDisposition !== "" &&
    humanOutcomeReason.trim().length > 0 &&
    confirmResolveOutcome,
  );

  return (
    <section className="space-stack terminals-space" aria-labelledby={headingId}>
      <div className="local-page-header">
        <h2 id={headingId} className="local-page-heading">
          Terminaux
        </h2>
        <Button className="control-button" onPress={refresh}>
          Actualiser les sessions
        </Button>
      </div>
      {externalTarget && processesRead.state === "ready" && !selectedProcess && (
        <p role="status">Le terminal demandé n’est pas présent dans les sessions de ce projet.</p>
      )}
      <section className="panel-card space-panel terminals-workbench">
        <div className="terminal-target">
          {daemonReady &&
          activeProject &&
          (processesRead.state !== "ready" || processesRead.data.length > 0) ? (
            <QueryStateView
              reading={processesRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Les terminaux des exécutions du projet apparaîtront ici."
              loadingLabel="Lecture des sessions…"
              errorLabel="Impossible de lire les sessions."
              onRetry={refresh}
            >
              {(items) => (
                <SmartField
                  label="Session"
                  value={selectedProcess?.processRunUuid ?? ""}
                  options={processSessionOptions(items)}
                  onValueChange={(id) => {
                    if (id) {
                      setManualSelection({
                        uuid: id,
                        forId: requestedTerminalId,
                        forRequest: selectionRequest,
                      });
                    }
                  }}
                />
              )}
            </QueryStateView>
          ) : null}
          {selectedProcess ? (
            <div
              className="terminal-path"
              role="status"
              aria-live="polite"
              aria-atomic="true"
              aria-label="État de la session"
            >
              <span className="badge">
                Dernier état observé : {formatProcessState(selectedProcess.state)}
              </span>
              {lastObservation ? (
                <span>
                  Observé le <time dateTime={lastObservation.iso}>{lastObservation.label}</time>
                </span>
              ) : (
                <span>Heure d’observation inconnue</span>
              )}
              {isProcessActive ? (
                <span className={hasControlLease ? "badge" : "badge badge-attention"}>
                  Contrôle terminal : {hasControlLease ? "bail référencé" : "requis"}
                </span>
              ) : null}
            </div>
          ) : null}
        </div>

        <TerminalPanel
          historyKey={browsingHistory ? `page:${String(logOffset)}` : "live"}
          terminal={terminal}
          transport={transport}
          showInput={false}
          emptyLabel={
            activeProject
              ? "Les sessions apparaîtront ici lorsqu’une exécution ouvre un terminal."
              : "Choisissez un projet pour afficher ses sessions."
          }
          onInputSent={refresh}
        />
        {selectedProcess ? (
          <div className="terminal-controls">
            <div className="space-actions space-mt-2">
              <Button
                className="control-button control-button-primary"
                isPending={submitting}
                isDisabled={!canAcquireControl}
                onPress={() => {
                  if (!activeProject || !selectedProcess.terminalId) {
                    return;
                  }
                  void cmd.submit("AcquireTerminal", {
                    projectId: activeProject,
                    aggregateId: selectedProcess.terminalId,
                    expectedRevision: selectedProcess.controlRevision,
                    payload: {
                      terminal_id: selectedProcess.terminalId,
                      process_run_uuid: selectedProcess.processRunUuid,
                      scope_revision: projectsDir.selectedProject?.revision ?? 1,
                      control_mode: "exclusive",
                    },
                  });
                }}
              >
                Prendre le contrôle
              </Button>
              <Button
                className="control-button"
                isPending={submitting}
                isDisabled={!canUseLease || submitting}
                onPress={() => {
                  if (
                    !canUseLease ||
                    !activeProject ||
                    !selectedProcess.terminalId ||
                    !selectedProcess.leaseId
                  ) {
                    return;
                  }
                  void cmd.submit("ReleaseTerminal", {
                    projectId: activeProject,
                    aggregateId: selectedProcess.terminalId,
                    expectedRevision: selectedProcess.controlRevision,
                    payload: {
                      terminal_id: selectedProcess.terminalId,
                      process_run_uuid: selectedProcess.processRunUuid,
                      lease_id: selectedProcess.leaseId,
                      fence: selectedProcess.fence,
                    },
                  });
                }}
              >
                Libérer le contrôle
              </Button>
              <Button
                className="control-button"
                isPending={submitting}
                isDisabled={
                  readOnlySession ||
                  submitting ||
                  !hasTerminalTarget ||
                  !isProcessActive ||
                  actionRevision === null
                }
                onPress={() => {
                  if (
                    !isProcessActive ||
                    !activeProject ||
                    !selectedProcess.terminalId ||
                    actionRevision === null
                  ) {
                    return;
                  }
                  void cmd.submit("StopProcess", {
                    projectId: activeProject,
                    aggregateId: selectedProcess.terminalId,
                    expectedRevision: actionRevision,
                    payload: {
                      terminal_id: selectedProcess.terminalId,
                      process_run_uuid: selectedProcess.processRunUuid,
                      reason: "Arrêt explicite depuis Activity",
                    },
                  });
                }}
              >
                Arrêter le processus
              </Button>
            </div>
            {isProcessActive && !hasControlLease ? (
              <p className="space-muted">Prenez le contrôle pour écrire dans ce terminal.</p>
            ) : null}

            <details className="local-disclosure">
              <summary>Dimensions du terminal</summary>
              <div className="space-inline-form space-mt-2">
                <label className="space-field">
                  <span>Lignes</span>
                  <input
                    type="number"
                    min={1}
                    max={500}
                    className="control-input mono"
                    value={rows}
                    onChange={(e) => {
                      setRows(Number(e.currentTarget.value) || 24);
                    }}
                  />
                </label>
                <label className="space-field">
                  <span>Colonnes</span>
                  <input
                    type="number"
                    min={1}
                    max={1000}
                    className="control-input mono"
                    value={cols}
                    onChange={(e) => {
                      setCols(Number(e.currentTarget.value) || 100);
                    }}
                  />
                </label>
                <Button
                  className="control-button"
                  isPending={submitting}
                  isDisabled={!canUseLease || submitting}
                  onPress={() => {
                    if (
                      submitting ||
                      !canUseLease ||
                      !activeProject ||
                      !selectedProcess.terminalId ||
                      !selectedProcess.leaseId
                    ) {
                      return;
                    }
                    void cmd.submit("ResizeTerminal", {
                      projectId: activeProject,
                      aggregateId: selectedProcess.terminalId,
                      expectedRevision: selectedProcess.controlRevision,
                      payload: {
                        terminal_id: selectedProcess.terminalId,
                        process_run_uuid: selectedProcess.processRunUuid,
                        lease_id: selectedProcess.leaseId,
                        fence: selectedProcess.fence,
                        rows,
                        cols,
                      },
                    });
                  }}
                >
                  Redimensionner ({String(rows)}×{String(cols)})
                </Button>
              </div>
            </details>
          </div>
        ) : null}

        {selectedProcess?.terminalId ? (
          <div className="terminal-entry">
            <form
              className="space-inline-form space-mt-2"
              onSubmit={(event) => {
                event.preventDefault();
                if (!canUseLease) return;
                const sentSeq = effectiveInputSeq;
                const built = buildSendTerminalInputCommand({
                  projectId: activeProject,
                  terminalId: selectedProcess.terminalId,
                  processRunUuid: selectedProcess.processRunUuid,
                  leaseId: selectedProcess.leaseId,
                  fence: selectedProcess.fence,
                  controlRevision: selectedProcess.controlRevision,
                  inputSeq: sentSeq,
                  inputText: ptyInput,
                });
                if (!built) {
                  return;
                }
                void cmd
                  .submit("SendTerminalInput", {
                    projectId: built.project_id,
                    aggregateId: built.aggregate_id,
                    expectedRevision: built.expected_revision,
                    payload: built.payload,
                  })
                  .then((ok) => {
                    if (ok) {
                      setDrafts((previous) =>
                        previous[terminalKey] === ptyInput
                          ? { ...previous, [terminalKey]: "" }
                          : previous,
                      );
                      setInputSeqs((previous) => ({ ...previous, [terminalKey]: sentSeq + 1 }));
                    } else {
                      ptyInputRef.current?.focus();
                    }
                  });
              }}
            >
              <label className="space-field">
                <span>Commande</span>
                <input
                  ref={ptyInputRef}
                  className="control-input mono"
                  data-testid="terminals-pty-input"
                  value={ptyInput}
                  placeholder={canUseLease ? "Saisir une commande" : undefined}
                  disabled={!canUseLease}
                  onChange={(e) => {
                    const value = e.currentTarget.value;
                    setDrafts((previous) => ({ ...previous, [terminalKey]: value }));
                  }}
                />
              </label>
              <Button
                type="submit"
                className="control-button control-button-primary"
                isDisabled={!canUseLease || !ptyInput.trim()}
                isPending={cmd.state.kind === "submitting"}
              >
                Envoyer au terminal
              </Button>
            </form>
            <details className="local-disclosure">
              <summary>Historique du terminal</summary>
              <QueryStateView
                reading={logRead}
                emptyCheck={(page) => page.lines.length === 0 && page.nextOffset === null}
                emptyLabel="Aucune sortie sur cette page."
                loadingLabel="Lecture du journal…"
                errorLabel="Impossible de lire le journal."
                onRetry={refresh}
              >
                {(page) => (
                  <>
                    <pre className="mono space-code-preview">
                      {formatPlainTerminalLog(page.lines)}
                    </pre>
                    <div className="space-actions space-mt-2">
                      <Button
                        className="control-button"
                        isDisabled={logOffset === 0}
                        onPress={() => {
                          setLogs({ key: terminalKey, offset: Math.max(0, logOffset - 4096) });
                        }}
                      >
                        Page précédente
                      </Button>
                      <Button
                        className="control-button"
                        isDisabled={page.nextOffset === null || page.nextOffset === logOffset}
                        onPress={() => {
                          if (page.nextOffset !== null)
                            setLogs({ key: terminalKey, offset: page.nextOffset });
                        }}
                      >
                        Page suivante
                      </Button>
                    </div>
                    <p className="mono space-muted">
                      Offset {String(page.offset)} · séquence d’entrée {String(effectiveInputSeq)}
                    </p>
                  </>
                )}
              </QueryStateView>
            </details>
          </div>
        ) : null}

        <CommandFeedbackBox
          state={cmd.state}
          testId="terminals-command-feedback"
          onRetryPreserved={() => {
            void cmd.retryPreserved();
          }}
          onInspectReceipt={() => {
            void cmd.inspectReceipt();
          }}
        />
      </section>

      <details className="panel-card space-panel local-disclosure terminal-support">
        <summary>
          Actions à réconcilier{" "}
          {recoveryItems.length > 0 ? `(${String(recoveryItems.length)})` : ""}
        </summary>
        <section
          className="terminal-recovery"
          aria-label="Réconciliation des actions en issue inconnue"
        >
          <div className="panel-header">
            <label className="space-field">
              <span className="sr-only">Filtrer les actions en issue inconnue</span>
              <input
                type="search"
                className="control-input"
                placeholder="Filtrer par action ou motif…"
                value={recoveryFilter}
                onChange={(e) => {
                  setRecoveryFilter(e.currentTarget.value);
                }}
              />
            </label>
          </div>
          <QueryStateView
            reading={recoveryRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune action en issue inconnue en attente de réconciliation."
            onRetry={refresh}
          >
            {() =>
              recoveryItems.length === 0 ? (
                <p className="space-empty-note">
                  Aucune action en issue inconnue ne correspond au filtre.
                </p>
              ) : (
                <ul className="space-list">
                  {recoveryItems.map((item) => (
                    <li
                      key={item.actionId}
                      className="space-list-row"
                      data-selected={selectedRecoveryItem?.actionId === item.actionId}
                    >
                      <div>
                        <strong>{formatApprovalReason(item.reason)}</strong>
                        <p className="space-subtitle">{formatEnumLabel(item.classification)}</p>
                        <details className="local-disclosure">
                          <summary>Détails techniques</summary>
                          <p className="mono">
                            {item.actionId} · {formatEnumLabel(item.reconcileStrategy)} · rév{" "}
                            {String(item.revision)}
                          </p>
                          {item.lastDispatchId ? (
                            <p className="mono">Dispatch {item.lastDispatchId}</p>
                          ) : null}
                        </details>
                      </div>
                      <div className="header-meta">
                        <span className="badge badge-unknown">{formatEnumLabel(item.state)}</span>
                        <Button
                          className="control-button"
                          aria-pressed={selectedRecoveryItem?.actionId === item.actionId}
                          onPress={() => {
                            setSelectedActionId(item.actionId);
                          }}
                        >
                          Sélectionner
                        </Button>
                      </div>
                    </li>
                  ))}
                </ul>
              )
            }
          </QueryStateView>

          <div className="space-form-grid">
            <label className="space-field">
              <span>Issue constatée</span>
              <select
                className="control-input"
                value={reconcileOutcome}
                onChange={(e) => {
                  setReconcileOutcome(e.currentTarget.value as ReconcileOutcomeChoice | "");
                }}
              >
                <option value="">Choisir un constat</option>
                <option value="confirmed_failure_no_effect">
                  {formatEnumLabel("confirmed_failure_no_effect")}
                </option>
                <option value="still_running">{formatEnumLabel("still_running")}</option>
                <option value="conflict">{formatEnumLabel("conflict")}</option>
                <option value="unknown">{formatEnumLabel("unknown")}</option>
                <option value="confirmed_success">
                  {formatEnumLabel("confirmed_success")} (avec preuve)
                </option>
              </select>
            </label>
            <label className="space-field">
              <span>Motif de réconciliation</span>
              <input
                className="control-input"
                value={reconcileReason}
                onChange={(e) => {
                  setReconcileReason(e.currentTarget.value);
                }}
              />
            </label>
          </div>

          <div className="space-actions space-mt-2">
            <Button
              className="control-button control-button-primary"
              isPending={submitting}
              isDisabled={
                readOnlySession ||
                submitting ||
                !selectedRecoveryItem ||
                !reconcileOutcome ||
                !reconcileReason.trim()
              }
              onPress={() => {
                if (!selectedRecoveryItem || !reconcileOutcome || !reconcileReason.trim()) {
                  return;
                }
                void cmd.submit("ReconcileAction", {
                  projectId: selectedRecoveryItem.projectId,
                  aggregateId: selectedRecoveryItem.actionId,
                  expectedRevision: selectedRecoveryItem.revision,
                  payload: {
                    action_id: selectedRecoveryItem.actionId,
                    outcome: reconcileOutcome,
                    reason: reconcileReason.trim(),
                  },
                });
              }}
            >
              Enregistrer le constat
            </Button>
            <Button
              className="control-button"
              isPending={submitting}
              isDisabled={!canReconcileProcess}
              onPress={() => {
                if (
                  !activeProject ||
                  !selectedProcess?.terminalId ||
                  !selectedRecoveryItem?.lastDispatchId
                ) {
                  return;
                }
                void cmd.submit("ReconcileProcess", {
                  projectId: activeProject,
                  aggregateId: selectedProcess.terminalId,
                  expectedRevision: selectedProcess.controlRevision,
                  payload: {
                    kind: "attest_terminal_release",
                    terminal_id: selectedProcess.terminalId,
                    process_run_uuid: selectedProcess.processRunUuid,
                    source_action_id: selectedRecoveryItem.actionId,
                    source_dispatch_id: selectedRecoveryItem.lastDispatchId,
                  },
                });
              }}
            >
              Réconcilier processus
            </Button>
          </div>

          <div className="space-form-grid">
            <label className="space-field">
              <span>Décision humaine</span>
              <select
                aria-label="Décision humaine"
                className="control-input mono"
                value={humanDisposition}
                onChange={(e) => {
                  setHumanDisposition(e.currentTarget.value as HumanDispositionChoice);
                }}
              >
                <option value="">Choisir une décision</option>
                <option value="abandon_effect">Abandonner l’effet incertain</option>
                <option value="accept_risk_retry">Autoriser une nouvelle action liée</option>
                <option value="external_effect_confirmed_by_evidence">
                  Confirmer par une preuve externe
                </option>
              </select>
            </label>
            <label className="space-field">
              <span>Motif décision humaine</span>
              <input
                className="control-input"
                value={humanOutcomeReason}
                onChange={(e) => {
                  setHumanOutcomeReason(e.currentTarget.value);
                }}
              />
            </label>
          </div>

          <div className="space-actions space-mt-2">
            <label className="space-checkbox">
              <input
                type="checkbox"
                checked={confirmResolveOutcome}
                onChange={(e) => {
                  setConfirmResolveOutcome(e.currentTarget.checked);
                }}
              />
              <span>Confirmer la décision. L’issue enregistrée reste inconnue.</span>
            </label>
            <Button
              className="control-button"
              isPending={submitting}
              isDisabled={!canResolveOutcome}
              onPress={() => {
                if (!selectedRecoveryItem || humanDisposition === "") {
                  return;
                }
                void cmd
                  .submit("ResolveActionOutcome", {
                    projectId: selectedRecoveryItem.projectId,
                    aggregateId: selectedRecoveryItem.actionId,
                    expectedRevision: selectedRecoveryItem.revision,
                    payload: {
                      action_id: selectedRecoveryItem.actionId,
                      disposition: humanDisposition,
                      reason: humanOutcomeReason.trim(),
                    },
                  })
                  .then((ok) => {
                    if (ok) {
                      setConfirmResolveOutcome(false);
                    }
                  });
              }}
            >
              Enregistrer la décision
            </Button>
          </div>
        </section>
      </details>

      <details
        className="panel-card space-panel local-disclosure terminal-support"
        onToggle={(event) => {
          if (event.currentTarget.open) setBackupsOpened(true);
        }}
      >
        <summary>Sauvegardes et restauration</summary>
        {backupsOpened ? (
          <BackupsPanel
            transport={transport}
            daemonReady={daemonReady}
            showHeading={false}
            onMutation={onMutation}
          />
        ) : null}
      </details>

      <ParityOperationDrawer
        spaceId="activity"
        transport={transport}
        projectId={activeProject}
        defaultAggregateId={selectedProcess?.terminalId ?? selectedRecoveryItem?.actionId ?? null}
      />
    </section>
  );
}

// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { TerminalPanel } from "../components/TerminalPanel";
import { M0_TERMINAL_INITIAL } from "../data/m0Fixtures";
import { buildSendTerminalInputCommand } from "../ipc/terminalInput";
import type { GuiQueryInput, TerminalProjection, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  formatEnumLabel,
  isValidUuid,
  readNumber,
  readOptionalString,
  readString,
  sanitizeDaemonErrorText,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

type ProcessRow = {
  readonly terminalId: string | null;
  readonly processRunUuid: string;
  readonly worktree: string;
  readonly leaseId: string | null;
  readonly fence: number;
  readonly controlRevision: number;
  readonly nextInputSeq: number;
  readonly state: string;
};

type LogPage = {
  readonly offset: number;
  readonly nextOffset: number | null;
  readonly lines: string[];
};

type RecoveryItemRow = {
  readonly actionId: string;
  readonly projectId: string | null;
  readonly state: string;
  readonly classification: string;
  readonly reconcileStrategy: string;
  readonly lastDispatchId: string | null;
  readonly reason: string;
  readonly revision: number;
};

type ReconcileOutcomeChoice =
  "confirmed_failure_no_effect" | "still_running" | "conflict" | "unknown" | "confirmed_success";

type HumanDispositionChoice =
  "" | "abandon_effect" | "accept_risk_retry" | "external_effect_confirmed_by_evidence";

type KnownBackupRow = {
  readonly backupId: string;
  readonly occurredAt: string;
};

type BackupManifestView = {
  readonly backupId: string;
  readonly state: string;
  readonly actionState: string;
  readonly lineageStatus: string;
  readonly manifestDigest: string | null;
  readonly blockedReason: string | null;
};

function decodeKnownBackups(value: unknown): KnownBackupRow[] {
  const rows = decodeRecordList(value, ["items", "events"]);
  const byId = new Map<string, KnownBackupRow>();
  for (const rec of rows) {
    const evType = readString(rec, "event_type", "");
    if (evType !== "BackupRequested" && evType !== "BackupValidated") {
      continue;
    }
    const payload = asOptionalRecord(rec.payload);
    const candidate =
      (payload ? readOptionalString(payload, "backup_id") : null) ??
      readOptionalString(rec, "aggregate_id");
    if (!candidate || !isValidUuid(candidate)) {
      continue;
    }
    if (!byId.has(candidate)) {
      byId.set(candidate, {
        backupId: candidate,
        occurredAt: readString(rec, "occurred_at", ""),
      });
    }
  }
  return Array.from(byId.values());
}

function decodeBackupManifest(value: unknown): BackupManifestView {
  const rec = asRecord(value);
  const backupId = readOptionalString(rec, "backup_id");
  if (!backupId) {
    throw new Error("Manifeste de sauvegarde illisible");
  }
  return {
    backupId,
    state: readString(rec, "state", "unknown"),
    actionState: readString(rec, "action_state", "unknown"),
    lineageStatus: readString(rec, "lineage_status", "unknown"),
    manifestDigest: readOptionalString(rec, "manifest_digest"),
    blockedReason: readOptionalString(rec, "blocked_reason"),
  };
}

function decodeProcesses(value: unknown): ProcessRow[] {
  return decodeRecordList(value, ["processes", "items"]).map((rec, idx) => {
    const terminalId = readOptionalString(rec, "terminal_id");
    const fence = readNumber(rec, "fence", readNumber(rec, "resource_fence", 1));
    return {
      terminalId: terminalId && isValidUuid(terminalId) ? terminalId : null,
      processRunUuid: readString(rec, "process_run_uuid", `proc-${String(idx)}`),
      worktree: readString(rec, "worktree", readString(rec, "cwd_canonical", "local")),
      leaseId: readOptionalString(rec, "lease_id"),
      fence,
      controlRevision: readNumber(rec, "control_revision", readNumber(rec, "revision", fence)),
      nextInputSeq: readNumber(rec, "next_input_seq", 1),
      state: readString(rec, "state", "running"),
    };
  });
}

function decodeTerminalLog(value: unknown): LogPage {
  const rec = asRecord(value);
  const logObj = asOptionalRecord(rec.log);
  let lines: string[] | null = null;

  if (typeof rec.text === "string") {
    lines = rec.text.length > 0 ? rec.text.split("\n") : [];
  } else if (Array.isArray(rec.lines)) {
    lines = rec.lines.map((line) => (typeof line === "string" ? line : JSON.stringify(line)));
  } else if (logObj && Array.isArray(logObj.segments)) {
    const decoder = new TextDecoder();
    const text = logObj.segments
      .map((seg) => {
        const s = asOptionalRecord(seg);
        if (!s || !Array.isArray(s.bytes)) {
          return "";
        }
        const bytes = new Uint8Array(
          s.bytes.filter((b): b is number => typeof b === "number" && Number.isInteger(b)),
        );
        return decoder.decode(bytes);
      })
      .join("");
    lines = text.length > 0 ? text.split("\n") : [];
  }

  if (lines === null) {
    throw new Error("Journal terminal illisible");
  }

  const nextOffset =
    typeof rec.next_offset === "number"
      ? rec.next_offset
      : logObj && typeof logObj.next_offset === "number"
        ? logObj.next_offset
        : typeof rec.durable_log_seq === "number"
          ? rec.durable_log_seq
          : logObj && typeof logObj.durable_watermark_seq === "number"
            ? logObj.durable_watermark_seq
            : null;

  return {
    offset: readNumber(rec, "offset", readNumber(rec, "after_offset", 0)),
    nextOffset,
    lines,
  };
}

function decodeRecovery(value: unknown): RecoveryItemRow[] {
  return decodeRecordList(value, ["items", "pending_unknown_actions"]).flatMap((rec) => {
    const actionId = readOptionalString(rec, "action_id");
    const state = readString(rec, "state", "");
    // `A04-015` / `A04-109` : ne lister dans la console de reprise que les actions
    // véritablement en `outcome_unknown`, jamais l'historique observé résolu.
    if (!actionId || state !== "outcome_unknown") {
      return [];
    }
    return [
      {
        actionId,
        projectId: readOptionalString(rec, "project_id"),
        state,
        classification: readString(rec, "classification", "unknown"),
        reconcileStrategy: readString(rec, "reconcile_strategy", "observe_then_decide"),
        lastDispatchId: readOptionalString(rec, "last_dispatch_id"),
        reason: readString(rec, "reason", "Issue externe incertaine"),
        revision: readNumber(rec, "revision", 1),
      },
    ];
  });
}

function sanitizeBackupCheckError(raw: string): string {
  // Éviter de révéler des chemins absolus du système de fichiers (`A04-111`).
  return sanitizeDaemonErrorText(raw).replace(
    /\/(?:[A-Za-z0-9_.-]+\/)+[A-Za-z0-9_.-]*/g,
    "[chemin interne]",
  );
}

type InvalidBackupRecord = {
  readonly checkedAt: string;
  readonly reason: string;
  readonly code: string | null;
};

export function TerminalsSpace({
  transport,
  terminal: providedTerminal,
  showActivityHeading = false,
  demoMode = false,
  daemonReady = true,
  onMutation,
}: {
  transport: TransportAdapter;
  terminal?: TerminalProjection | null;
  showActivityHeading?: boolean;
  demoMode?: boolean;
  daemonReady?: boolean;
  onMutation?: () => void;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [selectedProcessUuid, setSelectedProcessUuid] = useState<string | null>(null);
  const [selectedActionId, setSelectedActionId] = useState<string | null>(null);
  const [logOffset, setLogOffset] = useState(0);
  const [ptyInput, setPtyInput] = useState("");
  const [inputSeq, setInputSeq] = useState<number | null>(null);
  const [rows, setRows] = useState(24);
  const [cols, setCols] = useState(100);
  const [backupId, setBackupId] = useState<string | null>(null);
  const [sessionBackupIds, setSessionBackupIds] = useState<string[]>([]);
  const [manualBackupInput, setManualBackupInput] = useState("");
  const [restoreConfirmTarget, setRestoreConfirmTarget] = useState<string | null>(null);
  const [recoveryFilter, setRecoveryFilter] = useState("");
  const [invalidBackupsById, setInvalidBackupsById] = useState<
    Readonly<Record<string, InvalidBackupRecord>>
  >({});
  const [validatedBackupsById, setValidatedBackupsById] = useState<
    Readonly<Record<string, { readonly checkedAt: string; readonly ref: string | null }>>
  >({});
  const lastBackupTargetRef = useRef<string | null>(null);
  const ptyInputRef = useRef<HTMLInputElement | null>(null);
  const [reconcileOutcome, setReconcileOutcome] = useState<ReconcileOutcomeChoice>(
    "confirmed_failure_no_effect",
  );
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
  const backupEventsReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady
        ? { project_id: null, payload: { event_type: "BackupRequested", page_size: 20 } }
        : null,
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
  const knownBackupsRead = useIpcRead(
    transport,
    "SearchEvents",
    backupEventsReq,
    decodeKnownBackups,
    attempt,
  );

  const knownBackups = useMemo<KnownBackupRow[]>(() => {
    const discovered = knownBackupsRead.state === "ready" ? knownBackupsRead.data : [];
    const seen = new Set(discovered.map((b) => b.backupId));
    const extras: KnownBackupRow[] = sessionBackupIds
      .filter((id) => !seen.has(id))
      .map((id) => ({ backupId: id, occurredAt: "session" }));
    return [...extras, ...discovered];
  }, [knownBackupsRead, sessionBackupIds]);

  const effectiveBackupId = useMemo(() => {
    const manual = manualBackupInput.trim();
    if (isValidUuid(manual)) {
      return manual;
    }
    if (backupId && isValidUuid(backupId)) {
      return backupId;
    }
    return knownBackups[0]?.backupId ?? null;
  }, [backupId, knownBackups, manualBackupInput]);

  const backupManifestReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && effectiveBackupId && isValidUuid(effectiveBackupId)
        ? { project_id: null, payload: { backup_id: effectiveBackupId } }
        : null,
    [daemonReady, effectiveBackupId],
  );
  const backupManifestRead = useIpcRead(
    transport,
    "GetBackupManifest",
    backupManifestReq,
    decodeBackupManifest,
    attempt,
  );

  const processes = useMemo(
    () => (processesRead.state === "ready" ? processesRead.data : []),
    [processesRead],
  );
  const selectedProcess = useMemo(() => {
    if (selectedProcessUuid) {
      const match = processes.find((p) => p.processRunUuid === selectedProcessUuid);
      if (match) {
        return match;
      }
    }
    return processes[0] ?? null;
  }, [processes, selectedProcessUuid]);

  const logReq = useMemo<GuiQueryInput | null>(() => {
    if (!activeProject || !selectedProcess?.terminalId) {
      return null;
    }
    return {
      project_id: activeProject,
      payload: {
        terminal_id: selectedProcess.terminalId,
        after_offset: logOffset,
        max_bytes: 4096,
      },
    };
  }, [activeProject, logOffset, selectedProcess?.terminalId]);

  const logRead = useIpcRead(transport, "ReadTerminalLog", logReq, decodeTerminalLog, attempt);

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(
    transport,
    (op, receipt) => {
      if (op === "RequestBackup" && receipt.aggregate_id) {
        setBackupId(receipt.aggregate_id);
        setSessionBackupIds((prev) =>
          prev.includes(receipt.aggregate_id) ? prev : [receipt.aggregate_id, ...prev],
        );
        setRestoreConfirmTarget(null);
      } else if (op === "ValidateBackup") {
        const targetBackup = lastBackupTargetRef.current ?? effectiveBackupId;
        if (targetBackup) {
          setInvalidBackupsById((prev) => {
            if (!(targetBackup in prev)) {
              return prev;
            }
            return Object.fromEntries(Object.entries(prev).filter(([key]) => key !== targetBackup));
          });
          setValidatedBackupsById((prev) => ({
            ...prev,
            [targetBackup]: {
              checkedAt: new Date().toLocaleTimeString("fr-FR"),
              ref: receipt.result_ref ?? null,
            },
          }));
        }
      } else if (op === "RestoreBackup") {
        setRestoreConfirmTarget(null);
        onMutation?.();
      } else if (
        op === "ReconcileAction" ||
        op === "ResolveActionOutcome" ||
        op === "StopProcess"
      ) {
        onMutation?.();
      }
      refresh();
    },
    (op, details) => {
      if (op === "ValidateBackup" || op === "RestoreBackup") {
        const targetBackup = lastBackupTargetRef.current ?? effectiveBackupId;
        if (targetBackup) {
          setRestoreConfirmTarget(null);
          setInvalidBackupsById((prev) => ({
            ...prev,
            [targetBackup]: {
              checkedAt: new Date().toLocaleTimeString("fr-FR"),
              reason: sanitizeBackupCheckError(details.message),
              code: details.code,
            },
          }));
          setValidatedBackupsById((prev) => {
            if (!(targetBackup in prev)) {
              return prev;
            }
            return Object.fromEntries(Object.entries(prev).filter(([key]) => key !== targetBackup));
          });
        }
      }
      refresh();
    },
    (op, receipt) => {
      if (op === "ValidateBackup" || op === "RestoreBackup") {
        const targetBackup = lastBackupTargetRef.current ?? effectiveBackupId;
        if (targetBackup && (receipt.state === "rejected" || receipt.state === "blocked")) {
          setRestoreConfirmTarget(null);
          setInvalidBackupsById((prev) => ({
            ...prev,
            [targetBackup]: {
              checkedAt: new Date().toLocaleTimeString("fr-FR"),
              reason: `Contrôle refusé (${formatEnumLabel(receipt.state)})`,
              code: null,
            },
          }));
        }
      }
      refresh();
    },
  );

  const recoveryItems = useMemo(() => {
    const raw = recoveryRead.state === "ready" ? recoveryRead.data : [];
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

  const effectiveInputSeq = inputSeq ?? selectedProcess?.nextInputSeq ?? 1;
  const canControlTerminal = Boolean(
    activeProject && selectedProcess?.terminalId && isValidUuid(selectedProcess.processRunUuid),
  );
  const canUseLease = Boolean(canControlTerminal && selectedProcess?.leaseId);
  const canReconcileProcess = Boolean(
    canControlTerminal &&
    selectedRecoveryItem &&
    selectedRecoveryItem.lastDispatchId &&
    isValidUuid(selectedRecoveryItem.lastDispatchId),
  );
  const canResolveOutcome = Boolean(
    selectedRecoveryItem &&
    humanDisposition !== "" &&
    humanOutcomeReason.trim().length > 0 &&
    confirmResolveOutcome,
  );

  const isSelectedBackupInvalid = Boolean(
    (effectiveBackupId && invalidBackupsById[effectiveBackupId]) ||
    (backupManifestRead.state === "ready" &&
      (backupManifestRead.data.state === "invalid" ||
        backupManifestRead.data.blockedReason !== null ||
        backupManifestRead.data.actionState === "observed_failure")),
  );
  const selectedBackupInvalidReason =
    (effectiveBackupId ? invalidBackupsById[effectiveBackupId] : undefined) ??
    (backupManifestRead.state === "ready" && backupManifestRead.data.blockedReason
      ? {
          checkedAt: "manifeste",
          reason: sanitizeBackupCheckError(backupManifestRead.data.blockedReason),
          code: null,
        }
      : null);
  const selectedBackupValidated = effectiveBackupId
    ? (validatedBackupsById[effectiveBackupId] ?? null)
    : null;

  return (
    <section className="space-stack" aria-labelledby={headingId}>
      <section className="panel-card space-panel">
        <div className="panel-header">
          <div>
            {showActivityHeading ? <span className="badge">Activité et terminaux</span> : null}
            <h2 id={headingId} className="panel-title">
              Terminaux gérés, PTY paginé, Sauvegardes &amp; Réconciliation
            </h2>
            <p className="space-subtitle">
              Pool de processus sous bail/fence, lecture paginée, sauvegardes et réconciliation
              manuelle des actions en issue inconnue sans réémission automatique.
            </p>
          </div>
          <Button className="control-button" onPress={refresh}>
            Actualiser pool et reprise
          </Button>
        </div>

        <div className="space-grid">
          <section className="space-subcard" aria-label="Pool de terminaux et processus gérés">
            <h3>Pool de processus &amp; baux PTY</h3>
            {!activeProject ? (
              <p className="space-empty-note">Aucun projet actif dans le catalogue.</p>
            ) : (
              <QueryStateView
                reading={processesRead}
                emptyCheck={(items) => items.length === 0}
                emptyLabel="Aucun processus géré actif."
                onRetry={refresh}
              >
                {(items) => (
                  <ul className="space-list">
                    {items.map((proc) => (
                      <li
                        key={proc.processRunUuid}
                        className="space-list-row"
                        data-selected={selectedProcess?.processRunUuid === proc.processRunUuid}
                      >
                        <div>
                          <strong className="mono">{proc.processRunUuid}</strong>
                          <div className="mono space-muted">
                            terminal={proc.terminalId ?? "—"} · worktree={proc.worktree} · lease=
                            {proc.leaseId ?? "aucun"} · fence={String(proc.fence)}
                          </div>
                        </div>
                        <div className="header-meta">
                          <span className="badge badge-success">{formatEnumLabel(proc.state)}</span>
                          <Button
                            className="control-button"
                            aria-pressed={selectedProcess?.processRunUuid === proc.processRunUuid}
                            onPress={() => {
                              setSelectedProcessUuid(proc.processRunUuid);
                            }}
                          >
                            Cibler
                          </Button>
                        </div>
                      </li>
                    ))}
                  </ul>
                )}
              </QueryStateView>
            )}

            <div className="space-actions space-mt-2">
              <Button
                className="control-button control-button-primary"
                isDisabled={!canControlTerminal}
                onPress={() => {
                  if (!activeProject || !selectedProcess?.terminalId) {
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
                Acquérir / Transférer bail (AcquireTerminal)
              </Button>
              <Button
                className="control-button"
                isDisabled={!canUseLease}
                onPress={() => {
                  if (!activeProject || !selectedProcess?.terminalId || !selectedProcess.leaseId) {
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
              <Button
                className="control-button"
                isDisabled={!canUseLease}
                onPress={() => {
                  if (!activeProject || !selectedProcess?.terminalId || !selectedProcess.leaseId) {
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
                Libérer bail (ReleaseTerminal)
              </Button>
              <Button
                className="control-button"
                isDisabled={!canControlTerminal}
                onPress={() => {
                  if (!activeProject || !selectedProcess?.terminalId) {
                    return;
                  }
                  void cmd.submit("StopProcess", {
                    projectId: activeProject,
                    aggregateId: selectedProcess.terminalId,
                    expectedRevision: selectedProcess.controlRevision,
                    payload: {
                      terminal_id: selectedProcess.terminalId,
                      process_run_uuid: selectedProcess.processRunUuid,
                      reason: "Arrêt explicite depuis Activity",
                    },
                  });
                }}
              >
                Arrêter génération (StopProcess)
              </Button>
            </div>

            <div className="space-inline-form space-mt-2">
              <label className="space-field">
                <span>Lignes PTY</span>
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
                <span>Colonnes PTY</span>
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
            </div>
          </section>

          <section className="space-subcard" aria-label="Lecture paginée du journal PTY">
            <h3>Lecture paginée PTY (offset {String(logOffset)})</h3>
            {!activeProject || !selectedProcess?.terminalId ? (
              <p className="space-empty-note">
                Sélectionnez un terminal doté d&apos;un <code>terminal_id</code> pour lire le
                journal PTY.
              </p>
            ) : (
              <QueryStateView
                reading={logRead}
                emptyCheck={(page) => page.lines.length === 0}
                emptyLabel="Aucune ligne de log à cet offset."
                onRetry={refresh}
              >
                {(page) => (
                  <>
                    <pre className="mono space-code-preview">{page.lines.join("\n")}</pre>
                    <div className="space-actions space-mt-2">
                      <Button
                        className="control-button"
                        isDisabled={logOffset === 0}
                        onPress={() => {
                          setLogOffset((prev) => Math.max(0, prev - 4096));
                        }}
                      >
                        Segment PTY précédent
                      </Button>
                      <Button
                        className="control-button"
                        isDisabled={page.nextOffset === null}
                        onPress={() => {
                          if (page.nextOffset !== null) {
                            setLogOffset(page.nextOffset);
                          }
                        }}
                      >
                        Segment PTY suivant
                      </Button>
                    </div>
                  </>
                )}
              </QueryStateView>
            )}

            <form
              className="space-inline-form space-mt-2"
              onSubmit={(event) => {
                event.preventDefault();
                if (!selectedProcess) {
                  return;
                }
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
                      setPtyInput("");
                      setInputSeq(sentSeq + 1);
                    } else {
                      ptyInputRef.current?.focus();
                    }
                  });
              }}
            >
              <label className="space-field">
                <span>
                  Entrée contrôlée PTY (SendTerminalInput · seq={String(effectiveInputSeq)})
                </span>
                <input
                  ref={ptyInputRef}
                  className="control-input mono"
                  data-testid="terminals-pty-input"
                  value={ptyInput}
                  placeholder="Commande sous lease/fence…"
                  onChange={(e) => {
                    setPtyInput(e.currentTarget.value);
                  }}
                />
              </label>
              <Button
                type="submit"
                className="control-button control-button-primary"
                isDisabled={!canUseLease || !ptyInput.trim()}
              >
                Envoyer au terminal
              </Button>
            </form>
          </section>
        </div>

        <div className="space-grid space-mt-3">
          <section className="space-subcard" aria-label="Réconciliation des actions OutcomeUnknown">
            <div className="panel-header">
              <h3>Réconciliation des actions en issue inconnue ({String(recoveryItems.length)})</h3>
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
                          <strong className="mono">{item.actionId}</strong>
                          <div className="space-muted">
                            {formatEnumLabel(item.classification)} ·{" "}
                            {formatEnumLabel(item.reconcileStrategy)} · rév {String(item.revision)}
                            {item.lastDispatchId ? ` · dispatch=${item.lastDispatchId}` : ""}
                          </div>
                          <div className="space-muted">{item.reason}</div>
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
                <span>Issue constatée (ReconcileAction)</span>
                <select
                  className="control-input"
                  value={reconcileOutcome}
                  onChange={(e) => {
                    setReconcileOutcome(e.currentTarget.value as ReconcileOutcomeChoice);
                  }}
                >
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
                isDisabled={!selectedRecoveryItem || !reconcileReason.trim()}
                onPress={() => {
                  if (!selectedRecoveryItem || !reconcileReason.trim()) {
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
                Réconcilier action inconnue (ReconcileAction)
              </Button>
              <Button
                className="control-button"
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
                <span>Disposition humaine (ResolveActionOutcome)</span>
                <select
                  aria-label="Disposition humaine (ResolveActionOutcome)"
                  className="control-input mono"
                  value={humanDisposition}
                  onChange={(e) => {
                    setHumanDisposition(e.currentTarget.value as HumanDispositionChoice);
                  }}
                >
                  <option value="">— Choisir disposition humaine —</option>
                  <option value="abandon_effect">
                    abandon_effect (Abandonner l&apos;effet incertain)
                  </option>
                  <option value="accept_risk_retry">
                    accept_risk_retry (Autoriser nouvelle action liée)
                  </option>
                  <option value="external_effect_confirmed_by_evidence">
                    external_effect_confirmed_by_evidence (Confirmation hors bande)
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
                <span>
                  Confirmer la disposition humaine ResolveActionOutcome (l&apos;action reste{" "}
                  <code>outcome_unknown</code>)
                </span>
              </label>
              <Button
                className="control-button"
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
                Résoudre issue (ResolveActionOutcome)
              </Button>
            </div>
          </section>

          <section className="space-subcard" aria-label="Sauvegardes et restauration F018">
            <h3>Sauvegardes &amp; Restauration</h3>
            <p className="space-muted">
              La restauration passe le daemon en mode exclusif de reprise puis bascule sur une
              nouvelle lignée d&apos;autorité.
            </p>
            <div className="space-form-grid">
              <label className="space-field">
                <span>Sauvegardes connues</span>
                <select
                  className="control-input mono"
                  value={effectiveBackupId ?? ""}
                  onChange={(e) => {
                    const nextId = e.currentTarget.value;
                    setManualBackupInput("");
                    setBackupId(nextId || null);
                    setRestoreConfirmTarget(null);
                  }}
                >
                  <option value="">— Choisir une sauvegarde connue —</option>
                  {knownBackups.map((item) => {
                    const markedInvalid = Boolean(invalidBackupsById[item.backupId]);
                    return (
                      <option key={item.backupId} value={item.backupId}>
                        {markedInvalid ? "[Invalide] " : ""}
                        {item.backupId} ({item.occurredAt || "historique"})
                      </option>
                    );
                  })}
                </select>
              </label>
              <label className="space-field">
                <span>Ou saisir ID sauvegarde (UUID)</span>
                <input
                  className="control-input mono"
                  value={manualBackupInput}
                  placeholder="UUID de sauvegarde existante…"
                  onChange={(e) => {
                    setManualBackupInput(e.currentTarget.value);
                    setRestoreConfirmTarget(null);
                  }}
                />
              </label>
            </div>

            <div className="space-receipt-card space-mt-2" data-testid="selected-backup-summary">
              {effectiveBackupId ? (
                <>
                  <div className="header-meta">
                    <strong>Sauvegarde sélectionnée</strong>
                    <span className="mono">{effectiveBackupId}</span>
                    {isSelectedBackupInvalid ? (
                      <span className="badge badge-danger">Invalide</span>
                    ) : selectedBackupValidated ? (
                      <span className="badge badge-success">
                        Manifeste validé ({selectedBackupValidated.checkedAt})
                      </span>
                    ) : null}
                    {backupManifestRead.state === "ready" ? (
                      <>
                        <span
                          className={`badge ${
                            isSelectedBackupInvalid
                              ? "badge-danger"
                              : backupManifestRead.data.state === "validated"
                                ? "badge-success"
                                : "badge-attention"
                          }`}
                        >
                          {formatEnumLabel(backupManifestRead.data.state)}
                        </span>
                        <span className="badge">
                          lignée : {formatEnumLabel(backupManifestRead.data.lineageStatus)}
                        </span>
                      </>
                    ) : backupManifestRead.state === "error" ? (
                      <span className="badge badge-danger">Manifeste indisponible</span>
                    ) : (
                      <span className="badge">Lecture manifeste…</span>
                    )}
                  </div>
                  {selectedBackupInvalidReason ? (
                    <div className="space-error-box space-mt-1" role="alert">
                      <span>
                        Dernier contrôle ({selectedBackupInvalidReason.checkedAt}) :{" "}
                        {selectedBackupInvalidReason.reason} — restauration bloquée tant qu&apos;une
                        nouvelle validation ne confirme pas l&apos;intégrité.
                      </span>
                    </div>
                  ) : null}
                  {backupManifestRead.state === "ready" &&
                  backupManifestRead.data.manifestDigest ? (
                    <div className="mono space-muted space-mt-1">
                      digest={backupManifestRead.data.manifestDigest}
                    </div>
                  ) : null}
                  {backupManifestRead.state === "ready" && backupManifestRead.data.blockedReason ? (
                    <div className="badge badge-danger space-mt-1">
                      blocage : {sanitizeBackupCheckError(backupManifestRead.data.blockedReason)}
                    </div>
                  ) : null}
                </>
              ) : (
                <span className="space-muted">
                  Aucune sauvegarde sélectionnée — créez ou choisissez une sauvegarde existante.
                </span>
              )}
            </div>

            <div className="space-actions space-mt-2">
              <Button
                className="control-button"
                onPress={() => {
                  void cmd.submit("RequestBackup", {
                    projectId: null,
                    aggregateId: newUuid(),
                    expectedRevision: 0,
                    payload: {},
                  });
                }}
              >
                Créer sauvegarde (RequestBackup)
              </Button>
              <Button
                className="control-button"
                isDisabled={!effectiveBackupId}
                onPress={() => {
                  if (!effectiveBackupId) {
                    return;
                  }
                  lastBackupTargetRef.current = effectiveBackupId;
                  void cmd.submit("ValidateBackup", {
                    projectId: null,
                    aggregateId: effectiveBackupId,
                    expectedRevision: 0,
                    payload: { backup_id: effectiveBackupId },
                  });
                }}
              >
                Valider sauvegarde
              </Button>
              <Button
                className="control-button"
                isDisabled={!effectiveBackupId || isSelectedBackupInvalid}
                onPress={() => {
                  if (!effectiveBackupId || isSelectedBackupInvalid) {
                    return;
                  }
                  setRestoreConfirmTarget(effectiveBackupId);
                }}
              >
                Restaurer sauvegarde
              </Button>
            </div>

            {restoreConfirmTarget ? (
              <div
                className="space-warning-box space-mt-2"
                role="region"
                aria-label="Confirmation de restauration de sauvegarde"
                data-testid="restore-backup-confirmation"
              >
                <div>
                  <strong>Confirmation requise — restauration {restoreConfirmTarget}</strong>
                  <p className="space-muted" style={{ margin: "4px 0 0 0" }}>
                    État :{" "}
                    {backupManifestRead.state === "ready"
                      ? `${formatEnumLabel(backupManifestRead.data.state)} (${backupManifestRead.data.manifestDigest ?? "sans digest"})`
                      : "validation recommandée avant restauration"}{" "}
                    · Impact : passage exclusif en mode reprise en lecture seule puis bascule
                    manuelle requise vers la lignée restaurée.
                  </p>
                </div>
                <div className="header-meta">
                  <Button
                    className="control-button"
                    onPress={() => {
                      setRestoreConfirmTarget(null);
                    }}
                  >
                    Annuler
                  </Button>
                  <Button
                    className="control-button control-button-primary"
                    onPress={() => {
                      lastBackupTargetRef.current = restoreConfirmTarget;
                      const expectedDigest =
                        backupManifestRead.state === "ready"
                          ? backupManifestRead.data.manifestDigest
                          : null;
                      void cmd.submit("RestoreBackup", {
                        projectId: null,
                        aggregateId: restoreConfirmTarget,
                        expectedRevision: 0,
                        payload: {
                          backup_id: restoreConfirmTarget,
                          confirm_exclusive_recovery: true,
                          ...(expectedDigest ? { expected_manifest_digest: expectedDigest } : {}),
                        },
                      });
                    }}
                  >
                    Confirmer la restauration
                  </Button>
                </div>
              </div>
            ) : null}
          </section>
        </div>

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

        <ParityOperationDrawer
          spaceId="activity"
          transport={transport}
          projectId={activeProject}
          defaultAggregateId={selectedProcess?.terminalId ?? selectedRecoveryItem?.actionId ?? null}
        />
      </section>

      <TerminalPanel
        terminal={
          providedTerminal !== undefined
            ? providedTerminal
            : demoMode
              ? M0_TERMINAL_INITIAL
              : selectedProcess
                ? {
                    processRunUuid: selectedProcess.processRunUuid,
                    terminalId: selectedProcess.terminalId,
                    projectId: activeProject,
                    worktree: selectedProcess.worktree,
                    leaseId: selectedProcess.leaseId,
                    fence: selectedProcess.fence,
                    controlRevision: selectedProcess.controlRevision,
                    nextInputSeq: effectiveInputSeq,
                    attached: selectedProcess.leaseId !== null,
                    initialLines:
                      logRead.state === "ready" && logRead.data.lines.length > 0
                        ? logRead.data.lines
                        : [
                            `[unleash-pty] process_run_uuid=${selectedProcess.processRunUuid} state=${selectedProcess.state} lease=${selectedProcess.leaseId ?? "aucun"}`,
                          ],
                  }
                : null
        }
        transport={transport}
        showInput={false}
        onInputSent={refresh}
      />
    </section>
  );
}

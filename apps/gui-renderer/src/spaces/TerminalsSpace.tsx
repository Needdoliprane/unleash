// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { TerminalPanel } from "../components/TerminalPanel";
import { M0_TERMINAL_INITIAL } from "../data/m0Fixtures";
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
  isValidUuid,
  readNumber,
  readOptionalString,
  readString,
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
    if (!actionId) {
      return [];
    }
    return [
      {
        actionId,
        projectId: readOptionalString(rec, "project_id"),
        state: readString(rec, "state", "outcome_unknown"),
        classification: readString(rec, "classification", "unknown"),
        reconcileStrategy: readString(rec, "reconcile_strategy", "observe_then_decide"),
        lastDispatchId: readOptionalString(rec, "last_dispatch_id"),
        reason: readString(rec, "reason", "Issue externe incertaine"),
        revision: readNumber(rec, "revision", 1),
      },
    ];
  });
}

export function TerminalsSpace({
  transport,
  terminal: providedTerminal,
  showActivityHeading = false,
  demoMode = false,
  daemonReady = true,
}: {
  transport: TransportAdapter;
  terminal?: TerminalProjection | null;
  showActivityHeading?: boolean;
  demoMode?: boolean;
  daemonReady?: boolean;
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
  const cmd = useSpaceCommand(transport, (op, receipt) => {
    if (op === "RequestBackup" && receipt.aggregate_id) {
      setBackupId(receipt.aggregate_id);
    }
    refresh();
  });

  const recoveryItems = useMemo(
    () => (recoveryRead.state === "ready" ? recoveryRead.data : []),
    [recoveryRead],
  );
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

  return (
    <section className="space-stack" aria-labelledby={headingId}>
      <section className="panel-card space-panel">
        <div className="panel-header">
          <div>
            {showActivityHeading ? <span className="badge">Espace activity</span> : null}
            <h2 id={headingId} className="panel-title">
              Terminaux gérés, PTY paginé, Sauvegardes &amp; Réconciliation
            </h2>
            <p className="space-subtitle">
              Pool de processus F011 sous bail/fence, lecture paginée, sauvegardes F018 et
              réconciliation manuelle des actions <code>OutcomeUnknown</code> sans retry
              automatique.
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
                          <span className="badge badge-success">{proc.state}</span>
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
                if (
                  !activeProject ||
                  !selectedProcess?.terminalId ||
                  !selectedProcess.leaseId ||
                  !ptyInput.trim()
                ) {
                  return;
                }
                const payloadBytes = Array.from(new TextEncoder().encode(`${ptyInput.trim()}\n`));
                const sentSeq = effectiveInputSeq;
                void cmd
                  .submit("SendTerminalInput", {
                    projectId: activeProject,
                    aggregateId: selectedProcess.terminalId,
                    expectedRevision: selectedProcess.controlRevision,
                    payload: {
                      terminal_id: selectedProcess.terminalId,
                      process_run_uuid: selectedProcess.processRunUuid,
                      lease_id: selectedProcess.leaseId,
                      fence: selectedProcess.fence,
                      input_seq: sentSeq,
                      payload_bytes: payloadBytes,
                    },
                  })
                  .then((ok) => {
                    if (ok) {
                      setPtyInput("");
                      setInputSeq(sentSeq + 1);
                    }
                  });
              }}
            >
              <label className="space-field">
                <span>
                  Entrée contrôlée PTY (SendTerminalInput · seq={String(effectiveInputSeq)})
                </span>
                <input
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
                Transmettre au PTY
              </Button>
            </form>
          </section>
        </div>

        <div className="space-grid space-mt-3">
          <section className="space-subcard" aria-label="Réconciliation des actions OutcomeUnknown">
            <h3>Réconciliation des actions OutcomeUnknown (zéro retry auto)</h3>
            <QueryStateView
              reading={recoveryRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucune action en issue inconnue en attente de réconciliation."
              onRetry={refresh}
            >
              {(items) => (
                <ul className="space-list">
                  {items.map((item) => (
                    <li
                      key={item.actionId}
                      className="space-list-row"
                      data-selected={selectedRecoveryItem?.actionId === item.actionId}
                    >
                      <div>
                        <strong className="mono">{item.actionId}</strong>
                        <div className="mono space-muted">
                          {item.classification} · {item.reconcileStrategy} · rev=
                          {String(item.revision)}
                          {item.lastDispatchId ? ` · dispatch=${item.lastDispatchId}` : ""}
                        </div>
                        <div className="space-muted">{item.reason}</div>
                      </div>
                      <div className="header-meta">
                        <span className="badge badge-unknown">{item.state}</span>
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
              )}
            </QueryStateView>

            <div className="space-form-grid">
              <label className="space-field">
                <span>Issue constatée (ReconcileAction)</span>
                <select
                  className="control-input mono"
                  value={reconcileOutcome}
                  onChange={(e) => {
                    setReconcileOutcome(e.currentTarget.value as ReconcileOutcomeChoice);
                  }}
                >
                  <option value="confirmed_failure_no_effect">confirmed_failure_no_effect</option>
                  <option value="still_running">still_running</option>
                  <option value="conflict">conflict</option>
                  <option value="unknown">unknown</option>
                  <option value="confirmed_success">confirmed_success (avec preuve)</option>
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
            <div className="space-actions">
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
                isDisabled={!backupId}
                onPress={() => {
                  if (!backupId) {
                    return;
                  }
                  void cmd.submit("ValidateBackup", {
                    projectId: null,
                    aggregateId: backupId,
                    expectedRevision: 1,
                    payload: {},
                  });
                }}
              >
                Valider sauvegarde
              </Button>
              <Button
                className="control-button"
                isDisabled={!backupId}
                onPress={() => {
                  if (!backupId) {
                    return;
                  }
                  void cmd.submit("RestoreBackup", {
                    projectId: null,
                    aggregateId: backupId,
                    expectedRevision: 1,
                    payload: { confirm_exclusive_recovery: true },
                  });
                }}
              >
                Restaurer sauvegarde
              </Button>
            </div>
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
      />
    </section>
  );
}

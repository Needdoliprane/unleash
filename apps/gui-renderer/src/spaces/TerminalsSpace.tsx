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
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  asRecord,
  decodeRecordList,
  readNumber,
  readString,
  useSpaceCommand,
} from "./shared";

type ProcessRow = {
  readonly processRunUuid: string;
  readonly worktree: string;
  readonly leaseId: string | null;
  readonly fence: number;
  readonly state: string;
};

type LogPage = {
  readonly offset: number;
  readonly nextOffset: number | null;
  readonly lines: string[];
};

type UnknownActionRow = {
  readonly actionId: string;
  readonly commandId: string;
  readonly kind: string;
  readonly state: string;
};

function decodeProcesses(value: unknown): ProcessRow[] {
  return decodeRecordList(value, ["processes", "items"]).map((rec, idx) => ({
    processRunUuid: readString(rec, "process_run_uuid", `proc-${String(idx)}`),
    worktree: readString(rec, "worktree", "local"),
    leaseId: typeof rec.lease_id === "string" ? rec.lease_id : null,
    fence: readNumber(rec, "fence", 1),
    state: readString(rec, "state", "running"),
  }));
}

function decodeTerminalLog(value: unknown): LogPage {
  const rec = asRecord(value);
  const rawLines = Array.isArray(rec.lines) ? rec.lines : [];
  if (!Array.isArray(rec.lines) && typeof rec.content !== "string") {
    throw new Error("Journal terminal illisible");
  }
  const lines =
    rawLines.length > 0
      ? rawLines.map((l) => (typeof l === "string" ? l : JSON.stringify(l)))
      : typeof rec.content === "string"
        ? rec.content.split("\n")
        : [];
  return {
    offset: readNumber(rec, "offset", 0),
    nextOffset: typeof rec.next_offset === "number" ? rec.next_offset : null,
    lines,
  };
}

function decodeRecovery(value: unknown): UnknownActionRow[] {
  return decodeRecordList(value, ["pending_unknown_actions", "unknown_actions", "items"]).map(
    (rec, idx) => ({
      actionId: readString(rec, "action_id", `act-${String(idx)}`),
      commandId: readString(rec, "command_id", DEFAULT_AGGREGATE_UUID),
      kind: readString(rec, "kind", "external_effect"),
      state: readString(rec, "state", "outcome_unknown"),
    }),
  );
}

export function TerminalsSpace({
  transport,
  terminal = M0_TERMINAL_INITIAL,
  showActivityHeading = false,
}: {
  transport: TransportAdapter;
  terminal?: TerminalProjection;
  showActivityHeading?: boolean;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [logOffset, setLogOffset] = useState(0);
  const [ptyInput, setPtyInput] = useState("");
  const [rows, setRows] = useState(24);
  const [cols, setCols] = useState(100);
  const [backupId] = useState(() => newUuid());

  const processReq = useMemo<GuiQueryInput>(
    () => ({ project_id: DEFAULT_PROJECT_UUID, payload: {} }),
    [],
  );
  const logReq = useMemo<GuiQueryInput>(
    () => ({
      project_id: DEFAULT_PROJECT_UUID,
      payload: { process_run_uuid: terminal.processRunUuid, offset: logOffset, limit_bytes: 4096 },
    }),
    [logOffset, terminal.processRunUuid],
  );
  const recoveryReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);

  const processesRead = useIpcRead(
    transport,
    "ListProcesses",
    processReq,
    decodeProcesses,
    attempt,
  );
  const logRead = useIpcRead(transport, "ReadTerminalLog", logReq, decodeTerminalLog, attempt);
  const recoveryRead = useIpcRead(
    transport,
    "InspectRecovery",
    recoveryReq,
    decodeRecovery,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

  const activeProcess =
    processesRead.state === "ready" && processesRead.data[0]
      ? processesRead.data[0]
      : {
          processRunUuid: terminal.processRunUuid,
          worktree: terminal.worktree,
          leaseId: terminal.leaseId,
          fence: terminal.fence,
          state: "running",
        };
  const firstUnknown =
    recoveryRead.state === "ready" && recoveryRead.data[0] ? recoveryRead.data[0] : null;

  return (
    <div className="space-stack" aria-labelledby={headingId}>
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
            <QueryStateView
              reading={processesRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucun processus géré actif."
              onRetry={refresh}
            >
              {(processes) => (
                <ul className="space-list">
                  {processes.map((proc) => (
                    <li key={proc.processRunUuid} className="space-list-row">
                      <div>
                        <strong className="mono">{proc.processRunUuid}</strong>
                        <div className="mono space-muted">
                          worktree={proc.worktree} · lease={proc.leaseId ?? "aucun"} · fence=
                          {String(proc.fence)}
                        </div>
                      </div>
                      <span className="badge badge-success">{proc.state}</span>
                    </li>
                  ))}
                </ul>
              )}
            </QueryStateView>

            <div className="space-actions" style={{ marginTop: "8px" }}>
              <Button
                className="control-button control-button-primary"
                onPress={() => {
                  void cmd.submit("AcquireTerminal", {
                    projectId: DEFAULT_PROJECT_UUID,
                    aggregateId: DEFAULT_AGGREGATE_UUID,
                    expectedRevision: activeProcess.fence,
                    payload: { process_run_uuid: activeProcess.processRunUuid },
                  });
                }}
              >
                Acquérir / Transférer bail (AcquireTerminal)
              </Button>
              <Button
                className="control-button"
                onPress={() => {
                  void cmd.submit("ResizeTerminal", {
                    projectId: DEFAULT_PROJECT_UUID,
                    aggregateId: DEFAULT_AGGREGATE_UUID,
                    expectedRevision: activeProcess.fence,
                    payload: {
                      process_run_uuid: activeProcess.processRunUuid,
                      lease_id: activeProcess.leaseId,
                      fence: activeProcess.fence,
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
                onPress={() => {
                  void cmd.submit("ReleaseTerminal", {
                    projectId: DEFAULT_PROJECT_UUID,
                    aggregateId: DEFAULT_AGGREGATE_UUID,
                    expectedRevision: activeProcess.fence,
                    payload: {
                      process_run_uuid: activeProcess.processRunUuid,
                      lease_id: activeProcess.leaseId,
                      fence: activeProcess.fence,
                    },
                  });
                }}
              >
                Libérer bail (ReleaseTerminal)
              </Button>
              <Button
                className="control-button"
                onPress={() => {
                  void cmd.submit("StopProcess", {
                    projectId: DEFAULT_PROJECT_UUID,
                    aggregateId: DEFAULT_AGGREGATE_UUID,
                    expectedRevision: activeProcess.fence,
                    payload: { process_run_uuid: activeProcess.processRunUuid },
                  });
                }}
              >
                Arrêter génération (StopProcess)
              </Button>
            </div>

            <div className="space-inline-form" style={{ marginTop: "8px" }}>
              <label className="space-field">
                <span>Lignes PTY</span>
                <input
                  type="number"
                  min={8}
                  max={120}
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
                  min={40}
                  max={240}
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
            <QueryStateView
              reading={logRead}
              emptyCheck={(page) => page.lines.length === 0}
              emptyLabel="Aucune ligne de log à cet offset."
              onRetry={refresh}
            >
              {(page) => (
                <>
                  <pre className="mono space-code-preview">{page.lines.join("\n")}</pre>
                  <div className="space-actions" style={{ marginTop: "8px" }}>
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

            <form
              className="space-inline-form"
              style={{ marginTop: "8px" }}
              onSubmit={(event) => {
                event.preventDefault();
                if (!ptyInput.trim()) {
                  return;
                }
                void cmd.submit("SendTerminalInput", {
                  projectId: DEFAULT_PROJECT_UUID,
                  aggregateId: DEFAULT_AGGREGATE_UUID,
                  expectedRevision: activeProcess.fence,
                  payload: {
                    process_run_uuid: activeProcess.processRunUuid,
                    lease_id: activeProcess.leaseId,
                    fence: activeProcess.fence,
                    input: `${ptyInput.trim()}\n`,
                  },
                });
                setPtyInput("");
              }}
            >
              <label className="space-field">
                <span>Entrée contrôlée PTY (SendTerminalInput)</span>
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
              <Button type="submit" className="control-button control-button-primary">
                Transmettre au PTY
              </Button>
            </form>
          </section>
        </div>

        <div className="space-grid" style={{ marginTop: "12px" }}>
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
                    <li key={item.actionId} className="space-list-row">
                      <div>
                        <strong className="mono">{item.kind}</strong>
                        <div className="mono space-muted">cmd={item.commandId}</div>
                      </div>
                      <span className="badge badge-unknown">{item.state}</span>
                    </li>
                  ))}
                </ul>
              )}
            </QueryStateView>

            <div className="space-actions" style={{ marginTop: "8px" }}>
              <Button
                className="control-button control-button-primary"
                onPress={() => {
                  void cmd.submit("ReconcileAction", {
                    projectId: null,
                    aggregateId: firstUnknown?.actionId ?? DEFAULT_AGGREGATE_UUID,
                    expectedRevision: 1,
                    payload: {
                      command_id: firstUnknown?.commandId ?? DEFAULT_AGGREGATE_UUID,
                      reason: "Réconciliation explicite après inspection",
                    },
                  });
                }}
              >
                Réconcilier action inconnue (ReconcileAction)
              </Button>
              <Button
                className="control-button"
                onPress={() => {
                  void cmd.submit("ReconcileProcess", {
                    projectId: DEFAULT_PROJECT_UUID,
                    aggregateId: DEFAULT_AGGREGATE_UUID,
                    expectedRevision: activeProcess.fence,
                    payload: { process_run_uuid: activeProcess.processRunUuid },
                  });
                }}
              >
                Réconcilier processus
              </Button>
              <Button
                className="control-button"
                onPress={() => {
                  void cmd.submit("ResolveActionOutcome", {
                    projectId: null,
                    aggregateId: firstUnknown?.actionId ?? DEFAULT_AGGREGATE_UUID,
                    expectedRevision: 1,
                    payload: { decision: "observed_uncertain", reason: "Décision humaine" },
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
                    aggregateId: backupId,
                    expectedRevision: 0,
                    payload: {},
                  });
                }}
              >
                Créer sauvegarde (RequestBackup)
              </Button>
              <Button
                className="control-button"
                onPress={() => {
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
                onPress={() => {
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
          projectId={DEFAULT_PROJECT_UUID}
        />
      </section>

      <TerminalPanel terminal={terminal} transport={transport} />
    </div>
  );
}

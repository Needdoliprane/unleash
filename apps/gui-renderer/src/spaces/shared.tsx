// SPDX-License-Identifier: Apache-2.0

import { useCallback, useRef, useState, type ReactNode } from "react";
import { Button } from "react-aria-components";
import type {
  CommandReceipt,
  GuiCommandInput,
  GuiQueryInput,
  OperationName,
  SpaceId,
  TransportAdapter,
} from "../ipc/types";
import type { Reading } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { getParityGroupsForSpace, type MappedOperation } from "./registry";

export const DEFAULT_PROJECT_UUID = "00000000-0000-4000-8000-000000000100";
export const DEFAULT_AGGREGATE_UUID = "00000000-0000-4000-8000-000000000200";

export function asRecord(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("Projection IPC illisible (objet attendu)");
  }
  return value as Record<string, unknown>;
}

export function asOptionalRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  return value as Record<string, unknown>;
}

export function readString(record: Record<string, unknown>, key: string, fallback = ""): string {
  const value = record[key];
  return typeof value === "string" ? value : fallback;
}

export function readNumber(record: Record<string, unknown>, key: string, fallback = 0): number {
  const value = record[key];
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

export function decodeRecordList(
  value: unknown,
  candidateKeys: readonly string[] = ["items"],
): Record<string, unknown>[] {
  if (Array.isArray(value)) {
    return value.map((entry) => asRecord(entry));
  }
  const obj = asRecord(value);
  for (const key of candidateKeys) {
    const nested = obj[key];
    if (Array.isArray(nested)) {
      return nested.map((entry) => asRecord(entry));
    }
  }
  throw new Error("Liste IPC illisible");
}

export type SpaceCommandState =
  | { kind: "idle" }
  | { kind: "submitting"; operation: OperationName; commandId: string }
  | {
      kind: "receipt";
      operation: OperationName;
      receipt: CommandReceipt;
      command: GuiCommandInput;
    }
  | {
      kind: "outcome_unknown";
      operation: OperationName;
      command: GuiCommandInput;
      reason: string;
      inspectedReceipt: unknown;
    }
  | {
      kind: "retryable";
      operation: OperationName;
      command: GuiCommandInput;
      message: string;
    }
  | {
      kind: "stale_lineage";
      operation: OperationName;
      command: GuiCommandInput;
      message: string;
    }
  | {
      kind: "refused";
      operation: OperationName;
      command: GuiCommandInput;
      code: string;
      reasonCode: string | null;
      message: string;
    };

function extractErrorDetails(error: unknown): {
  code: string | null;
  reasonCode: string | null;
  retryClass: string | null;
  message: string;
} {
  if (error instanceof Error) {
    const extra = error as unknown as Record<string, unknown>;
    return {
      code: typeof extra.code === "string" ? extra.code : null,
      reasonCode: typeof extra.reason_code === "string" ? extra.reason_code : null,
      retryClass: typeof extra.retry_class === "string" ? extra.retry_class : null,
      message: error.message,
    };
  }
  const obj = asOptionalRecord(error);
  if (obj) {
    return {
      code: typeof obj.code === "string" ? obj.code : null,
      reasonCode: typeof obj.reason_code === "string" ? obj.reason_code : null,
      retryClass: typeof obj.retry_class === "string" ? obj.retry_class : null,
      message: typeof obj.message === "string" ? obj.message : "Erreur IPC",
    };
  }
  return {
    code: null,
    reasonCode: null,
    retryClass: null,
    message: typeof error === "string" ? error : "Erreur IPC inconnue",
  };
}

export function useSpaceCommand(transport: TransportAdapter, onAfterReceipt?: () => void) {
  const [state, setState] = useState<SpaceCommandState>({ kind: "idle" });
  const inFlight = useRef(false);

  const sendEnvelope = useCallback(
    async (operation: OperationName, command: GuiCommandInput): Promise<void> => {
      if (inFlight.current) {
        return;
      }
      inFlight.current = true;
      setState({ kind: "submitting", operation, commandId: command.command_id });
      try {
        const receipt = await transport.submitCommand(operation, command);
        setState({ kind: "receipt", operation, receipt, command });
        onAfterReceipt?.();
      } catch (error) {
        const details = extractErrorDetails(error);
        if (details.code === "StaleFence" || details.reasonCode === "STALE_AUTHORITY_GENERATION") {
          setState({
            kind: "stale_lineage",
            operation,
            command,
            message: details.message,
          });
        } else if (
          details.code === "OutcomeUnknown" ||
          details.retryClass === "after_reconciliation" ||
          details.code === null
        ) {
          setState({
            kind: "outcome_unknown",
            operation,
            command,
            reason: details.message,
            inspectedReceipt: null,
          });
        } else if (details.retryClass === "after_backoff") {
          setState({
            kind: "retryable",
            operation,
            command,
            message: details.message,
          });
        } else {
          setState({
            kind: "refused",
            operation,
            command,
            code: details.code,
            reasonCode: details.reasonCode,
            message: details.message,
          });
        }
      } finally {
        inFlight.current = false;
      }
    },
    [onAfterReceipt, transport],
  );

  const submit = useCallback(
    async (
      operation: OperationName,
      options: {
        projectId?: string | null;
        aggregateId?: string;
        expectedRevision?: number;
        payload?: Record<string, unknown>;
      } = {},
    ): Promise<void> => {
      const command: GuiCommandInput = {
        project_id: options.projectId ?? null,
        aggregate_id: options.aggregateId ?? newUuid(),
        expected_revision: options.expectedRevision ?? 0,
        command_id: newUuid(),
        payload: options.payload ?? {},
      };
      await sendEnvelope(operation, command);
    },
    [sendEnvelope],
  );

  const retryPreserved = useCallback(async (): Promise<void> => {
    if (state.kind !== "retryable") {
      return;
    }
    await sendEnvelope(state.operation, state.command);
  }, [sendEnvelope, state]);

  const inspectReceipt = useCallback(async (): Promise<void> => {
    if (state.kind !== "outcome_unknown") {
      return;
    }
    try {
      const response = await transport.executeQuery("GetCommandReceipt", {
        project_id: state.command.project_id,
        payload: { command_id: state.command.command_id },
      });
      setState((prev) =>
        prev.kind === "outcome_unknown" ? { ...prev, inspectedReceipt: response.result } : prev,
      );
    } catch (error) {
      const details = extractErrorDetails(error);
      setState((prev) =>
        prev.kind === "outcome_unknown"
          ? { ...prev, inspectedReceipt: { error: details.message } }
          : prev,
      );
    }
  }, [state, transport]);

  return { state, submit, retryPreserved, inspectReceipt };
}

function receiptBadgeClass(receiptState: CommandReceipt["state"]): string {
  switch (receiptState) {
    case "completed":
      return "badge badge-success";
    case "accepted":
      return "badge";
    case "blocked":
      return "badge badge-attention";
    case "rejected":
      return "badge badge-danger";
  }
}

export function CommandFeedbackBox({
  state,
  testId,
  onRetryPreserved,
  onInspectReceipt,
}: {
  state: SpaceCommandState;
  testId: string;
  onRetryPreserved?: () => void;
  onInspectReceipt?: () => void;
}) {
  return (
    <div className="space-feedback" data-testid={testId} aria-live="polite">
      {state.kind === "submitting" ? (
        <p className="badge" role="status">
          Soumission {state.operation} (command_id={state.commandId})…
        </p>
      ) : null}
      {state.kind === "receipt" ? (
        <div className="space-receipt-card" role="status">
          <div className="header-meta">
            <span className={receiptBadgeClass(state.receipt.state)}>
              {state.operation} · {state.receipt.state}
            </span>
            <span className="mono">receipt={state.receipt.receipt_id}</span>
            <span className="mono">cmd={state.receipt.command_id}</span>
            <span className="mono">rev={String(state.receipt.new_revision)}</span>
            {state.receipt.result_ref ? (
              <span className="mono">ref={state.receipt.result_ref}</span>
            ) : null}
          </div>
        </div>
      ) : null}
      {state.kind === "outcome_unknown" ? (
        <div className="space-receipt-card" role="alert">
          <div className="header-meta">
            <span className="badge badge-unknown">OutcomeUnknown</span>
            <span className="badge badge-danger">aucune réémission automatique</span>
            <span className="mono">cmd={state.command.command_id}</span>
            <span className="mono">expected_rev={String(state.command.expected_revision)}</span>
          </div>
          <p style={{ margin: "6px 0 0 0" }}>
            {state.operation} : {state.reason}. Inspectez le reçu ou réconciliez explicitement.
          </p>
          {onInspectReceipt ? (
            <Button className="control-button" onPress={onInspectReceipt}>
              Inspecter le reçu (GetCommandReceipt)
            </Button>
          ) : null}
          {state.inspectedReceipt !== null ? (
            <pre className="mono space-code-preview">
              {JSON.stringify(state.inspectedReceipt, null, 2)}
            </pre>
          ) : null}
        </div>
      ) : null}
      {state.kind === "stale_lineage" ? (
        <p className="badge badge-danger" role="alert">
          Lignée antérieure (StaleFence) sur {state.operation} : {state.message}
        </p>
      ) : null}
      {state.kind === "retryable" ? (
        <div className="header-meta" role="alert">
          <span className="badge badge-attention">
            {state.operation} temporairement indisponible : {state.message}
          </span>
          {onRetryPreserved ? (
            <Button className="control-button" onPress={onRetryPreserved}>
              Reprendre avec le même command_id
            </Button>
          ) : null}
        </div>
      ) : null}
      {state.kind === "refused" ? (
        <p className="badge badge-danger" role="alert">
          Refus {state.code}
          {state.reasonCode ? `/${state.reasonCode}` : ""} sur {state.operation} : {state.message}
        </p>
      ) : null}
    </div>
  );
}

export function QueryStateView<T>({
  reading,
  emptyCheck,
  emptyLabel,
  loadingLabel = "Chargement des données IPC…",
  errorLabel = "Lecture IPC indisponible ou daemon déconnecté.",
  onRetry,
  children,
}: {
  reading: Reading<T>;
  emptyCheck: (data: T) => boolean;
  emptyLabel: string;
  loadingLabel?: string;
  errorLabel?: string;
  onRetry?: () => void;
  children: (data: T) => ReactNode;
}) {
  if (reading.state === "loading") {
    return (
      <p role="status" className="badge">
        {loadingLabel}
      </p>
    );
  }
  if (reading.state === "error") {
    return (
      <div className="space-error-box" role="alert">
        <span>
          {errorLabel}
          {reading.code ? ` (${reading.code})` : ""}
        </span>
        {onRetry ? (
          <Button className="control-button" onPress={onRetry}>
            Réessayer la lecture
          </Button>
        ) : null}
      </div>
    );
  }
  if (emptyCheck(reading.data)) {
    return <p className="space-empty-note">{emptyLabel}</p>;
  }
  return <>{children(reading.data)}</>;
}

export function SpaceSubNav({
  label,
  items,
  activeId,
  onChange,
}: {
  label: string;
  items: ReadonlyArray<{ id: string; label: string }>;
  activeId: string;
  onChange: (id: string) => void;
}) {
  return (
    <nav className="space-subnav" aria-label={label}>
      {items.map((item) => (
        <button
          key={item.id}
          type="button"
          className="control-button"
          aria-pressed={item.id === activeId}
          data-selected={item.id === activeId}
          onClick={() => {
            onChange(item.id);
          }}
        >
          {item.label}
        </button>
      ))}
    </nav>
  );
}

export function ParityOperationDrawer({
  spaceId,
  transport,
  projectId = null,
}: {
  spaceId: SpaceId;
  transport: TransportAdapter;
  projectId?: string | null;
}) {
  const groups = getParityGroupsForSpace(spaceId);
  const [lastResult, setLastResult] = useState<string | null>(null);
  const cmd = useSpaceCommand(transport);

  const runOperation = async (mapped: MappedOperation): Promise<void> => {
    if (mapped.kind === "command") {
      await cmd.submit(mapped.operation, {
        projectId,
        aggregateId: DEFAULT_AGGREGATE_UUID,
        expectedRevision: 0,
        payload: {},
      });
      setLastResult(`${mapped.operation} (${mapped.tauriCommand}) soumis via submitCommand.`);
      return;
    }
    if (mapped.kind === "stream") {
      const sub = await transport.subscribeEvents(
        { project_id: projectId, aggregate_id: null, batch_limit: 20 },
        () => {},
      );
      setLastResult(
        `SubscribeEvents (${mapped.tauriCommand}) curseur seq=${String(sub.cursor.sequence)}.`,
      );
      sub.close();
      return;
    }
    const query: GuiQueryInput = { project_id: projectId, payload: {} };
    try {
      const response = await transport.executeQuery(mapped.operation, query);
      setLastResult(
        `${mapped.operation} (${mapped.tauriCommand}) → request_id=${response.request_id}`,
      );
    } catch (error) {
      const details = extractErrorDetails(error);
      setLastResult(`${mapped.operation} → erreur : ${details.message}`);
    }
  };

  return (
    <details className="space-parity-drawer">
      <summary>
        Parité catalogue ({groups.length} groupes PAR ·{" "}
        {groups.reduce((acc, g) => acc + g.operations.length, 0)} entrées)
      </summary>
      <div className="space-parity-list">
        {groups.map((group) => (
          <div key={group.id} className="space-parity-group">
            <div className="header-meta">
              <span className="badge mono">{group.id}</span>
              <span>{group.title}</span>
            </div>
            <div className="space-parity-ops">
              {group.operations.map((op) => (
                <Button
                  key={`${group.id}-${op.operation}`}
                  className="control-button mono"
                  onPress={() => {
                    void runOperation(op);
                  }}
                >
                  {op.operation} ({op.tauriCommand})
                </Button>
              ))}
            </div>
          </div>
        ))}
      </div>
      {lastResult ? (
        <p className="mono" role="status" aria-live="polite" style={{ marginTop: "8px" }}>
          {lastResult}
        </p>
      ) : null}
      <CommandFeedbackBox
        state={cmd.state}
        testId={`parity-feedback-${spaceId}`}
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />
    </details>
  );
}

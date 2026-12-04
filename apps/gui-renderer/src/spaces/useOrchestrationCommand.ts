// SPDX-License-Identifier: Apache-2.0

import { useEffect, useState } from "react";
import type { CommandReceipt, TransportAdapter } from "../ipc/types";
import { asOptionalRecord, type SpaceCommandState, useSpaceCommand } from "./shared";

export function isOrchestrationCommandLocked(state: SpaceCommandState): boolean {
  return (
    state.kind === "submitting" || state.kind === "outcome_unknown" || state.kind === "retryable"
  );
}

export function readCurrentCommandReceipt(
  state: Extract<SpaceCommandState, { kind: "outcome_unknown" }>,
): CommandReceipt | null {
  const inspection = asOptionalRecord(state.inspectedReceipt);
  const receipt = asOptionalRecord(inspection?.receipt);
  const cursor = asOptionalRecord(receipt?.event_cursor);
  if (
    inspection?.lineage_status !== "current" ||
    !receipt ||
    receipt.command_id !== state.command.command_id ||
    receipt.aggregate_id !== state.command.aggregate_id ||
    typeof receipt.receipt_id !== "string" ||
    typeof receipt.accepted_at !== "string" ||
    typeof receipt.new_revision !== "number" ||
    (receipt.operation_id !== null && typeof receipt.operation_id !== "string") ||
    typeof cursor?.stream_id !== "string" ||
    typeof cursor.sequence !== "number"
  )
    return null;
  const status = receipt.state;
  if (
    status !== "accepted" &&
    status !== "completed" &&
    status !== "blocked" &&
    status !== "rejected"
  )
    return null;
  return {
    receipt_id: receipt.receipt_id,
    command_id: receipt.command_id,
    aggregate_id: receipt.aggregate_id,
    accepted_at: receipt.accepted_at,
    new_revision: receipt.new_revision,
    operation_id: receipt.operation_id,
    state: status,
    event_cursor: { stream_id: cursor.stream_id, sequence: cursor.sequence },
    ...(typeof receipt.result_ref === "string" ? { result_ref: receipt.result_ref } : {}),
  };
}

export function useOrchestrationCommand(transport: TransportAdapter, refresh: () => void) {
  const command = useSpaceCommand(transport, refresh);
  const unknown = command.state.kind === "outcome_unknown" ? command.state : null;
  const reconciled = unknown ? readCurrentCommandReceipt(unknown) : null;
  const reconciledId = reconciled?.command_id ?? null;
  const [refreshedId, setRefreshedId] = useState<string | null>(null);

  useEffect(() => {
    if (!reconciledId || reconciledId === refreshedId) return;
    refresh();
    setRefreshedId(reconciledId);
  }, [reconciledId, refresh, refreshedId]);

  const state: SpaceCommandState =
    unknown && reconciled && refreshedId === reconciledId
      ? {
          kind: "receipt",
          operation: unknown.operation,
          command: unknown.command,
          receipt: reconciled,
        }
      : command.state;

  return { ...command, state };
}

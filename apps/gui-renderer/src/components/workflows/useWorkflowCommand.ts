// SPDX-License-Identifier: Apache-2.0

import { useEffect, useRef, useState } from "react";
import { readCurrentCommandReceipt } from "../../spaces/useOrchestrationCommand";
import {
  isSuccessReceiptState,
  type SpaceCommandState,
  useSpaceCommand,
} from "../../spaces/shared";

export function useWorkflowCommand(
  projectId: string | null,
  ...args: Parameters<typeof useSpaceCommand>
) {
  const cmd = useSpaceCommand(...args);
  const [, onAfterReceipt, , onNonSuccessReceipt] = args;
  const unknown =
    cmd.state.kind === "outcome_unknown" && cmd.state.command.project_id === projectId
      ? cmd.state
      : null;
  const receipt = unknown ? readCurrentCommandReceipt(unknown) : null;
  const processed = useRef<string | null>(null);
  const [reconciledId, setReconciledId] = useState<string | null>(null);

  useEffect(() => {
    if (!unknown || !receipt || processed.current === receipt.command_id) return;
    processed.current = receipt.command_id;
    if (isSuccessReceiptState(receipt.state)) onAfterReceipt?.(unknown.operation, receipt);
    else onNonSuccessReceipt?.(unknown.operation, receipt);
    setReconciledId(receipt.command_id);
  }, [unknown, receipt, onAfterReceipt, onNonSuccessReceipt]);

  const state: SpaceCommandState =
    unknown && receipt && receipt.command_id === reconciledId
      ? { kind: "receipt", operation: unknown.operation, command: unknown.command, receipt }
      : cmd.state;
  return { ...cmd, state };
}

// SPDX-License-Identifier: Apache-2.0

import type { GuiCommandInput } from "./types";
import { newUuid, UUID_PATTERN } from "./uuid";

const UUID_REGEX = new RegExp(`^${UUID_PATTERN}$`);

export function buildSendTerminalInputCommand(args: {
  projectId: string | null;
  terminalId: string | null | undefined;
  processRunUuid: string;
  leaseId: string | null;
  fence: number;
  controlRevision: number;
  inputSeq: number;
  inputText: string;
}): GuiCommandInput | null {
  const trimmed = args.inputText.trim();
  const terminalId = args.terminalId?.trim() ?? "";
  if (
    !args.projectId ||
    !args.leaseId ||
    !trimmed ||
    !UUID_REGEX.test(terminalId) ||
    args.inputSeq < 1
  ) {
    return null;
  }

  const payloadBytes = Array.from(new TextEncoder().encode(`${trimmed}\n`));
  return {
    project_id: args.projectId,
    aggregate_id: terminalId,
    expected_revision: args.controlRevision,
    command_id: newUuid(),
    payload: {
      terminal_id: terminalId,
      process_run_uuid: args.processRunUuid,
      lease_id: args.leaseId,
      fence: args.fence,
      input_seq: args.inputSeq,
      payload_bytes: payloadBytes,
    },
  };
}

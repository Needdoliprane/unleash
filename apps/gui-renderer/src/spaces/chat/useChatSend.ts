// SPDX-License-Identifier: Apache-2.0

import { useCallback, useRef, useState } from "react";
import type { GuiCommandInput, TransportAdapter } from "../../ipc/types";
import { newUuid } from "../../ipc/uuid";
import { asOptionalRecord, extractErrorDetails, isOutcomeUnknownError } from "../shared";
import {
  messageCommit,
  type AssistantRequest,
  type ChatAttachment,
  type MessageCommit,
} from "./chatViews";

type SendState =
  | { kind: "idle" }
  | { kind: "pending" }
  | { kind: "committed"; data: MessageCommit }
  | { kind: "refused"; code: string; details: string }
  | { kind: "retryable"; command: GuiCommandInput; details: string }
  | {
      kind: "unknown";
      command: GuiCommandInput;
      check: "unconfirmed" | "historical" | "expired" | "unavailable" | null;
      details: string;
    };

export function useChatSend(
  transport: TransportAdapter,
  onCommit: (message: MessageCommit) => void,
  onRefresh: () => void,
) {
  const [state, setState] = useState<SendState>({ kind: "idle" });
  const [checking, setChecking] = useState(false);
  const inFlight = useRef(false);
  const locked = state.kind === "pending" || state.kind === "unknown" || state.kind === "retryable";
  const lockedRef = useRef(locked);
  lockedRef.current = locked;

  function accept(data: MessageCommit) {
    setState({ kind: "committed", data });
    onCommit(data);
  }

  async function send(command: GuiCommandInput) {
    if (inFlight.current) return;
    inFlight.current = true;
    setState({ kind: "pending" });
    try {
      const receipt = await transport.submitCommand("SendHumanMessage", command);
      const data = messageCommit(receipt, command);
      if (data !== null) {
        accept(data);
      } else if (
        receipt.command_id === command.command_id &&
        receipt.aggregate_id === command.aggregate_id &&
        (receipt.state === "blocked" || receipt.state === "rejected")
      ) {
        setState({ kind: "refused", code: receipt.state, details: receipt.receipt_id });
      } else {
        setState({
          kind: "unknown",
          command,
          check: null,
          details: "Le reçu ne confirme pas l’enregistrement de cette commande.",
        });
      }
    } catch (error) {
      const details = extractErrorDetails(error);
      if (isOutcomeUnknownError(details)) {
        setState({ kind: "unknown", command, check: null, details: details.message });
      } else if (details.retryClass === "after_backoff") {
        setState({ kind: "retryable", command, details: details.message });
      } else {
        setState({
          kind: "refused",
          code: details.code ?? "Refus du service",
          details: details.message,
        });
        if (details.code === "RevisionConflict") onRefresh();
      }
    } finally {
      inFlight.current = false;
    }
  }

  function submit({
    projectId,
    conversationId,
    revision,
    body,
    attachments,
    assistantRequest,
  }: {
    projectId: string | null;
    conversationId: string;
    revision: number;
    body: string;
    attachments: ChatAttachment[];
    assistantRequest?: AssistantRequest;
  }) {
    if (locked) return;
    void send({
      command_id: newUuid(),
      aggregate_id: conversationId,
      project_id: projectId,
      expected_revision: revision,
      payload: {
        body,
        audience: "project",
        ...(attachments.length ? { attachments } : {}),
        ...(assistantRequest ? { assistant_request: assistantRequest } : {}),
      },
    });
  }

  async function verify() {
    if (state.kind !== "unknown" || inFlight.current) return;
    const { command } = state;
    inFlight.current = true;
    setChecking(true);
    try {
      const { result } = await transport.executeQuery("GetCommandReceipt", {
        project_id: command.project_id,
        payload: { command_id: command.command_id },
      });
      const inspection = asOptionalRecord(result);
      const committed =
        inspection?.lineage_status === "current"
          ? messageCommit(inspection.receipt, command)
          : null;
      if (committed === null) {
        setState({
          ...state,
          check: inspection?.lineage_status === "historical" ? "historical" : "unconfirmed",
        });
      } else {
        accept(committed);
      }
    } catch (error) {
      const { code, reasonCode } = extractErrorDetails(error);
      setState({
        ...state,
        check:
          reasonCode === "IDEMPOTENCY_WINDOW_EXPIRED"
            ? "expired"
            : code === "NotFoundOrHidden"
              ? "unconfirmed"
              : "unavailable",
      });
    } finally {
      inFlight.current = false;
      setChecking(false);
    }
  }

  const reset = useCallback(() => {
    if (!lockedRef.current) setState({ kind: "idle" });
  }, []);

  return {
    state,
    locked,
    checking,
    submit,
    verify,
    retry() {
      if (state.kind === "retryable") void send(state.command);
    },
    reset,
  };
}

export type ChatSender = ReturnType<typeof useChatSend>;

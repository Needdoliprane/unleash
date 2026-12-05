// SPDX-License-Identifier: Apache-2.0

import { list, number, record, text } from "../../ipc/projections";
import type { GuiCommandInput } from "../../ipc/types";
import { asOptionalRecord, isValidUuid } from "../shared";

export type ChatAttachment = {
  kind: string;
  id: string;
  version?: string;
  digest?: string;
};

export type ChatReference = {
  label: string;
  description: string;
  attachment: ChatAttachment;
  keywords?: readonly string[];
};

export function referenceKey(ref: ChatAttachment) {
  return JSON.stringify([ref.kind, ref.id, ref.version ?? null, ref.digest ?? null]);
}

export function optionalText(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value : null;
}

function readAttachment(value: unknown): ChatAttachment {
  const fields = record(value);
  const version = optionalText(fields.version);
  const digest = optionalText(fields.digest);
  return {
    kind: text(fields.kind),
    id: text(fields.id),
    ...(version === null ? {} : { version }),
    ...(digest === null ? {} : { digest }),
  };
}

function readConversation(value: unknown) {
  const fields = record(value);
  return {
    id: text(fields.conversation_id),
    title: optionalText(fields.title),
    projectId: optionalText(fields.project_id),
    missionId: optionalText(fields.mission_id),
    state: text(fields.state),
    revision: number(fields.revision),
    createdAt: number(fields.created_at_ms),
    updatedAt: number(fields.updated_at_ms),
  };
}

export const CHAT_DATE = new Intl.DateTimeFormat("fr-FR", {
  day: "numeric",
  month: "short",
  hour: "2-digit",
  minute: "2-digit",
});

export type ChatConversation = ReturnType<typeof readConversation>;

export function conversationLabel(conversation: ChatConversation) {
  return conversation.title ?? `Conversation du ${CHAT_DATE.format(conversation.createdAt)}`;
}

export function conversationPage(value: unknown) {
  const fields = record(value);
  const items = list(fields.items).map(readConversation);
  return {
    rows: [...new Map(items.map((item) => [item.id, item])).values()],
    next: optionalText(fields.next_cursor),
  };
}

export function chatMessage(value: unknown) {
  const fields = record(value);
  return {
    id: text(fields.message_id),
    author: text(fields.author),
    body: text(fields.body),
    receiptId: optionalText(fields.command_receipt_id),
    createdAt: number(fields.created_at_ms),
    needsProcessing: fields.needs_processing === true,
    invocationId: optionalText(fields.scheduled_invocation_id),
    attachments: list(fields.attachments).map(readAttachment),
  };
}

export type ChatMessage = ReturnType<typeof chatMessage>;

export function conversationDetail(value: unknown) {
  const fields = record(value);
  return {
    conversation: readConversation(fields.conversation),
    messages: list(fields.messages).map(chatMessage),
    next: optionalText(fields.next_cursor),
  };
}

export type MessageCommit = {
  conversationId: string;
  receiptId: string;
  messageId: string;
};

export function messageCommit(value: unknown, command: GuiCommandInput): MessageCommit | null {
  const receipt = asOptionalRecord(value);
  if (
    receipt === null ||
    receipt.state !== "completed" ||
    receipt.command_id !== command.command_id ||
    receipt.aggregate_id !== command.aggregate_id ||
    typeof receipt.new_revision !== "number" ||
    !Number.isSafeInteger(receipt.new_revision) ||
    receipt.new_revision <= command.expected_revision
  ) {
    return null;
  }

  const receiptId = optionalText(receipt.receipt_id);
  const resultRef = optionalText(receipt.result_ref);
  const messageId = resultRef?.startsWith("message:") ? resultRef.slice("message:".length) : null;
  if (receiptId === null || messageId === null || !isValidUuid(messageId)) return null;
  return { conversationId: command.aggregate_id, receiptId, messageId };
}

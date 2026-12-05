// SPDX-License-Identifier: Apache-2.0

import { useEffect, useMemo, useState } from "react";
import type { TransportAdapter } from "../../ipc/types";
import type { Reading } from "../../ipc/useIpcRead";
import { conversationDetail, type AssistantTurn, type ChatMessage } from "./chatViews";

export const CHAT_PAGE_SIZE = 40;
const POLL_DELAY_MS = 900;

type ThreadRequest = { transport: TransportAdapter; projectId: string | null; threadId: string };
type ThreadDetail = Pick<
  ReturnType<typeof conversationDetail>,
  "conversation" | "messages" | "turns"
>;
type ThreadPage = { cursor: string | null; projection: ReturnType<typeof conversationDetail> };
type ThreadSnapshot = { pages: ThreadPage[]; detail: ThreadDetail };
type Checkpoint = { prefix: ThreadPage[]; anchor: ThreadPage };

export function isGenerating(turn: AssistantTurn) {
  return turn.state === "queued" || turn.state === "running";
}

function combine(pages: ThreadPage[], conversation: ThreadDetail["conversation"]): ThreadSnapshot {
  const messages = new Map<string, ChatMessage>();
  const turns = new Map<string, AssistantTurn>();
  for (const { projection } of pages) {
    for (const message of projection.messages) messages.set(message.id, message);
    for (const turn of projection.turns) turns.set(turn.id, turn);
  }
  return {
    pages,
    detail: { conversation, messages: [...messages.values()], turns: [...turns.values()] },
  };
}

async function scanThread(
  request: ThreadRequest,
  isCurrent: () => boolean,
  checkpoint?: Checkpoint,
): Promise<ThreadSnapshot | null | undefined> {
  const pages = [...(checkpoint?.prefix ?? [])];
  const seenCursors = new Set(pages.map(({ cursor }) => cursor));
  let cursor = checkpoint?.anchor.cursor ?? null;
  let revision: number | undefined;
  while (isCurrent()) {
    if (seenCursors.has(cursor)) throw new Error("Le curseur de la conversation se répète.");
    seenCursors.add(cursor);
    const { result } = await request.transport.executeQuery("GetConversation", {
      project_id: request.projectId,
      payload: {
        conversation_id: request.threadId,
        page_size: CHAT_PAGE_SIZE,
        ...(cursor === null ? {} : { opaque_cursor: cursor }),
      },
    });
    const projection = conversationDetail(result);
    const { conversation } = projection;
    if (conversation.id !== request.threadId || conversation.projectId !== request.projectId) {
      throw new Error("La projection ne correspond pas à la conversation ouverte.");
    }
    if (revision === undefined) {
      const anchor = checkpoint?.anchor.projection;
      // These cursors page a chronological list. Appends before the cached
      // boundary can move it, so reuse the prefix only if its edge still matches.
      if (
        anchor &&
        (projection.messages[0]?.id !== anchor.messages[0]?.id ||
          conversation.revision < anchor.conversation.revision)
      ) {
        return null;
      }
      revision = conversation.revision;
    } else if (conversation.revision !== revision) {
      return null;
    }
    pages.push({ cursor, projection });
    cursor = projection.next;
    if (cursor === null) return combine(pages, conversation);
  }
}

async function readThread(
  request: ThreadRequest,
  isCurrent: () => boolean,
  previous?: ThreadSnapshot,
) {
  const activeIndex = previous?.pages.findIndex((page) => page.projection.turns.some(isGenerating));
  if (previous && activeIndex !== undefined && activeIndex > 0) {
    const anchor = previous.pages[activeIndex];
    if (anchor) {
      try {
        const result = await scanThread(request, isCurrent, {
          prefix: previous.pages.slice(0, activeIndex),
          anchor,
        });
        if (result !== null) return result;
      } catch {
        // A cursor rejected during a poll can be renewed from the first page.
      }
    }
  }
  // A revision change between consecutive pages invalidates their assembly.
  for (let scan = 0; scan < 3; scan++) {
    const result = await scanThread(request, isCurrent);
    if (result !== null) return result;
  }
  throw new Error("La conversation a changé pendant sa lecture.");
}

export function useChatThread(
  transport: TransportAdapter,
  projectId: string | null,
  threadId: string | null,
  attempt: number,
): Reading<ThreadDetail> {
  const request = useMemo(
    () => (threadId === null ? null : { transport, projectId, threadId }),
    [transport, projectId, threadId],
  );
  const [settled, setSettled] = useState<{
    request: ThreadRequest;
    attempt: number;
    result: Reading<ThreadDetail>;
  } | null>(null);

  useEffect(() => {
    if (request === null) return;
    let current = true;
    let timer: number | undefined;

    async function read(previous?: ThreadSnapshot) {
      if (request === null) return;
      try {
        const snapshot = await readThread(request, () => current, previous);
        if (!current || snapshot === undefined) return;
        const data = snapshot.detail;
        setSettled({ request, attempt, result: { state: "ready", data } });
        if (data.turns.some(isGenerating)) {
          timer = window.setTimeout(() => void read(snapshot), POLL_DELAY_MS);
        }
      } catch (error) {
        if (!current) return;
        const code =
          error && typeof error === "object" && "code" in error && typeof error.code === "string"
            ? error.code
            : undefined;
        setSettled((previous) => ({
          request,
          attempt,
          result: {
            state: "error",
            code,
            previousData: previous?.request === request ? latestThread(previous.result) : undefined,
          },
        }));
      }
    }

    void read();
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [attempt, request]);

  if (settled?.request !== request || settled.attempt !== attempt) {
    return {
      state: "loading",
      previousData: settled?.request === request ? latestThread(settled.result) : undefined,
    };
  }
  return settled.result;
}

export function latestThread(reading: Reading<ThreadDetail>) {
  return reading.state === "ready" ? reading.data : reading.previousData;
}

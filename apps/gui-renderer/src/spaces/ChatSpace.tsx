// SPDX-License-Identifier: Apache-2.0

import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { QueryStateView } from "./shared";
import { ChatHistory } from "./chat/ChatHistory";
import { ChatMessageView } from "./chat/ChatMessageView";
import { ChatModelPicker } from "./chat/ChatModelPicker";
import { ChatReferencePicker } from "./chat/ChatReferencePicker";
import { ChatSendStatus } from "./chat/ChatSendStatus";
import {
  chatMessage,
  conversationDetail,
  conversationLabel,
  referenceKey,
  type AssistantRequest,
  type ChatReference,
  type MessageCommit,
} from "./chat/chatViews";
import { useChatSend } from "./chat/useChatSend";
import { ChatTurnStatus } from "./chat/ChatTurnStatus";
import { isValidUuid } from "./shared";
import "./chat/chat.css";

type ChatSpaceProps = {
  transport: TransportAdapter;
  projectId: string | null;
  operatorUid?: number | null;
  onConfigureModel: () => void;
  onOpenJourney?: (
    id: "workflows" | "conversations",
    source?: { intent: string; sourceMessageId: string },
  ) => void;
  composeRequest?: number;
  active?: boolean;
  daemonReady?: boolean;
  demoMode?: boolean;
};

const INTENTIONS = [
  { label: "Faire le point", body: "Résume l’état de mon projet et les prochaines étapes." },
  {
    label: "Créer un workflow",
    body: "Aide-moi à préparer un workflow étape par étape.",
    journey: "workflows",
  },
  {
    label: "Organiser une mission",
    body: "Aide-moi à définir le résultat attendu et les rôles pour une mission.",
    journey: "conversations",
  },
] as const;

type Draft = { body: string; references: ChatReference[] };
const EMPTY_DRAFT: Draft = { body: "", references: [] };

function savedThread(projectId: string | null) {
  try {
    const value = window.sessionStorage.getItem(`unleash.chat.thread.${projectId ?? "personal"}`);
    return value !== null && isValidUuid(value) ? value : null;
  } catch {
    return null;
  }
}

export function ChatSpace({ active = true, composeRequest, ...props }: ChatSpaceProps) {
  const [openedProjects, setOpenedProjects] = useState<(string | null)[]>(() =>
    active ? [props.projectId] : [],
  );
  const [requestScope, setRequestScope] = useState<{ id: number; projectId: string | null } | null>(
    null,
  );
  if (active && !openedProjects.includes(props.projectId)) {
    setOpenedProjects([...openedProjects, props.projectId]);
  }
  if (active && composeRequest !== undefined && requestScope?.id !== composeRequest) {
    setRequestScope({ id: composeRequest, projectId: props.projectId });
  }
  return openedProjects.map((projectId) => (
    <ScopedChat
      {...props}
      key={projectId ?? "personal"}
      projectId={projectId}
      active={active && projectId === props.projectId}
      {...(requestScope?.projectId === projectId ? { composeRequest: requestScope.id } : {})}
    />
  ));
}

function ScopedChat({
  transport,
  projectId,
  operatorUid = null,
  onConfigureModel,
  onOpenJourney,
  composeRequest,
  active = true,
  daemonReady = true,
  demoMode = false,
}: ChatSpaceProps) {
  const [historyOpen, setHistoryOpen] = useState(
    () => window.matchMedia("(min-width: 1000px)").matches,
  );
  const [referencesOpen, setReferencesOpen] = useState(false);
  const [threadId, setThreadId] = useState<string | null>(() =>
    demoMode ? null : savedThread(projectId),
  );
  const [selectedModel, setSelectedModel] = useState<AssistantRequest | null>(null);
  const [drafts, setDrafts] = useState<Map<string | null, Draft>>(() => new Map());
  const [cursor, setCursor] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [lastCommit, setLastCommit] = useState<MessageCommit | null>(null);
  const [sentReceipts, setSentReceipts] = useState<Set<string>>(() => new Set());
  const [appliedComposeRequest, setAppliedComposeRequest] = useState<number>();
  const titleId = useId();
  const historyId = useId();
  const noticeId = useId();
  const textbox = useRef<HTMLTextAreaElement>(null);
  const focusedComposeRequest = useRef<number | undefined>(undefined);
  const modelControls = useRef<HTMLDivElement>(null);
  const recentMessage = useRef<HTMLElement>(null);

  const enabled = active && daemonReady && !demoMode;
  const draft = drafts.get(threadId) ?? EMPTY_DRAFT;
  const request = useMemo<GuiQueryInput | null>(
    () =>
      enabled && threadId !== null
        ? {
            project_id: projectId,
            payload: {
              conversation_id: threadId,
              page_size: 40,
              ...(cursor ? { opaque_cursor: cursor } : {}),
            },
          }
        : null,
    [enabled, threadId, projectId, cursor],
  );
  const reading = useIpcRead(transport, "GetConversation", request, conversationDetail, attempt);
  const readData = reading.state === "ready" ? reading.data : reading.previousData;
  const detail =
    readData !== undefined &&
    readData.conversation.id === threadId &&
    readData.conversation.projectId === projectId
      ? readData
      : null;
  const visibleReading =
    detail && reading.state === "loading" ? { state: "ready" as const, data: detail } : reading;
  const generating =
    detail?.turns.some((turn) => turn.state === "queued" || turn.state === "running") ?? false;
  const conversation = detail?.conversation ?? null;
  const readOnlyThread =
    conversation !== null && (conversation.missionId !== null || conversation.state !== "open");
  const latestCommit = lastCommit?.conversationId === threadId ? lastCommit : null;
  const latestId = latestCommit?.messageId ?? null;
  const latestOnPage = detail?.messages.some(({ id }) => id === latestId) ?? false;
  const latestRequest = useMemo<GuiQueryInput | null>(
    () =>
      enabled && threadId && latestId && !latestOnPage && detail?.next
        ? { project_id: projectId, payload: { message_id: latestId, conversation_id: threadId } }
        : null,
    [enabled, threadId, latestId, latestOnPage, detail?.next, projectId],
  );
  const latestReading = useIpcRead(transport, "GetMessage", latestRequest, chatMessage, attempt);
  const latest =
    latestRequest !== null &&
    latestReading.state === "ready" &&
    latestReading.data.id === latestId &&
    latestReading.data.receiptId === latestCommit?.receiptId
      ? latestReading.data
      : null;

  useEffect(() => {
    if (enabled && latestId && (latestOnPage || latest !== null)) {
      const element = recentMessage.current;
      if (typeof element?.scrollIntoView === "function") {
        element.scrollIntoView({ block: "nearest" });
      }
    }
  }, [enabled, latestId, latestOnPage, latest]);

  function refresh() {
    setAttempt((next) => next + 1);
  }

  useEffect(() => {
    if (!enabled || !generating) return;
    const timer = window.setInterval(() => {
      setAttempt((next) => next + 1);
    }, 900);
    return () => {
      window.clearInterval(timer);
    };
  }, [enabled, generating]);

  useEffect(() => {
    if (demoMode) return;
    try {
      const key = `unleash.chat.thread.${projectId ?? "personal"}`;
      if (threadId === null) window.sessionStorage.removeItem(key);
      else window.sessionStorage.setItem(key, threadId);
    } catch {
      /* The conversation remains available in the daemon history. */
    }
  }, [demoMode, projectId, threadId]);

  const sender = useChatSend(
    transport,
    (commit) => {
      setDrafts((previous) => {
        const updated = new Map(previous);
        updated.delete(threadId);
        return updated;
      });
      setThreadId(commit.conversationId);
      setSentReceipts((previous) => new Set(previous).add(commit.receiptId));
      setLastCommit(commit);
      refresh();
    },
    refresh,
  );

  function setDraft(change: (previous: Draft) => Draft) {
    setDrafts((previous) => {
      const updated = new Map(previous);
      updated.set(threadId, change(previous.get(threadId) ?? EMPTY_DRAFT));
      return updated;
    });
  }

  function attach(reference: ChatReference) {
    const key = referenceKey(reference.attachment);
    setDraft((previous) =>
      previous.references.some((ref) => referenceKey(ref.attachment) === key)
        ? previous
        : { ...previous, references: [...previous.references, reference] },
    );
  }

  function selectThread(next: string | null) {
    if (sender.locked) return;
    changeThread(next);
    if (next === null) textbox.current?.focus();
  }

  function changeThread(next: string | null) {
    setThreadId(next);
    setCursor(null);
    sender.reset();
  }

  if (
    active &&
    composeRequest !== undefined &&
    composeRequest !== appliedComposeRequest &&
    (threadId === null || !enabled || reading.state !== "loading" || sender.locked)
  ) {
    if (readOnlyThread && !sender.locked) changeThread(null);
    setAppliedComposeRequest(composeRequest);
  }

  useEffect(() => {
    if (!active || appliedComposeRequest === focusedComposeRequest.current) return;
    focusedComposeRequest.current = appliedComposeRequest;
    textbox.current?.focus();
  }, [active, appliedComposeRequest]);

  function startWith(body: string) {
    setDraft((previous) => ({ ...previous, body }));
    textbox.current?.focus();
  }

  const canSend =
    enabled &&
    !sender.locked &&
    !generating &&
    selectedModel !== null &&
    draft.body.trim() !== "" &&
    (threadId === null || (conversation !== null && !readOnlyThread));

  function send() {
    if (!canSend) return;
    sender.submit({
      projectId,
      conversationId: threadId ?? newUuid(),
      revision: conversation?.revision ?? 0,
      body: draft.body.trim(),
      attachments: draft.references.map(({ attachment }) => attachment),
      assistantRequest: selectedModel,
    });
  }

  function onComposerKey(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing || event.ctrlKey || event.metaKey) return;
    const beforeCaret = event.currentTarget.value.slice(0, event.currentTarget.selectionStart);
    if (
      event.key === "@" &&
      enabled &&
      !sender.locked &&
      (beforeCaret === "" || /\s$/u.test(beforeCaret))
    ) {
      event.preventDefault();
      setReferencesOpen(true);
    } else if (event.key === "Enter" && !event.shiftKey && !event.altKey) {
      event.preventDefault();
      send();
    }
  }

  let notice =
    selectedModel === null
      ? "Choisissez un modèle pour recevoir une réponse."
      : "Entrée pour envoyer · Maj + Entrée pour une nouvelle ligne";
  if (demoMode) notice = "Aperçu démo. Connectez le daemon pour envoyer un message.";
  else if (!enabled) notice = "Connectez le daemon pour envoyer un message.";
  else if (conversation?.missionId) notice = "Poursuivez ce fil depuis Missions.";
  else if (readOnlyThread) notice = "Cette conversation est archivée.";
  const pinnedProfile = detail?.turns.at(-1);

  return (
    <section
      className="chat-space"
      aria-labelledby={titleId}
      data-history={historyOpen}
      hidden={!active}
    >
      <header className="chat-bar">
        <Button
          className="chat-text-button chat-history-toggle"
          aria-label="Historique"
          aria-expanded={historyOpen}
          {...(historyOpen ? { "aria-controls": historyId } : {})}
          onPress={() => {
            setHistoryOpen((open) => !open);
          }}
        >
          <span aria-hidden="true">☰</span>
        </Button>
        {!historyOpen ? (
          <Button
            className="control-button"
            isDisabled={sender.locked}
            onPress={() => {
              selectThread(null);
            }}
          >
            <span aria-hidden="true">＋</span> Nouvelle question
          </Button>
        ) : null}
      </header>
      {historyOpen ? (
        <ChatHistory
          id={historyId}
          transport={transport}
          projectId={projectId}
          activeId={threadId}
          enabled={enabled}
          selectionLocked={sender.locked}
          refresh={attempt}
          onSelect={selectThread}
          onNew={() => {
            selectThread(null);
          }}
        />
      ) : null}
      <div className="chat-main">
        {threadId === null ? (
          <div className="chat-welcome">
            <h1 id={titleId}>Poser une question</h1>
            <div className="chat-intentions" role="group" aria-label="Suggestions de questions">
              {INTENTIONS.map((intention) => (
                <Button
                  key={intention.label}
                  className="chat-intention"
                  isDisabled={sender.locked}
                  onPress={() => {
                    if ("journey" in intention && onOpenJourney) onOpenJourney(intention.journey);
                    else startWith(intention.body);
                  }}
                >
                  <span>{intention.label}</span>
                  <span aria-hidden="true">↗</span>
                </Button>
              ))}
            </div>
          </div>
        ) : (
          <div className="chat-thread">
            <div className="chat-thread-header">
              <h1 id={titleId}>
                {conversation ? conversationLabel(conversation) : "Conversation"}
              </h1>
              {enabled ? (
                <Button className="chat-text-button" onPress={refresh}>
                  Actualiser
                </Button>
              ) : null}
            </div>
            {enabled ? (
              <QueryStateView
                reading={visibleReading}
                emptyCheck={(value) => value.messages.length === 0 && value.turns.length === 0}
                emptyLabel="Ce fil est vide."
                loadingLabel="Chargement de la conversation…"
                errorLabel="Impossible de charger la conversation."
                onRetry={refresh}
              >
                {({ messages, next }) =>
                  detail === null ? null : (
                    <>
                      <div
                        className="chat-transcript"
                        role="group"
                        aria-label="Messages de la conversation"
                      >
                        {messages.map((item) => {
                          const relatedTurn = detail.turns.find(
                            (turn) => turn.responseMessageId === item.id,
                          );
                          return (
                            <ChatMessageView
                              key={item.id}
                              item={item}
                              transport={transport}
                              operatorUid={operatorUid}
                              {...(relatedTurn ? { turn: relatedTurn } : {})}
                              {...(onOpenJourney
                                ? {
                                    onTransform: () => {
                                      onOpenJourney("workflows", {
                                        intent: item.body,
                                        sourceMessageId: item.id,
                                      });
                                    },
                                  }
                                : {})}
                              mine={item.receiptId !== null && sentReceipts.has(item.receiptId)}
                              {...(item.id === latestId ? { messageRef: recentMessage } : {})}
                            />
                          );
                        })}
                      </div>
                      {detail.turns
                        .filter((turn) => turn.state !== "succeeded")
                        .map((turn) => (
                          <ChatTurnStatus
                            key={turn.id}
                            turn={turn}
                            projectId={projectId}
                            transport={transport}
                            onRefresh={refresh}
                            onRetry={() => {
                              const original = detail.messages.find(
                                (message) => message.id === turn.messageId,
                              );
                              if (original) startWith(original.body);
                            }}
                          />
                        ))}
                      <div className="chat-inline">
                        {cursor ? (
                          <Button
                            className="control-button"
                            onPress={() => {
                              setCursor(null);
                            }}
                          >
                            Début du fil
                          </Button>
                        ) : null}
                        {next ? (
                          <Button
                            className="control-button"
                            onPress={() => {
                              setCursor(next);
                            }}
                          >
                            Suite des messages
                          </Button>
                        ) : null}
                      </div>
                      {latest !== null ? (
                        <section className="chat-latest" aria-label="Dernier message enregistré">
                          <ChatMessageView
                            item={latest}
                            mine
                            messageRef={recentMessage}
                            transport={transport}
                            operatorUid={operatorUid}
                          />
                        </section>
                      ) : null}
                    </>
                  )
                }
              </QueryStateView>
            ) : null}
          </div>
        )}
        <div className="chat-compose" hidden={readOnlyThread}>
          <form
            className="chat-compose-form"
            onSubmit={(event) => {
              event.preventDefault();
              send();
            }}
          >
            <label htmlFor={titleId + "-question"} className="sr-only">
              Votre question
            </label>
            <textarea
              id={titleId + "-question"}
              aria-describedby={noticeId}
              ref={textbox}
              placeholder="Écrivez votre question…"
              value={draft.body}
              readOnly={sender.locked || readOnlyThread}
              onChange={(event) => {
                const body = event.currentTarget.value;
                setDraft((previous) => ({ ...previous, body }));
              }}
              onKeyDown={onComposerKey}
            />
            {draft.references.length > 0 ? (
              <ul className="chat-reference-chips" aria-label="Références jointes">
                {draft.references.map((reference) => {
                  const key = referenceKey(reference.attachment);
                  return (
                    <li key={key}>
                      <span>{reference.label}</span>
                      <Button
                        className="chat-text-button"
                        aria-label={`Retirer ${reference.label}`}
                        isDisabled={sender.locked}
                        onPress={() => {
                          setDraft((previous) => ({
                            ...previous,
                            references: previous.references.filter(
                              (ref) => referenceKey(ref.attachment) !== key,
                            ),
                          }));
                        }}
                      >
                        ×
                      </Button>
                    </li>
                  );
                })}
              </ul>
            ) : null}
            <div className="chat-compose-actions">
              {enabled && !readOnlyThread ? (
                <div ref={modelControls} className="chat-composer-model">
                  <ChatModelPicker
                    key={threadId ?? "new"}
                    transport={transport}
                    projectId={projectId}
                    onConfigureModel={onConfigureModel}
                    onReference={attach}
                    writeLocked={sender.locked || generating}
                    onSelection={setSelectedModel}
                    newConversation={threadId === null}
                    {...(pinnedProfile ? { conversationProfile: pinnedProfile } : {})}
                  />
                </div>
              ) : null}
              <Button
                className="chat-text-button"
                aria-label="Ajouter une référence"
                isDisabled={!enabled || sender.locked}
                onPress={() => {
                  setReferencesOpen(true);
                }}
              >
                Référence <span aria-hidden="true">@</span>
              </Button>
              <Button
                type="submit"
                className="control-button control-button-primary"
                isDisabled={!canSend}
              >
                Envoyer <span aria-hidden="true">↑</span>
              </Button>
            </div>
          </form>
        </div>
        <p id={noticeId} className="chat-muted chat-notice">
          {notice}
        </p>
        <ChatSendStatus
          sender={sender}
          active={enabled}
          showCommitted={(detail?.turns.length ?? 0) === 0}
        />
      </div>
      {referencesOpen && enabled && !readOnlyThread ? (
        <ChatReferencePicker
          transport={transport}
          projectId={projectId}
          onSelect={(reference) => {
            attach(reference);
            setReferencesOpen(false);
            textbox.current?.focus();
          }}
          onClose={() => {
            setReferencesOpen(false);
            textbox.current?.focus();
          }}
        />
      ) : null}
    </section>
  );
}

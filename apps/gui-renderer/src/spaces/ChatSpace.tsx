// SPDX-License-Identifier: Apache-2.0

import {
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import { Button } from "react-aria-components";
import { Download, PanelLeft } from "lucide-react";
import { Icon } from "../components/Icons";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { TransportAdapter } from "../ipc/types";
import { newUuid } from "../ipc/uuid";
import {
  buildChatMarkdown,
  downloadMarkdownFile,
  sanitizeFilenameSegment,
} from "../utils/markdownExport";
import { QueryStateView } from "./shared";
import { ChatHistory } from "./chat/ChatHistory";
import { ChatMessageView } from "./chat/ChatMessageView";
import { ChatModelPicker } from "./chat/ChatModelPicker";
import { ChatReferencePicker } from "./chat/ChatReferencePicker";
import { ChatSendStatus } from "./chat/ChatSendStatus";
import {
  conversationLabel,
  referenceKey,
  type AssistantRequest,
  type ChatMessage,
  type ChatReference,
  type MessageCommit,
} from "./chat/chatViews";
import { useChatSend } from "./chat/useChatSend";
import { CHAT_PAGE_SIZE, isGenerating, latestThread, useChatThread } from "./chat/useChatThread";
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
  modelSwitchRequest?: number;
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

const REFERENCE_LABELS = new Map([
  ["provider_profile", "Profil de modèle"],
  ["project", "Projet"],
  ["workflow_version", "Workflow"],
  ["skill_version", "Compétence"],
]);

function savedThread(projectId: string | null) {
  try {
    const value = window.sessionStorage.getItem(`unleash.chat.thread.${projectId ?? "personal"}`);
    return value !== null && isValidUuid(value) ? value : null;
  } catch {
    return null;
  }
}

const MAX_OPEN_PROJECTS = 4;

export function ChatSpace({ active = true, composeRequest, ...props }: ChatSpaceProps) {
  const [openedProjects, setOpenedProjects] = useState<(string | null)[]>(() =>
    active ? [props.projectId] : [],
  );
  const [requestScope, setRequestScope] = useState<{ id: number; projectId: string | null } | null>(
    () =>
      active && composeRequest !== undefined
        ? { id: composeRequest, projectId: props.projectId }
        : null,
  );

  useEffect(() => {
    if (!active) return;
    setOpenedProjects((previous) => {
      if (previous.at(-1) === props.projectId) {
        return previous;
      }
      const next = [...previous.filter((id) => id !== props.projectId), props.projectId].slice(
        -MAX_OPEN_PROJECTS,
      );
      return next;
    });
  }, [active, props.projectId]);

  useEffect(() => {
    if (active && composeRequest !== undefined) {
      setRequestScope((previous) =>
        previous?.id === composeRequest
          ? previous
          : { id: composeRequest, projectId: props.projectId },
      );
    }
  }, [active, composeRequest, props.projectId]);

  const visibleProjects = useMemo(() => {
    if (!active || openedProjects.includes(props.projectId)) {
      return openedProjects;
    }
    return [...openedProjects, props.projectId].slice(-MAX_OPEN_PROJECTS);
  }, [active, openedProjects, props.projectId]);

  return visibleProjects.map((projectId) => (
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
  modelSwitchRequest,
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
  const [shownCount, setShownCount] = useState(CHAT_PAGE_SIZE);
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
  const openedTail = useRef<string | null>(null);
  const followedMessage = useRef<string | null>(null);
  const transcript = useRef<HTMLDivElement>(null);
  const revealingHistory = useRef(false);

  const enabled = active && daemonReady && !demoMode;
  const draft = drafts.get(threadId) ?? EMPTY_DRAFT;
  const reading = useChatThread(transport, projectId, enabled ? threadId : null, attempt);
  const detail = latestThread(reading);
  const visibleReading =
    detail && reading.state !== "ready" ? { state: "ready" as const, data: detail } : reading;
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const generating = detail?.turns.some(isGenerating) ?? false;
  const conversation = detail?.conversation ?? null;
  const readOnlyThread =
    readOnlySession ||
    (conversation !== null && (conversation.missionId !== null || conversation.state !== "open"));
  const latestCommit = lastCommit?.conversationId === threadId ? lastCommit : null;
  const latestId = latestCommit?.messageId ?? null;
  const sentTurn = detail?.turns.find((turn) => turn.messageId === latestId);
  const tailId = detail?.messages.at(-1)?.id;
  const messageCount = detail?.messages.length ?? 0;
  const longThread = messageCount > CHAT_PAGE_SIZE;
  const recentArrival =
    tailId !== undefined && (tailId === latestId || tailId === sentTurn?.responseMessageId);
  const shownMessages = detail?.messages.slice(-shownCount) ?? [];
  const shownIds = new Set(shownMessages.map(({ id }) => id));

  useEffect(() => {
    if (!enabled || threadId === null || tailId === undefined) return;
    const opening = openedTail.current !== threadId;
    openedTail.current = threadId;
    if ((opening && longThread) || (recentArrival && followedMessage.current !== tailId)) {
      const element = recentMessage.current;
      if (typeof element?.scrollIntoView === "function") {
        element.scrollIntoView({ block: longThread ? "center" : "nearest" });
      }
      followedMessage.current = tailId;
    }
  }, [enabled, longThread, recentArrival, tailId, threadId]);

  useEffect(() => {
    if (!revealingHistory.current) return;
    revealingHistory.current = false;
    const element = transcript.current;
    element?.focus({ preventScroll: true });
    if (typeof element?.scrollIntoView === "function") {
      element.scrollIntoView({ block: "start" });
    }
  }, [shownCount]);

  function refresh() {
    setAttempt((next) => next + 1);
  }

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

  const { locked: senderLocked, reset: resetSender } = sender;

  function changeThread(next: string | null) {
    setThreadId(next);
    setShownCount(CHAT_PAGE_SIZE);
    openedTail.current = null;
    followedMessage.current = null;
    resetSender();
  }

  useEffect(() => {
    if (
      active &&
      composeRequest !== undefined &&
      composeRequest !== appliedComposeRequest &&
      (threadId === null || !enabled || reading.state !== "loading" || senderLocked)
    ) {
      if (readOnlyThread && !senderLocked) {
        setThreadId(null);
        setShownCount(CHAT_PAGE_SIZE);
        openedTail.current = null;
        followedMessage.current = null;
        resetSender();
      }
      setAppliedComposeRequest(composeRequest);
    }
  }, [
    active,
    appliedComposeRequest,
    composeRequest,
    enabled,
    readOnlyThread,
    reading.state,
    resetSender,
    senderLocked,
    threadId,
  ]);

  useLayoutEffect(() => {
    if (
      !active ||
      appliedComposeRequest === undefined ||
      appliedComposeRequest === focusedComposeRequest.current
    ) {
      return;
    }
    focusedComposeRequest.current = appliedComposeRequest;
    textbox.current?.focus();
  }, [active, appliedComposeRequest]);

  useLayoutEffect(() => {
    const element = textbox.current;
    if (!element || !active || readOnlyThread) {
      return;
    }
    const supportsFieldSizing =
      typeof CSS !== "undefined" &&
      typeof CSS.supports === "function" &&
      CSS.supports("field-sizing", "content");
    if (supportsFieldSizing) {
      return;
    }
    element.style.height = "auto";
    if (element.scrollHeight > 0) {
      element.style.height = `${String(Math.max(72, Math.min(element.scrollHeight, 240)))}px`;
    }
  }, [active, draft.body, readOnlyThread]);

  function startWith(body: string) {
    setDraft((previous) => ({ ...previous, body }));
    textbox.current?.focus();
  }

  function prepareRetry(original: ChatMessage) {
    if (sender.locked || readOnlyThread) return;
    setDraft((previous) => ({
      body: original.body,
      references: original.attachments.map((attachment) => {
        const key = referenceKey(attachment);
        const retained = previous.references.find(
          (reference) => referenceKey(reference.attachment) === key,
        );
        return (
          retained ?? {
            attachment,
            label: REFERENCE_LABELS.get(attachment.kind) ?? "Référence",
            description: REFERENCE_LABELS.get(attachment.kind) ?? "Élément joint",
          }
        );
      }),
    }));
    textbox.current?.focus();
  }

  const canSend =
    enabled &&
    !sender.locked &&
    !generating &&
    selectedModel !== null &&
    draft.body.trim() !== "" &&
    (threadId === null || (reading.state === "ready" && conversation !== null && !readOnlyThread));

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
  if (demoMode) notice = "Aperçu démo. Connectez le service local pour envoyer un message.";
  else if (!enabled) notice = "Connectez le service local pour envoyer un message.";
  else if (conversation?.missionId) notice = "Poursuivez ce fil depuis Missions.";
  else if (readOnlySession)
    notice = "Session en lecture seule — l'envoi de messages est désactivé.";
  else if (readOnlyThread) notice = "Cette conversation est archivée.";
  const pinnedProfile = detail?.turns.at(-1);

  function exportCurrentChatMarkdown() {
    const title = conversation ? conversationLabel(conversation) : "Nouvelle question";
    const messages = (detail?.messages ?? []).map((msg) => {
      const relatedTurn = detail?.turns.find((t) => t.responseMessageId === msg.id);
      return {
        role: msg.author === "agent" || msg.author === "assistant" ? "assistant" : msg.author,
        body: msg.body,
        createdAt: msg.createdAt,
        model: relatedTurn?.model ?? null,
      };
    });
    if (messages.length === 0 && draft.body.trim().length > 0) {
      messages.push({
        role: "human",
        body: draft.body.trim(),
        createdAt: Date.now(),
        model: null,
      });
    }
    const md = buildChatMarkdown({
      title,
      modelLabel: pinnedProfile?.model ?? null,
      messages,
    });
    downloadMarkdownFile(`unleash-chat-${sanitizeFilenameSegment(title, "session")}.md`, md);
  }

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
          <PanelLeft size={16} strokeWidth={1.75} aria-hidden="true" />
          <span>Historique</span>
        </Button>
        {!historyOpen ? (
          <Button
            className="control-button"
            isDisabled={sender.locked}
            onPress={() => {
              selectThread(null);
            }}
          >
            <Icon name="plus" /> Nouvelle question
          </Button>
        ) : null}
        <Button
          className="chat-text-button"
          {...(active ? { "data-testid": "chat-export-markdown" } : {})}
          aria-label="Exporter la conversation en Markdown"
          isDisabled={threadId === null}
          onPress={exportCurrentChatMarkdown}
        >
          <Download size={15} strokeWidth={1.85} aria-hidden="true" />
          <span>Exporter .md</span>
        </Button>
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
            <p className="chat-welcome-subtitle">
              Posez une question sur votre code, préparez un workflow ou lancez une mission.
            </p>
            <div className="chat-intentions" role="group" aria-label="Suggestions de questions">
              {INTENTIONS.map((intention) => (
                <Button
                  key={intention.label}
                  className="chat-intention"
                  isDisabled={sender.locked || (!("journey" in intention) && readOnlyThread)}
                  onPress={() => {
                    if ("journey" in intention && onOpenJourney) onOpenJourney(intention.journey);
                    else if (!readOnlyThread) startWith(intention.body);
                  }}
                >
                  <span>{intention.label}</span>
                  <Icon name="arrow-up-right" />
                </Button>
              ))}
            </div>
            {enabled && selectedModel === null ? (
              <div className="chat-welcome-model-tip">
                <span>Sélectionnez ou configurez un modèle prêt pour démarrer.</span>
                <Button className="control-button" onPress={onConfigureModel}>
                  Paramétrer les modèles
                </Button>
              </div>
            ) : null}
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
              <>
                <QueryStateView
                  reading={visibleReading}
                  emptyCheck={(value) => value.messages.length === 0 && value.turns.length === 0}
                  emptyLabel="Ce fil est vide."
                  loadingLabel="Chargement de la conversation…"
                  errorLabel="Impossible de charger la conversation."
                  onRetry={refresh}
                >
                  {({ messages, turns }) => (
                    <>
                      <div
                        className="chat-transcript"
                        role="group"
                        aria-label="Messages de la conversation"
                        ref={transcript}
                        tabIndex={-1}
                      >
                        {shownMessages.map((item) => {
                          const relatedTurn = turns.find(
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
                              {...(item.id === tailId ? { messageRef: recentMessage } : {})}
                            />
                          );
                        })}
                      </div>
                      {turns
                        .filter(
                          (turn) =>
                            turn.state !== "succeeded" &&
                            (shownIds.has(turn.messageId) ||
                              turn === pinnedProfile ||
                              isGenerating(turn)),
                        )
                        .map((turn) => (
                          <ChatTurnStatus
                            key={turn.id}
                            turn={turn}
                            projectId={projectId}
                            transport={transport}
                            onRefresh={refresh}
                            onRetry={() => {
                              const original = messages.find(
                                (message) => message.id === turn.messageId,
                              );
                              if (original) prepareRetry(original);
                            }}
                          />
                        ))}
                      {messageCount > shownCount ? (
                        <div className="chat-inline">
                          <Button
                            className="control-button"
                            onPress={() => {
                              revealingHistory.current = true;
                              setShownCount((count) => count + CHAT_PAGE_SIZE);
                            }}
                          >
                            Afficher les messages précédents
                          </Button>
                        </div>
                      ) : null}
                    </>
                  )}
                </QueryStateView>
                {detail && reading.state === "error" ? (
                  <QueryStateView
                    reading={reading}
                    emptyCheck={() => false}
                    emptyLabel=""
                    errorLabel="Impossible d’actualiser la conversation."
                    onRetry={refresh}
                  >
                    {() => null}
                  </QueryStateView>
                ) : null}
              </>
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
              {...(active ? { "data-testid": "chat-composer-input" } : {})}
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
                {draft.references.map((reference, index) => (
                  <li key={`${referenceKey(reference.attachment)}-${String(index)}`}>
                    <span title={reference.description}>{reference.label}</span>
                    <Button
                      className="chat-text-button"
                      aria-label={`Retirer ${reference.label}`}
                      isDisabled={sender.locked}
                      onPress={() => {
                        setDraft((previous) => ({
                          ...previous,
                          references: previous.references.filter(
                            (_, position) => position !== index,
                          ),
                        }));
                      }}
                    >
                      <Icon name="close" />
                    </Button>
                  </li>
                ))}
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
                    {...(modelSwitchRequest !== undefined
                      ? { openRequest: modelSwitchRequest }
                      : {})}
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
                {...(active ? { "data-testid": "chat-composer-send" } : {})}
                isDisabled={!canSend}
              >
                Envoyer <Icon name="arrow-up" />
              </Button>
            </div>
          </form>
        </div>
        <p id={noticeId} className="chat-muted chat-notice">
          {notice}
        </p>
        <ChatSendStatus sender={sender} active={enabled} showCommitted={sentTurn === undefined} />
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

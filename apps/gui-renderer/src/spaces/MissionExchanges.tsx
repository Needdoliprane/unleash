// SPDX-License-Identifier: Apache-2.0

import { useEffect, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import type { MissionRow } from "../components/hierarchyData";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  QueryStateView,
  asRecord,
  decodeRecordList,
  isValidUuid,
  readOptionalNumber,
  readOptionalString,
  readString,
  useSpaceCommand,
} from "./shared";
import { isOrchestrationCommandLocked } from "./useOrchestrationCommand";

type Conversation = {
  id: string;
  revision: number | null;
  title: string;
  createdAtMs: number | null;
  projectId: string | null;
  missionId: string | null;
  state: string;
};

const conversationDate = new Intl.DateTimeFormat("fr-FR", {
  dateStyle: "short",
  timeStyle: "medium",
});

function conversationLabel(conversation: Conversation, index: number): string {
  if (conversation.title) return conversation.title;
  const date = conversation.createdAtMs === null ? null : new Date(conversation.createdAtMs);
  return date && Number.isFinite(date.getTime())
    ? `Fil du ${conversationDate.format(date)}`
    : `Fil ${String(index + 1)}`;
}

function decodeConversations(value: unknown): Conversation[] {
  return decodeRecordList(value, ["items", "conversations"]).flatMap((record) => {
    const id = readOptionalString(record, "conversation_id");
    return id
      ? [
          {
            id,
            title: readString(record, "title").trim(),
            createdAtMs: readOptionalNumber(record, "created_at_ms"),
            projectId: readOptionalString(record, "project_id"),
            revision: readOptionalNumber(record, "revision"),
            missionId: readOptionalString(record, "mission_id"),
            state: readString(record, "state", "unknown"),
          },
        ]
      : [];
  });
}

function decodeConversation(value: unknown) {
  const overview = asRecord(value);
  return {
    items: decodeRecordList(overview, ["messages"]).flatMap((record) => {
      const id = readOptionalString(record, "message_id");
      const authorRef = readOptionalString(record, "author")?.trim() || null;
      const author =
        authorRef && /^uid:[0-9]+$/.test(authorRef)
          ? "Utilisateur local"
          : !authorRef || isValidUuid(authorRef)
            ? "Participant"
            : authorRef;
      return id
        ? [
            {
              id,
              body: readString(record, "body"),
              author,
              technicalAuthor: author === authorRef ? null : authorRef,
              visibleToN2: typeof record.visible_to_n2 === "boolean" ? record.visible_to_n2 : null,
              attachments: decodeRecordList(
                Array.isArray(record.attachments) ? record.attachments : [],
              ).flatMap((attachment) => {
                const target = readOptionalString(attachment, "id");
                return target
                  ? [{ target, kind: readString(attachment, "kind", "Référence") }]
                  : [];
              }),
            },
          ]
        : [];
    }),
    nextCursor: readOptionalString(overview, "next_cursor"),
  };
}

function decodeReferences(value: unknown) {
  return decodeRecordList(value, ["items", "results", "entries"]).flatMap((record) => {
    const id = readOptionalString(record, "entry_id");
    return id ? [{ value: id, label: readString(record, "title", "Document") }] : [];
  });
}

function MissionMessageList({
  transport,
  projectId,
  conversation,
  attempt,
  refresh,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  conversation: Conversation;
  attempt: number;
  refresh: () => void;
}) {
  const [pages, setPages] = useState<string[]>([]);
  const cursor = pages.at(-1);
  const request = useMemo<GuiQueryInput>(
    () => ({
      project_id: projectId,
      payload: {
        conversation_id: conversation.id,
        page_size: 40,
        ...(cursor ? { opaque_cursor: cursor } : {}),
      },
    }),
    [conversation.id, cursor, projectId],
  );
  const reading = useIpcRead(transport, "GetConversation", request, decodeConversation, attempt);
  return (
    <QueryStateView
      reading={reading}
      emptyCheck={(data) => data.items.length === 0}
      emptyLabel="Ce fil ne contient encore aucun message."
      errorLabel="Impossible de charger ce fil."
      onRetry={refresh}
    >
      {(data) => (
        <>
          <ul className="mission-message-list">
            {data.items.map((message) => (
              <li key={message.id}>
                <strong>{message.author}</strong>
                <p>{message.body}</p>
                {message.attachments.length > 0 ? (
                  <details className="space-muted">
                    <summary>Références du message</summary>
                    <ul>
                      {message.attachments.map(({ target, kind }, index) => (
                        <li key={`${target}-${String(index)}`}>
                          {kind} · {target}
                        </li>
                      ))}
                    </ul>
                  </details>
                ) : null}
                {message.visibleToN2 !== null || message.technicalAuthor ? (
                  <details className="space-muted">
                    <summary>
                      {message.technicalAuthor ? "Détails du message" : "Visibilité du message"}
                    </summary>
                    {message.visibleToN2 !== null ? (
                      <p>
                        {message.visibleToN2
                          ? "Visible par N+2"
                          : "Visibilité limitée à l’audience du message"}
                      </p>
                    ) : null}
                    {message.technicalAuthor ? (
                      <p>
                        Identifiant de l’auteur <code>{message.technicalAuthor}</code>
                      </p>
                    ) : null}
                  </details>
                ) : null}
              </li>
            ))}
          </ul>
          {pages.length > 0 || data.nextCursor ? (
            <div className="space-actions">
              <Button
                className="control-button"
                isDisabled={pages.length === 0}
                onPress={() => {
                  setPages((previous) => previous.slice(0, -1));
                }}
              >
                Page précédente
              </Button>
              <Button
                className="control-button"
                isDisabled={!data.nextCursor}
                onPress={() => {
                  const next = data.nextCursor;
                  if (next) setPages((previous) => [...previous, next]);
                }}
              >
                Page suivante
              </Button>
            </div>
          ) : null}
        </>
      )}
    </QueryStateView>
  );
}

export function MissionExchanges({
  transport,
  projectId,
  mission,
  daemonReady,
  missionLoading,
  command,
  attempt,
  refresh,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  mission: MissionRow | null;
  daemonReady: boolean;
  missionLoading: boolean;
  command: ReturnType<typeof useSpaceCommand>;
  attempt: number;
  refresh: () => void;
}) {
  const [selection, setSelection] = useState<{
    missionId: string | null;
    conversationId: string | null;
  } | null>(null);
  const [showReferences, setShowReferences] = useState(false);
  const [drafts, setDrafts] = useState<Record<string, { body: string; citation: string }>>({});
  const [submitted, setSubmitted] = useState<{
    id: string;
    missionId: string | null;
    draftKey: string;
    body: string;
    citation: string;
    opensConversation: boolean;
  } | null>(null);
  const missionId = mission?.id ?? null;
  const request = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && !missionLoading
        ? { project_id: projectId, payload: missionId ? { mission_id: missionId } : {} }
        : null,
    [daemonReady, missionId, missionLoading, projectId],
  );
  const referenceRequest = useMemo<GuiQueryInput | null>(
    () =>
      showReferences && daemonReady && projectId ? { project_id: projectId, payload: {} } : null,
    [daemonReady, projectId, showReferences],
  );
  const reads = useIpcRead(transport, "ListConversations", request, decodeConversations, attempt);
  const references = useIpcRead(
    transport,
    "SearchKnowledge",
    referenceRequest,
    decodeReferences,
    attempt,
  );
  const lastRead = reads.state === "ready" ? reads.data : (reads.previousData ?? []);
  const conversations = lastRead.filter((item) => !missionId || item.missionId === missionId);
  const currentSelection = selection?.missionId === missionId ? selection : null;
  const newConversation = currentSelection?.conversationId === null;
  const active = newConversation
    ? null
    : (conversations.find((item) => item.id === currentSelection?.conversationId) ??
      conversations.find((item) => item.missionId === missionId) ??
      null);
  const draftKey = active?.id ?? `new-${mission?.id ?? projectId ?? "none"}`;
  const draft = drafts[draftKey] ?? { body: "", citation: "" };
  const draftBody = draft.body.trim();
  const scopeReady = Boolean(daemonReady && projectId && (active || (newConversation && mission)));
  const canSend =
    scopeReady &&
    reads.state === "ready" &&
    (active ? active.revision !== null && active.state !== "archived" : true) &&
    draftBody.length > 0 &&
    !isOrchestrationCommandLocked(command.state);

  useEffect(() => {
    const state = command.state;
    if (
      !submitted ||
      state.kind !== "receipt" ||
      state.operation !== "SendHumanMessage" ||
      state.command.aggregate_id !== submitted.id ||
      state.command.payload.body !== submitted.body.trim()
    )
      return;
    if (state.receipt.state === "completed" || state.receipt.state === "accepted") {
      setDrafts((previous) => {
        const saved = previous[submitted.draftKey];
        return saved?.body === submitted.body && saved.citation === submitted.citation
          ? { ...previous, [submitted.draftKey]: { body: "", citation: "" } }
          : previous;
      });
      if (submitted.opensConversation && submitted.missionId === missionId) {
        setSelection({ missionId, conversationId: submitted.id });
      }
    }
    setSubmitted(null);
  }, [command.state, missionId, submitted]);

  function sendMessage() {
    if (!canSend || !projectId) return;
    const id = active?.id ?? newUuid();
    setSubmitted({ id, missionId, draftKey, ...draft, opensConversation: !active });
    void command.submit("SendHumanMessage", {
      projectId,
      aggregateId: id,
      expectedRevision: active?.revision ?? 0,
      payload: {
        body: draftBody,
        citations: draft.citation.trim() ? [draft.citation.trim()] : [],
        ...(!active && mission ? { mission_id: mission.id } : {}),
      },
    });
  }

  return (
    <section className="space-subcard space-stack" aria-label="Échanges de mission">
      <div className="panel-header orchestration-header">
        <h3>Échanges</h3>
        <Button
          className="control-button"
          isDisabled={!projectId || !mission}
          onPress={() => {
            setSelection(newConversation ? null : { missionId, conversationId: null });
          }}
        >
          {newConversation ? "Choisir un fil existant" : "Commencer un fil"}
        </Button>
      </div>
      {daemonReady ? (
        <QueryStateView
          reading={reads}
          emptyCheck={() => conversations.length === 0}
          emptyLabel={
            newConversation
              ? "Le premier message ouvre le fil."
              : mission && projectId
                ? "Aucune conversation ouverte. Commencez un fil pour écrire à la mission."
                : "Aucune conversation disponible dans ce périmètre."
          }
          errorLabel="Impossible de lire les conversations."
          onRetry={refresh}
        >
          {() =>
            newConversation ? null : (
              <SmartField
                className="mission-thread-field"
                label="Conversation"
                placeholder="Rechercher un fil"
                value={active?.id ?? ""}
                options={conversations.map((item, index) => ({
                  value: item.id,
                  label: conversationLabel(item, index),
                  description:
                    item.missionId === mission?.id
                      ? "Mission sélectionnée"
                      : item.missionId
                        ? "Autre mission"
                        : "Projet",
                }))}
                onValueChange={(id) => {
                  setSelection(id ? { missionId, conversationId: id } : null);
                }}
              />
            )
          }
        </QueryStateView>
      ) : (
        <p className="space-empty-note">Connectez le service pour consulter les échanges.</p>
      )}
      {active ? (
        <MissionMessageList
          key={active.id}
          transport={transport}
          projectId={projectId ?? active.projectId}
          conversation={active}
          attempt={attempt}
          refresh={refresh}
        />
      ) : null}
      {scopeReady ? (
        <form
          className="space-form-stack"
          onSubmit={(event) => {
            event.preventDefault();
            sendMessage();
          }}
        >
          <label className="space-field">
            <span>Message</span>
            <textarea
              className="control-input"
              aria-label="Message humain"
              rows={3}
              value={draft.body}
              onChange={(event) => {
                const body = event.currentTarget.value;
                setDrafts((previous) => ({ ...previous, [draftKey]: { ...draft, body } }));
              }}
            />
          </label>
          <details
            className="space-muted"
            onToggle={(event) => {
              setShowReferences(event.currentTarget.open);
            }}
          >
            <summary>Ajouter une référence</summary>
            <SmartField
              label="Référence citée"
              value={draft.citation}
              allowCustomValue
              options={references.state === "ready" ? references.data : []}
              onValueChange={(citation) => {
                setDrafts((previous) => ({ ...previous, [draftKey]: { ...draft, citation } }));
              }}
            />
          </details>
          <div className="space-actions">
            <Button
              className="control-button control-button-primary"
              type="submit"
              isDisabled={!canSend}
            >
              Envoyer le message
            </Button>
            {draftBody ? <span className="space-muted">Brouillon local non enregistré</span> : null}
          </div>
        </form>
      ) : null}
    </section>
  );
}

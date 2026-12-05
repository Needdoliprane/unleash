// SPDX-License-Identifier: Apache-2.0

import type { Ref } from "react";
import { Button } from "react-aria-components";
import type { TransportAdapter } from "../../ipc/types";
import { CHAT_DATE, referenceKey, type AssistantTurn, type ChatMessage } from "./chatViews";
import { ChatMarkdown, CopyText } from "./ChatMarkdown";
import { ChatProvenance } from "./ChatTurnStatus";

function attachmentLabel(kind: string) {
  switch (kind) {
    case "provider_profile":
      return "Profil de modèle";
    case "project":
      return "Projet";
    case "workflow_version":
      return "Workflow";
    case "skill_version":
      return "Compétence";
    default:
      return "Référence";
  }
}

export function ChatMessageView({
  item,
  mine,
  operatorUid = null,
  messageRef,
  transport,
  onTransform,
  turn,
}: {
  item: ChatMessage;
  mine: boolean;
  operatorUid?: number | null;
  messageRef?: Ref<HTMLElement>;
  transport: TransportAdapter;
  onTransform?: () => void;
  turn?: AssistantTurn;
}) {
  const assistant = item.author === "assistant";
  const human = operatorUid !== null && item.author === `uid:${String(operatorUid)}`;
  return (
    <article
      className="chat-message"
      data-mine={mine || human}
      data-assistant={assistant}
      data-message-id={item.id}
      ref={messageRef}
    >
      <div className="chat-message-meta">
        <strong>{assistant ? "Assistant" : mine || human ? "Vous" : "Participant"}</strong>
        <time dateTime={new Date(item.createdAt).toISOString()}>
          {CHAT_DATE.format(item.createdAt)}
        </time>
        {item.needsProcessing ? <span>En attente de traitement</span> : null}
      </div>
      {assistant ? (
        <ChatMarkdown body={item.body} transport={transport} />
      ) : (
        <p className="chat-message-body">{item.body}</p>
      )}
      {assistant && turn ? <ChatProvenance turn={turn} /> : null}
      {assistant ? (
        <div className="chat-message-actions">
          <CopyText text={item.body} label="Copier la réponse" />
          {onTransform ? (
            <Button className="chat-text-button" onPress={onTransform}>
              Transformer en workflow
            </Button>
          ) : null}
        </div>
      ) : null}
      <details className="chat-technical">
        <summary>
          {item.attachments.length > 0 ? "Références et détails" : "Détails du message"}
        </summary>
        <dl>
          <dt>Auteur</dt>
          <dd>{item.author}</dd>
          {item.invocationId ? (
            <>
              <dt>Invocation</dt>
              <dd>{item.invocationId}</dd>
            </>
          ) : null}
        </dl>
        {item.attachments.length > 0 ? (
          <ul className="chat-attachment-list">
            {item.attachments.map((attachment, index) => (
              <li key={referenceKey(attachment) + "-" + String(index)}>
                <span>{attachmentLabel(attachment.kind)}</span>
                <code>{attachment.id}</code>
                {attachment.digest ? <code>{attachment.digest}</code> : null}
              </li>
            ))}
          </ul>
        ) : null}
      </details>
    </article>
  );
}

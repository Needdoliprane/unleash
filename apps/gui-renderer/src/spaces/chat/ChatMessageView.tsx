// SPDX-License-Identifier: Apache-2.0

import type { Ref } from "react";
import { CHAT_DATE, referenceKey, type ChatMessage } from "./chatViews";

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
  messageRef,
}: {
  item: ChatMessage;
  mine: boolean;
  messageRef?: Ref<HTMLElement>;
}) {
  return (
    <article className="chat-message" data-mine={mine} ref={messageRef}>
      <div className="chat-message-meta">
        <strong>{mine ? "Vous" : "Participant"}</strong>
        <time dateTime={new Date(item.createdAt).toISOString()}>
          {CHAT_DATE.format(item.createdAt)}
        </time>
        {item.needsProcessing ? <span>En attente de traitement</span> : null}
      </div>
      <p className="chat-message-body">{item.body}</p>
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

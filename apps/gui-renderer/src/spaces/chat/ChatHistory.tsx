// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { Icon } from "../../components/Icons";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { QueryStateView } from "../shared";
import { CHAT_DATE, conversationLabel, conversationPage, relativeChatDate } from "./chatViews";
import { useSearchTerm } from "./useSearchTerm";

export function ChatHistory({
  id,
  transport,
  projectId,
  activeId,
  enabled,
  selectionLocked,
  refresh,
  onSelect,
  onNew,
}: {
  id: string;
  transport: TransportAdapter;
  projectId: string | null;
  activeId: string | null;
  enabled: boolean;
  selectionLocked: boolean;
  refresh: number;
  onSelect: (id: string) => void;
  onNew: () => void;
}) {
  const [input, setInput] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [page, setPage] = useState<{ term: string; cursor: string } | null>(null);
  const term = useSearchTerm(input);
  const cursor = page?.term === term ? page.cursor : null;

  const request = useMemo<GuiQueryInput | null>(
    () =>
      enabled && input.trim() === term
        ? {
            project_id: projectId,
            payload: {
              page_size: 24,
              ...(term ? { query: term } : {}),
              ...(cursor === null ? {} : { opaque_cursor: cursor }),
            },
          }
        : null,
    [enabled, input, cursor, projectId, term],
  );
  const operation = term ? "SearchConversations" : "ListConversations";
  const reading = useIpcRead(transport, operation, request, conversationPage, attempt + refresh);

  return (
    <aside id={id} className="chat-history" aria-label="Conversations récentes">
      <Button className="chat-new-question" isDisabled={selectionLocked} onPress={onNew}>
        <Icon name="plus" /> Nouvelle question
      </Button>
      <input
        aria-label="Rechercher une conversation"
        className="control-input"
        type="search"
        placeholder="Rechercher…"
        value={input}
        disabled={!enabled}
        onChange={(event) => {
          setInput(event.currentTarget.value);
          setPage(null);
        }}
      />
      <h2>Conversations récentes</h2>
      {enabled ? (
        <QueryStateView
          reading={reading}
          emptyCheck={(value) => value.rows.length === 0 && value.next === null}
          emptyLabel={term ? "Aucun fil correspondant." : "Vos conversations apparaîtront ici."}
          loadingLabel="Recherche des conversations…"
          errorLabel="Impossible de charger les conversations."
          onRetry={() => {
            setAttempt((next) => next + 1);
          }}
        >
          {({ rows, next }) => (
            <>
              <ul className="chat-history-list">
                {rows
                  .filter((row) => row.projectId === projectId)
                  .map((row) => (
                    <li key={row.id}>
                      <Button
                        className="chat-history-row"
                        aria-pressed={row.id === activeId}
                        isDisabled={selectionLocked}
                        onPress={() => {
                          onSelect(row.id);
                        }}
                      >
                        <span>{conversationLabel(row)}</span>
                        {row.preview && row.preview !== conversationLabel(row) ? (
                          <span className="chat-history-preview">{row.preview}</span>
                        ) : null}
                        <time
                          dateTime={new Date(row.updatedAt).toISOString()}
                          title={CHAT_DATE.format(row.updatedAt)}
                        >
                          {relativeChatDate(row.updatedAt)}
                        </time>
                      </Button>
                    </li>
                  ))}
              </ul>
              <div className="chat-inline">
                {cursor !== null ? (
                  <Button
                    className="control-button"
                    onPress={() => {
                      setPage(null);
                    }}
                  >
                    Début
                  </Button>
                ) : null}
                {next !== null ? (
                  <Button
                    className="control-button"
                    onPress={() => {
                      setPage({ term, cursor: next });
                    }}
                  >
                    Conversations suivantes
                  </Button>
                ) : null}
              </div>
            </>
          )}
        </QueryStateView>
      ) : (
        <p className="chat-muted">L’historique s’ouvre avec le daemon.</p>
      )}
    </aside>
  );
}

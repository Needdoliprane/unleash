// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import {
  CommandFeedbackBox,
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  readNumber,
  readString,
  useSpaceCommand,
} from "./shared";

type MissionItem = {
  readonly id: string;
  readonly projectId: string;
  readonly title: string;
  readonly state: string;
  readonly revision: number;
};

type ConversationItem = {
  readonly id: string;
  readonly title: string;
  readonly visibility: string;
  readonly messages: Array<{ readonly id: string; readonly author: string; readonly body: string }>;
};

type DecisionItem = {
  readonly id: string;
  readonly title: string;
  readonly status: string;
  readonly revision: number;
};

function decodeProjects(value: unknown) {
  return decodeRecordList(value, ["projects", "items"]).map((rec, idx) => ({
    id: readString(rec, "project_id", `proj-${String(idx)}`),
    name: readString(rec, "name", "Projet"),
  }));
}

function decodeMissions(value: unknown): MissionItem[] {
  return decodeRecordList(value, ["missions", "items"]).map((rec, idx) => ({
    id: readString(rec, "mission_id", `mission-${String(idx)}`),
    projectId: readString(rec, "project_id", DEFAULT_PROJECT_UUID),
    title: readString(rec, "title", readString(rec, "mission_id", "Mission")),
    state: readString(rec, "state", "active"),
    revision: readNumber(rec, "revision", 1),
  }));
}

function decodeConversations(value: unknown): ConversationItem[] {
  return decodeRecordList(value, ["conversations", "items"]).map((rec, idx) => {
    const rawMsgs = Array.isArray(rec.messages) ? rec.messages : [];
    const messages = rawMsgs.flatMap((m, mIdx) => {
      if (typeof m !== "object" || m === null || Array.isArray(m)) {
        return [];
      }
      const msgRec = m as Record<string, unknown>;
      return [
        {
          id: readString(msgRec, "message_id", `msg-${String(mIdx)}`),
          author: readString(msgRec, "author", "Participant"),
          body: readString(msgRec, "body", ""),
        },
      ];
    });
    return {
      id: readString(rec, "conversation_id", `conv-${String(idx)}`),
      title: readString(rec, "title", "Fil structuré"),
      visibility: readString(rec, "n2_visibility", "visible_sans_lecture_llm"),
      messages,
    };
  });
}

function decodeDecisions(value: unknown): DecisionItem[] {
  return decodeRecordList(value, ["decisions", "items"]).map((rec, idx) => ({
    id: readString(rec, "decision_id", `dec-${String(idx)}`),
    title: readString(rec, "title", "Décision"),
    status: readString(rec, "status", "pending"),
    revision: readNumber(rec, "revision", 1),
  }));
}

function decodeAlerts(value: unknown) {
  return decodeRecordList(value, ["alerts", "items"]).map((rec, idx) => ({
    id: readString(rec, "alert_id", `alert-${String(idx)}`),
    message: readString(rec, "message", "Alerte"),
    severity: readString(rec, "severity", "attention"),
  }));
}

export function MissionsSpace({ transport }: { transport: TransportAdapter }) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [messageDraft, setMessageDraft] = useState("");
  const [citationRef, setCitationRef] = useState("");
  const [decisionVerdict, setDecisionVerdict] = useState<"approve" | "reject">("approve");
  const [confirmedDecision, setConfirmedDecision] = useState(true);

  const req = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const projectsRead = useIpcRead(transport, "ListProjects", req, decodeProjects, attempt);
  const missionsRead = useIpcRead(transport, "ListMissions", req, decodeMissions, attempt);
  const conversationsRead = useIpcRead(
    transport,
    "ListConversations",
    req,
    decodeConversations,
    attempt,
  );
  const decisionsRead = useIpcRead(transport, "ListDecisions", req, decodeDecisions, attempt);
  const alertsRead = useIpcRead(transport, "ListAlerts", req, decodeAlerts, attempt);

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

  const activeProjectId =
    projectsRead.state === "ready" && projectsRead.data[0]
      ? projectsRead.data[0].id
      : DEFAULT_PROJECT_UUID;
  const activeMission =
    missionsRead.state === "ready" && missionsRead.data[0] ? missionsRead.data[0] : null;
  const activeConversation =
    conversationsRead.state === "ready" && conversationsRead.data[0]
      ? conversationsRead.data[0]
      : null;

  const sendMessage = (): void => {
    const trimmed = messageDraft.trim();
    if (!trimmed) {
      return;
    }
    void cmd.submit("SendHumanMessage", {
      projectId: activeProjectId,
      aggregateId: activeConversation?.id ?? DEFAULT_AGGREGATE_UUID,
      expectedRevision: activeMission?.revision ?? 1,
      payload: {
        body: trimmed,
        citations: citationRef.trim() ? [citationRef.trim()] : [],
      },
    });
    setMessageDraft("");
  };

  return (
    <section className="panel-card space-panel" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2 id={headingId} className="panel-title">
            Missions, Conversations N+2/N+1 &amp; Décisions
          </h2>
          <p className="space-subtitle">
            Fils structurés distincts des mutations mission ; visibilité N+2 explicite sans
            prétendre à une lecture LLM.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser fils et décisions
        </Button>
      </div>

      <div className="space-grid">
        <section className="space-subcard" aria-label="Projets et missions actives">
          <h3>Projets &amp; Missions</h3>
          <QueryStateView
            reading={missionsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune mission active (un projet généraliste n'en impose pas avant préparation)."
            onRetry={refresh}
          >
            {(missions) => (
              <ul className="space-list">
                {missions.map((m) => (
                  <li key={m.id} className="space-list-row">
                    <div>
                      <strong>{m.title}</strong>
                      <div className="mono space-muted">
                        rev={String(m.revision)} · {m.id}
                      </div>
                    </div>
                    <span className="badge">{m.state}</span>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>

          <h4 style={{ marginTop: "12px" }}>Alertes mission</h4>
          <QueryStateView
            reading={alertsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune alerte active sur la mission."
            onRetry={refresh}
          >
            {(alerts) => (
              <ul className="space-list">
                {alerts.map((a) => (
                  <li key={a.id} className="space-list-row">
                    <span>{a.message}</span>
                    <span className="badge badge-attention">{a.severity}</span>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
        </section>

        <section className="space-subcard" aria-label="Conversations structurées">
          <h3>Conversations structurées</h3>
          <QueryStateView
            reading={conversationsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune conversation ouverte."
            onRetry={refresh}
          >
            {(conversations) => (
              <ul className="space-list">
                {conversations.map((conv) => (
                  <li key={conv.id} className="space-list-row-col">
                    <div className="space-list-row">
                      <strong>{conv.title}</strong>
                      <span className="badge">
                        N+2 : {conv.visibility.replaceAll("_", " ")}
                      </span>
                    </div>
                    {conv.messages.map((msg) => (
                      <div key={msg.id} className="space-message-item">
                        <span className="mono">{msg.author} : </span>
                        <span>{msg.body}</span>
                      </div>
                    ))}
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>

          <form
            className="space-form-stack"
            onSubmit={(event) => {
              event.preventDefault();
              sendMessage();
            }}
          >
            <label className="space-field">
              <span>Message humain (brouillon local non soumis tant que non envoyé)</span>
              <textarea
                className="control-input"
                rows={3}
                value={messageDraft}
                placeholder="Saisir une directive ou question structurée vers N+1/N+2…"
                onChange={(e) => {
                  setMessageDraft(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Référence citée (document, preuve, snapshot ou décision — facultatif)</span>
              <input
                className="control-input mono"
                value={citationRef}
                placeholder="ex : evidence:EV-F014-001"
                onChange={(e) => {
                  setCitationRef(e.currentTarget.value);
                }}
              />
            </label>
            <div className="space-actions">
              <Button type="submit" className="control-button control-button-primary">
                Envoyer le message (SendHumanMessage)
              </Button>
              {messageDraft.trim().length > 0 ? (
                <span className="badge badge-attention">Brouillon local non enregistré</span>
              ) : null}
            </div>
          </form>
        </section>
      </div>

      <section className="space-subcard" aria-label="Décisions et approbations" style={{ marginTop: "12px" }}>
        <h3>Décisions &amp; approbations (confirmation explicite requise)</h3>
        <QueryStateView
          reading={decisionsRead}
          emptyCheck={(items) => items.length === 0}
          emptyLabel="Aucune décision en attente."
          onRetry={refresh}
        >
          {(decisions) => (
            <ul className="space-list">
              {decisions.map((dec) => (
                <li key={dec.id} className="space-list-row">
                  <span>
                    {dec.title} (rev={String(dec.revision)})
                  </span>
                  <span className="badge badge-attention">{dec.status}</span>
                </li>
              ))}
            </ul>
          )}
        </QueryStateView>
        <div className="space-actions" style={{ marginTop: "8px" }}>
          <label className="space-checkbox">
            <input
              type="checkbox"
              checked={confirmedDecision}
              onChange={(e) => {
                setConfirmedDecision(e.currentTarget.checked);
              }}
            />
            <span>Confirmer la décision explicite sur la révision examinée</span>
          </label>
          <select
            aria-label="Verdict de décision mission"
            className="control-input"
            value={decisionVerdict}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "approve" || v === "reject") {
                setDecisionVerdict(v);
              }
            }}
          >
            <option value="approve">Approuver la clôture / révision</option>
            <option value="reject">Refuser et demander correction</option>
          </select>
          <Button
            className="control-button control-button-primary"
            isDisabled={!confirmedDecision}
            onPress={() => {
              void cmd.submit("RecordMissionDecision", {
                projectId: activeProjectId,
                aggregateId: activeMission?.id ?? DEFAULT_AGGREGATE_UUID,
                expectedRevision: activeMission?.revision ?? 1,
                payload: { verdict: decisionVerdict, confirmed_explicitly: confirmedDecision },
              });
            }}
          >
            Confirmer décision mission
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("ReviseMission", {
                projectId: activeProjectId,
                aggregateId: activeMission?.id ?? DEFAULT_AGGREGATE_UUID,
                expectedRevision: activeMission?.revision ?? 1,
                payload: { reason: "Révision explicite depuis Conversations" },
              });
            }}
          >
            Proposer révision mission
          </Button>
        </div>
      </section>

      <CommandFeedbackBox
        state={cmd.state}
        testId="missions-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />

      <ParityOperationDrawer
        spaceId="conversations"
        transport={transport}
        projectId={activeProjectId}
      />
    </section>
  );
}

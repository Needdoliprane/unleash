// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  readNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

type MissionItem = {
  readonly id: string;
  readonly projectId: string;
  readonly title: string;
  readonly state: string;
  readonly revision: number;
  readonly ownerRef: string;
  readonly ownerEpoch: number;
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

type MissionVerdict = "accept" | "rework" | "escalate" | "fail";

function decodeMissions(value: unknown): MissionItem[] {
  return decodeRecordList(value, ["missions", "items"]).flatMap((rec) => {
    const id = readOptionalString(rec, "mission_id");
    if (!id) {
      return [];
    }
    return [
      {
        id,
        projectId: readString(rec, "project_id", ""),
        title: readString(rec, "title", id),
        state: readString(rec, "state", "active"),
        revision: readNumber(rec, "revision", 1),
        ownerRef: readString(rec, "owner_ref", "user"),
        ownerEpoch: readNumber(rec, "owner_epoch", 0),
      },
    ];
  });
}

function decodeConversations(value: unknown): ConversationItem[] {
  return decodeRecordList(value, ["conversations", "items"]).flatMap((rec) => {
    const id = readOptionalString(rec, "conversation_id");
    if (!id) {
      return [];
    }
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
    return [
      {
        id,
        title: readString(rec, "title", "Fil structuré"),
        visibility: readString(rec, "n2_visibility", "visible_sans_lecture_llm"),
        messages,
      },
    ];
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
  const [selectedMissionId, setSelectedMissionId] = useState<string | null>(null);
  const [selectedConversationId, setSelectedConversationId] = useState<string | null>(null);
  const [messageDraft, setMessageDraft] = useState("");
  const [citationRef, setCitationRef] = useState("");
  const [decisionVerdict, setDecisionVerdict] = useState<MissionVerdict>("accept");
  const [decisionReason, setDecisionReason] = useState(
    "Critères vérifiés sur les preuves observées",
  );
  const [confirmedDecision, setConfirmedDecision] = useState(false);

  const projectsDir = useProjectDirectory(transport, null, attempt);
  const req = useMemo<GuiQueryInput>(
    () => ({ project_id: projectsDir.selectedProjectId, payload: {} }),
    [projectsDir.selectedProjectId],
  );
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
  const cmd = useSpaceCommand(transport, () => {
    refresh();
  });

  const missions = useMemo(
    () => (missionsRead.state === "ready" ? missionsRead.data : []),
    [missionsRead],
  );
  const activeMission = useMemo(() => {
    if (selectedMissionId) {
      const match = missions.find((m) => m.id === selectedMissionId);
      if (match) {
        return match;
      }
    }
    return missions[0] ?? null;
  }, [missions, selectedMissionId]);

  const conversations = useMemo(
    () => (conversationsRead.state === "ready" ? conversationsRead.data : []),
    [conversationsRead],
  );
  const activeConversation = useMemo(() => {
    if (selectedConversationId) {
      const match = conversations.find((c) => c.id === selectedConversationId);
      if (match) {
        return match;
      }
    }
    return conversations[0] ?? null;
  }, [conversations, selectedConversationId]);

  const activeProjectId = activeMission?.projectId || projectsDir.selectedProjectId;

  const sendMessage = async (): Promise<void> => {
    const trimmed = messageDraft.trim();
    if (!trimmed || !activeProjectId || !activeConversation) {
      return;
    }
    const ok = await cmd.submit("SendHumanMessage", {
      projectId: activeProjectId,
      aggregateId: activeConversation.id,
      expectedRevision: activeMission?.revision ?? 0,
      payload: {
        body: trimmed,
        citations: citationRef.trim() ? [citationRef.trim()] : [],
      },
    });
    if (ok) {
      setMessageDraft("");
      setCitationRef("");
    }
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
        <div className="header-meta">
          {projectsDir.projects.length > 0 ? (
            <select
              aria-label="Projet actif"
              className="control-input"
              value={projectsDir.selectedProjectId ?? ""}
              onChange={(e) => {
                projectsDir.setSelectedProjectId(e.currentTarget.value);
              }}
            >
              {projectsDir.projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          ) : null}
          <Button className="control-button" onPress={refresh}>
            Actualiser fils et décisions
          </Button>
        </div>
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
            {(items) => (
              <ul className="space-list">
                {items.map((m) => (
                  <li
                    key={m.id}
                    className="space-list-row"
                    data-selected={activeMission?.id === m.id}
                  >
                    <div>
                      <strong>{m.title}</strong>
                      <div className="mono space-muted">
                        rev={String(m.revision)} · {m.id}
                      </div>
                    </div>
                    <div className="header-meta">
                      <span className="badge">{m.state}</span>
                      <Button
                        className="control-button"
                        aria-pressed={activeMission?.id === m.id}
                        onPress={() => {
                          setSelectedMissionId(m.id);
                        }}
                      >
                        Sélectionner
                      </Button>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>

          <h4 className="space-mt-3">Alertes mission</h4>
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
            {(convs) => (
              <ul className="space-list">
                {convs.map((conv) => (
                  <li
                    key={conv.id}
                    className="space-list-row-col"
                    data-selected={activeConversation?.id === conv.id}
                  >
                    <div className="space-list-row">
                      <strong>{conv.title}</strong>
                      <div className="header-meta">
                        <span className="badge">N+2 : {conv.visibility.replaceAll("_", " ")}</span>
                        <Button
                          className="control-button"
                          aria-pressed={activeConversation?.id === conv.id}
                          onPress={() => {
                            setSelectedConversationId(conv.id);
                          }}
                        >
                          Cibler
                        </Button>
                      </div>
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
              void sendMessage();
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
              <Button
                type="submit"
                className="control-button control-button-primary"
                isDisabled={!activeProjectId || !activeConversation || !messageDraft.trim()}
              >
                Envoyer le message (SendHumanMessage)
              </Button>
              {messageDraft.trim().length > 0 ? (
                <span className="badge badge-attention">Brouillon local non enregistré</span>
              ) : null}
            </div>
          </form>
        </section>
      </div>

      <section
        className="space-subcard space-mt-3"
        aria-label="Décisions et approbations"
      >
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

        <div className="space-form-grid">
          <label className="space-field">
            <span>Verdict de décision mission</span>
            <select
              aria-label="Verdict de décision mission"
              className="control-input"
              value={decisionVerdict}
              onChange={(e) => {
                const v = e.currentTarget.value;
                if (v === "accept" || v === "rework" || v === "escalate" || v === "fail") {
                  setDecisionVerdict(v);
                }
              }}
            >
              <option value="accept">accept — Accepter la clôture sur critères</option>
              <option value="rework">rework — Demander une reprise</option>
              <option value="escalate">escalate — Escalader la décision</option>
              <option value="fail">fail — Clore en échec après quiescence</option>
            </select>
          </label>
          <label className="space-field">
            <span>Motif partageable de décision</span>
            <input
              className="control-input"
              value={decisionReason}
              onChange={(e) => {
                setDecisionReason(e.currentTarget.value);
              }}
            />
          </label>
        </div>

        <div className="space-actions space-mt-2">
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
          <Button
            className="control-button control-button-primary"
            isDisabled={
              !activeProjectId ||
              !activeMission ||
              !confirmedDecision ||
              !decisionReason.trim()
            }
            onPress={() => {
              if (!activeProjectId || !activeMission) {
                return;
              }
              void cmd
                .submit("RecordMissionDecision", {
                  projectId: activeProjectId,
                  aggregateId: activeMission.id,
                  expectedRevision: activeMission.revision,
                  payload: {
                    subject_id: activeMission.id,
                    criteria_revision: activeMission.revision,
                    owner_ref: activeMission.ownerRef,
                    owner_epoch: activeMission.ownerEpoch,
                    verdict: decisionVerdict,
                    evidence_bundle_id: null,
                    reviewed_revision: activeMission.revision,
                    reason: decisionReason.trim(),
                    confirmed_explicitly: true,
                  },
                })
                .then((ok) => {
                  if (ok) {
                    setConfirmedDecision(false);
                  }
                });
            }}
          >
            Confirmer décision mission
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProjectId || !activeMission || !decisionReason.trim()}
            onPress={() => {
              if (!activeProjectId || !activeMission) {
                return;
              }
              void cmd.submit("ReviseMission", {
                projectId: activeProjectId,
                aggregateId: activeMission.id,
                expectedRevision: activeMission.revision,
                payload: { reason: decisionReason.trim() },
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
        defaultAggregateId={activeMission?.id ?? null}
      />
    </section>
  );
}

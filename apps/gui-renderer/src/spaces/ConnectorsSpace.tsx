// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  readString,
  useSpaceCommand,
} from "./shared";

type ConnectorRow = {
  readonly id: string;
  readonly provider: string;
  readonly status: string;
  readonly scope: string;
};

type AssignmentRow = {
  readonly id: string;
  readonly root: string;
  readonly accessMode: string;
};

const PROVIDER_DISPLAY: Readonly<Record<string, string>> = {
  google_drive: "Google Drive",
  onedrive: "OneDrive",
  notion: "Notion",
};

function decodeConnectors(value: unknown): ConnectorRow[] {
  return decodeRecordList(value, ["accounts", "connectors", "items"]).map((rec, idx) => ({
    id: readString(rec, "account_id", `acc-${String(idx)}`),
    provider: readString(rec, "provider", "google_drive"),
    status: readString(rec, "status", "pending"),
    scope: readString(rec, "scope", "read_only"),
  }));
}

function decodeAssignments(value: unknown): AssignmentRow[] {
  return decodeRecordList(value, ["assignments", "items"]).map((rec, idx) => ({
    id: readString(rec, "assignment_id", `asg-${String(idx)}`),
    root: readString(rec, "root", "/"),
    accessMode: readString(rec, "access_mode", "read_only"),
  }));
}

function statusBadgeClass(status: string): string {
  if (status === "connected") {
    return "badge badge-success";
  }
  if (status === "user_action_required" || status === "pending") {
    return "badge badge-attention";
  }
  return "badge badge-danger";
}

export function ConnectorsSpace({
  transport,
  projectId = DEFAULT_PROJECT_UUID,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [selectedProvider, setSelectedProvider] = useState<"google_drive" | "onedrive" | "notion">(
    "google_drive",
  );
  const [clientProfile, setClientProfile] = useState<"ovpt_official" | "bring_your_own">(
    "ovpt_official",
  );
  const [allowedRoot, setAllowedRoot] = useState("/Specs");

  const accountReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const assignReq = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: {} }),
    [projectId],
  );

  const accountsRead = useIpcRead(
    transport,
    "ListConnectorAccounts",
    accountReq,
    decodeConnectors,
    attempt,
  );
  const assignmentsRead = useIpcRead(
    transport,
    "ListAssignments",
    assignReq,
    decodeAssignments,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

  const firstAccount =
    accountsRead.state === "ready" && accountsRead.data[0] ? accountsRead.data[0] : null;

  return (
    <section className="panel-card space-panel" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2 id={headingId} className="panel-title">
            Connecteurs documentaires &amp; OAuth PKCE
          </h2>
          <p className="space-subtitle">
            Google Drive, OneDrive et Notion via flux OAuth PKCE (navigateur externe, aucun secret
            dans la WebView), portées autorisées et synchronisation delta.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser connecteurs
        </Button>
      </div>

      <div className="space-grid">
        <section className="space-subcard" aria-label="Comptes connectés et état OAuth PKCE">
          <h3>Comptes documentaires (OAuth PKCE)</h3>
          <QueryStateView
            reading={accountsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun compte documentaire connecté."
            onRetry={refresh}
          >
            {(accounts) => (
              <ul className="space-list">
                {accounts.map((acc) => (
                  <li key={acc.id} className="space-list-row">
                    <div>
                      <strong>{PROVIDER_DISPLAY[acc.provider] ?? acc.provider}</strong>
                      <div className="mono space-muted">
                        scope={acc.scope} · {acc.id}
                      </div>
                    </div>
                    <span className={statusBadgeClass(acc.status)}>{acc.status}</span>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
        </section>

        <section className="space-subcard" aria-label="Portées, racines et provenance">
          <h3>Portées, racines autorisées &amp; provenance</h3>
          <QueryStateView
            reading={assignmentsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune racine documentaire assignée à ce projet."
            onRetry={refresh}
          >
            {(assignments) => (
              <ul className="space-list">
                {assignments.map((asg) => (
                  <li key={asg.id} className="space-list-row">
                    <strong className="mono">{asg.root}</strong>
                    <span className="badge">{asg.accessMode}</span>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
        </section>
      </div>

      <div className="space-inline-form" style={{ marginTop: "12px" }}>
        <label className="space-field">
          <span>Fournisseur documentaire</span>
          <select
            className="control-input"
            value={selectedProvider}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "google_drive" || v === "onedrive" || v === "notion") {
                setSelectedProvider(v);
              }
            }}
          >
            <option value="google_drive">Google Drive</option>
            <option value="onedrive">OneDrive</option>
            <option value="notion">Notion</option>
          </select>
        </label>
        <label className="space-field">
          <span>Profil client OAuth</span>
          <select
            className="control-input"
            value={clientProfile}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "ovpt_official" || v === "bring_your_own") {
                setClientProfile(v);
              }
            }}
          >
            <option value="ovpt_official">ovpt_official</option>
            <option value="bring_your_own">bring_your_own (BeginSecretImport)</option>
          </select>
        </label>
        <label className="space-field">
          <span>Racine autorisée (scope)</span>
          <input
            className="control-input mono"
            value={allowedRoot}
            onChange={(e) => {
              setAllowedRoot(e.currentTarget.value);
            }}
          />
        </label>
      </div>

      <div className="space-actions" style={{ marginTop: "8px" }}>
        <Button
          className="control-button control-button-primary"
          onPress={() => {
            void cmd.submit("ConnectAccount", {
              projectId: null,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: { provider: selectedProvider, client_profile: clientProfile, pkce: true },
            });
          }}
        >
          Connecter compte OAuth PKCE (ConnectAccount)
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("TestConnectorAccount", {
              projectId: null,
              aggregateId: firstAccount?.id ?? DEFAULT_AGGREGATE_UUID,
              expectedRevision: 1,
              payload: { bounded_check: true },
            });
          }}
        >
          Tester connexion bornée
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("AssignDocumentScope", {
              projectId,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: { root: allowedRoot, access_mode: "read_only" },
            });
          }}
        >
          Assigner racine autorisée
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("RefreshResource", {
              projectId,
              aggregateId: firstAccount?.id ?? DEFAULT_AGGREGATE_UUID,
              expectedRevision: 1,
              payload: { mode: "delta_sync" },
            });
          }}
        >
          Synchronisation delta (RefreshResource)
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("DisconnectAccount", {
              projectId: null,
              aggregateId: firstAccount?.id ?? DEFAULT_AGGREGATE_UUID,
              expectedRevision: 1,
              payload: { revocation: "local_only" },
            });
          }}
        >
          Déconnecter localement
        </Button>
      </div>

      <CommandFeedbackBox
        state={cmd.state}
        testId="connectors-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />

      <ParityOperationDrawer spaceId="settings" transport={transport} projectId={projectId} />
    </section>
  );
}

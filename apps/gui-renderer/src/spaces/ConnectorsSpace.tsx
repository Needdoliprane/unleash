// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asRecord,
  decodeRecordList,
  decodeSecretRefs,
  isValidUuid,
  readNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

type ConnectorRow = {
  readonly id: string;
  readonly provider: string;
  readonly status: string;
  readonly clientProfile: string;
  readonly secretRefId: string | null;
  readonly consentedScopes: readonly string[];
  readonly revision: number;
};

type AssignmentRow = {
  readonly id: string;
  readonly root: string;
  readonly accessMode: string;
};

type AccountConnectionStatusView = {
  readonly connectionId: string;
  readonly state: string;
  readonly consentUrl: string | null;
  readonly errorMessage: string | null;
};

const PROVIDER_DISPLAY: Readonly<Record<string, string>> = {
  google_drive: "Google Drive",
  onedrive: "OneDrive",
  notion: "Notion",
};

function decodeConnectors(value: unknown): ConnectorRow[] {
  return decodeRecordList(value, ["accounts", "connectors", "items"]).flatMap((rec) => {
    const id = readOptionalString(rec, "account_id");
    if (!id) {
      return [];
    }
    const rawScopes = Array.isArray(rec.consented_scopes)
      ? rec.consented_scopes.filter((s): s is string => typeof s === "string" && s.length > 0)
      : [];
    const fallbackScope = readOptionalString(rec, "scope");
    const consentedScopes = rawScopes.length > 0 ? rawScopes : fallbackScope ? [fallbackScope] : [];
    return [
      {
        id,
        provider: readString(rec, "provider", "google_drive"),
        status: readString(rec, "status", "pending"),
        clientProfile: readString(rec, "client_profile", "ovpt_official"),
        secretRefId: readOptionalString(rec, "secret_ref_id"),
        consentedScopes,
        revision: readNumber(rec, "revision", 1),
      },
    ];
  });
}

function decodeAssignments(value: unknown): AssignmentRow[] {
  return decodeRecordList(value, ["assignments", "items"]).map((rec, idx) => ({
    id: readString(rec, "assignment_id", `asg-${String(idx)}`),
    root: readString(rec, "root", "/"),
    accessMode: readString(rec, "access_mode", "read_only"),
  }));
}

function decodeAccountConnection(value: unknown): AccountConnectionStatusView {
  const rec = asRecord(value);
  return {
    connectionId: readString(rec, "connection_id", ""),
    state: readString(rec, "state", "pending"),
    consentUrl: readOptionalString(rec, "consent_url") ?? readOptionalString(rec, "authorize_url"),
    errorMessage: readOptionalString(rec, "error_message") ?? readOptionalString(rec, "reason"),
  };
}

function statusBadgeClass(status: string): string {
  if (status === "connected" || status === "active") {
    return "badge badge-success";
  }
  if (
    status === "user_action_required" ||
    status === "pending" ||
    status === "auth_required" ||
    status === "access_unverified"
  ) {
    return "badge badge-attention";
  }
  return "badge badge-danger";
}

function formatConnectorStatusLabel(status: string, consentedScopes: readonly string[]): string {
  if (status === "active" || status === "connected") {
    const hasWrite = consentedScopes.some((s) => s.toLowerCase().includes("write"));
    return hasWrite ? "Actif · lecture et écriture" : "Actif · lecture";
  }
  return status;
}

export function ConnectorsSpace({
  transport,
  projectId,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [selectedAccountId, setSelectedAccountId] = useState<string | null>(null);
  const [selectedProvider, setSelectedProvider] = useState<"google_drive" | "onedrive" | "notion">(
    "google_drive",
  );
  const [notionAuthMode, setNotionAuthMode] = useState<"secret_ref" | "oauth_pkce">("secret_ref");
  const [clientProfile, setClientProfile] = useState<"ovpt_official" | "bring_your_own">(
    "ovpt_official",
  );
  const [profileRefInput, setProfileRefInput] = useState("");
  const [selectedSecretRefId, setSelectedSecretRefId] = useState("");
  const [requestedScopesInput, setRequestedScopesInput] = useState("");
  const [allowedRoot, setAllowedRoot] = useState("/Specs");
  const [lastConnectionId, setLastConnectionId] = useState<string | null>(null);

  const projectsDir = useProjectDirectory(transport, projectId, attempt, projectId === undefined);
  const activeProject = projectId ?? projectsDir.selectedProjectId;
  const activeProjectObj =
    projectsDir.projects.find((p) => p.id === activeProject) ?? projectsDir.selectedProject;

  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const assignReq = useMemo<GuiQueryInput | null>(
    () => (activeProject ? { project_id: activeProject, payload: {} } : null),
    [activeProject],
  );
  const connectionReq = useMemo<GuiQueryInput | null>(
    () =>
      lastConnectionId ? { project_id: null, payload: { connection_id: lastConnectionId } } : null,
    [lastConnectionId],
  );

  const accountsRead = useIpcRead(
    transport,
    "ListConnectorAccounts",
    emptyReq,
    decodeConnectors,
    attempt,
  );
  const secretRefsRead = useIpcRead(
    transport,
    "GetSecretReferenceStatus",
    emptyReq,
    decodeSecretRefs,
    attempt,
  );
  const assignmentsRead = useIpcRead(
    transport,
    "ListAssignments",
    assignReq,
    decodeAssignments,
    attempt,
  );
  const connectionRead = useIpcRead(
    transport,
    "GetAccountConnection",
    connectionReq,
    decodeAccountConnection,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (op, receipt) => {
    if (op === "ConnectAccount" && receipt.aggregate_id) {
      setLastConnectionId(`conn-${receipt.aggregate_id}`);
    } else if (op === "CancelAccountConnection") {
      setLastConnectionId(null);
    }
    refresh();
  });

  const accounts = useMemo(
    () => (accountsRead.state === "ready" ? accountsRead.data : []),
    [accountsRead],
  );
  const secretRefs = useMemo(
    () => (secretRefsRead.state === "ready" ? secretRefsRead.data : []),
    [secretRefsRead],
  );
  const connectorSecretRefs = useMemo(
    () =>
      secretRefs.filter(
        (ref) =>
          ref.status === "active" &&
          ref.namespace === "connectors" &&
          ref.purpose === "connector_auth" &&
          ref.targetKind === "connector",
      ),
    [secretRefs],
  );
  const effectiveSecretRef = useMemo(() => {
    if (
      selectedSecretRefId &&
      connectorSecretRefs.some((ref) => ref.refId === selectedSecretRefId)
    ) {
      return selectedSecretRefId;
    }
    return connectorSecretRefs[0]?.refId ?? "";
  }, [connectorSecretRefs, selectedSecretRefId]);
  const selectedConnectorRef = useMemo(
    () => connectorSecretRefs.find((ref) => ref.refId === effectiveSecretRef) ?? null,
    [connectorSecretRefs, effectiveSecretRef],
  );

  const selectedAccount = useMemo(() => {
    if (selectedAccountId) {
      const found = accounts.find((acc) => acc.id === selectedAccountId);
      if (found) {
        return found;
      }
    }
    return accounts[0] ?? null;
  }, [accounts, selectedAccountId]);

  const boundNotionTargetId =
    selectedConnectorRef?.targetId && isValidUuid(selectedConnectorRef.targetId)
      ? selectedConnectorRef.targetId.trim()
      : selectedConnectorRef &&
          !selectedConnectorRef.targetId &&
          selectedAccount &&
          isValidUuid(selectedAccount.id)
        ? selectedAccount.id
        : null;
  const matchingNotionAccount = boundNotionTargetId
    ? (accounts.find((acc) => acc.id === boundNotionTargetId) ?? null)
    : null;

  const useSecretRefFlow = selectedProvider === "notion" && notionAuthMode === "secret_ref";

  return (
    <section className="panel-card space-panel" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2 id={headingId} className="panel-title">
            Connecteurs documentaires, OAuth PKCE &amp; Références de secrets
          </h2>
          <p className="space-subtitle">
            Google Drive, OneDrive (OAuth PKCE navigateur externe) et Notion (référence de jeton OS
            ou OAuth PKCE), portées consenties et synchronisation delta sans secret dans la WebView.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser connecteurs
        </Button>
      </div>

      <div className="space-grid">
        <section
          className="space-subcard"
          aria-label="Comptes documentaires — Comptes connectés et portées"
        >
          <h3>Comptes documentaires connectés</h3>
          <QueryStateView
            reading={accountsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun compte documentaire connecté."
            onRetry={refresh}
          >
            {(items) => (
              <ul className="space-list">
                {items.map((acc) => (
                  <li
                    key={acc.id}
                    className="space-list-row"
                    data-selected={selectedAccount?.id === acc.id}
                  >
                    <div>
                      <strong>{PROVIDER_DISPLAY[acc.provider] ?? acc.provider}</strong>
                      <div className="mono space-muted">
                        profil={acc.clientProfile}
                        {acc.secretRefId ? ` · secret=${acc.secretRefId}` : ""} · {acc.id}
                      </div>
                      <div className="mono space-muted">
                        portées :{" "}
                        {acc.consentedScopes.length > 0
                          ? acc.consentedScopes.join(", ")
                          : "aucune portée consentie"}
                      </div>
                    </div>
                    <div className="header-meta">
                      <span className={statusBadgeClass(acc.status)}>
                        {formatConnectorStatusLabel(acc.status, acc.consentedScopes)}
                      </span>
                      <Button
                        className="control-button"
                        aria-pressed={selectedAccount?.id === acc.id}
                        onPress={() => {
                          setSelectedAccountId(acc.id);
                        }}
                      >
                        Cibler
                      </Button>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>

          {lastConnectionId ? (
            <div
              className="space-receipt-card space-mt-2"
              aria-label="Tentative d'authentification"
            >
              <div className="header-meta">
                <strong>Tentative d&apos;authentification</strong>
                <span className="mono">{lastConnectionId}</span>
                {connectionRead.state === "ready" ? (
                  <span className={statusBadgeClass(connectionRead.data.state)}>
                    {connectionRead.data.state}
                  </span>
                ) : connectionRead.state === "error" ? (
                  <span className="badge badge-danger">Statut tentative indisponible</span>
                ) : (
                  <span className="badge">Vérification…</span>
                )}
              </div>
              {connectionRead.state === "ready" && connectionRead.data.errorMessage ? (
                <p className="space-muted space-mt-1">{connectionRead.data.errorMessage}</p>
              ) : null}
              <Button
                className="control-button space-mt-1"
                onPress={() => {
                  const targetAgg = lastConnectionId.replace(/^conn-/, "");
                  if (!isValidUuid(targetAgg)) {
                    return;
                  }
                  void cmd.submit("CancelAccountConnection", {
                    projectId: null,
                    aggregateId: targetAgg,
                    expectedRevision: 0,
                    payload: {
                      connection_id: lastConnectionId,
                      reason: "Annulation demandée depuis Settings",
                    },
                  });
                }}
              >
                Annuler tentative (CancelAccountConnection)
              </Button>
            </div>
          ) : null}
        </section>

        <section className="space-subcard" aria-label="Portées, racines et provenance">
          <h3>
            Portées &amp; racines —{" "}
            {activeProjectObj
              ? `${activeProjectObj.name} (${activeProjectObj.id})`
              : (activeProject ?? "aucun projet")}
          </h3>
          {!activeProject ? (
            <p className="space-empty-note">Sélectionnez un projet pour consulter ses portées.</p>
          ) : (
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
          )}
        </section>
      </div>

      <div className="space-inline-form">
        {projectsDir.projects.length > 0 ? (
          <label className="space-field">
            <span>Projet cible des portées</span>
            <select
              aria-label="Projet cible des portées"
              className="control-input mono"
              value={activeProject ?? ""}
              onChange={(e) => {
                projectsDir.setSelectedProjectId(e.currentTarget.value);
              }}
            >
              {projectsDir.projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name} ({p.id})
                </option>
              ))}
            </select>
          </label>
        ) : null}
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

        {selectedProvider === "notion" ? (
          <label className="space-field">
            <span>Mode d&apos;authentification Notion</span>
            <select
              className="control-input"
              value={notionAuthMode}
              onChange={(e) => {
                const v = e.currentTarget.value;
                if (v === "secret_ref" || v === "oauth_pkce") {
                  setNotionAuthMode(v);
                }
              }}
            >
              <option value="secret_ref">Référence de secret OS (recommandé Notion)</option>
              <option value="oauth_pkce">OAuth PKCE</option>
            </select>
          </label>
        ) : null}

        {useSecretRefFlow ? (
          <label className="space-field">
            <span>Référence secret (Notion)</span>
            <select
              className="control-input mono"
              value={effectiveSecretRef}
              onChange={(e) => {
                setSelectedSecretRefId(e.currentTarget.value);
              }}
            >
              <option value="">
                {connectorSecretRefs.length === 0
                  ? "— Aucune référence connector_auth active —"
                  : "— Choisir une référence de secret —"}
              </option>
              {connectorSecretRefs.map((ref) => (
                <option key={ref.refId} value={ref.refId}>
                  {ref.refId} ({ref.status}
                  {ref.targetId ? ` · cible ${ref.targetId}` : ""})
                </option>
              ))}
            </select>
          </label>
        ) : (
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
        )}

        {!useSecretRefFlow && clientProfile === "bring_your_own" ? (
          <label className="space-field">
            <span>Référence profil client (profile_ref)</span>
            <input
              className="control-input mono"
              value={profileRefInput}
              placeholder="ex : client.byo.1"
              onChange={(e) => {
                setProfileRefInput(e.currentTarget.value);
              }}
            />
          </label>
        ) : null}

        <label className="space-field">
          <span>Portées demandées (séparées par virgule)</span>
          <input
            className="control-input mono"
            value={requestedScopesInput}
            placeholder="ex : read:metadata, read:content"
            onChange={(e) => {
              setRequestedScopesInput(e.currentTarget.value);
            }}
          />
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

      <div className="space-actions space-mt-2">
        {useSecretRefFlow ? (
          <Button
            className="control-button control-button-primary"
            isDisabled={!selectedConnectorRef || !boundNotionTargetId}
            onPress={() => {
              if (!selectedConnectorRef || !boundNotionTargetId) {
                return;
              }
              const scopes = requestedScopesInput
                .split(",")
                .map((s) => s.trim())
                .filter((s) => s.length > 0);
              void cmd.submit("ConnectAccount", {
                projectId: null,
                aggregateId: boundNotionTargetId,
                expectedRevision: matchingNotionAccount ? matchingNotionAccount.revision : 0,
                payload: {
                  provider: "notion",
                  auth_mode: "secret_ref",
                  client_profile: "internal_token",
                  secret_ref_id: selectedConnectorRef.refId,
                  ...(matchingNotionAccount ? { account_id: matchingNotionAccount.id } : {}),
                  ...(scopes.length > 0 ? { requested_scopes: scopes } : {}),
                },
              });
            }}
          >
            Connecter avec référence de secret (ConnectAccount)
          </Button>
        ) : (
          <Button
            className="control-button control-button-primary"
            isDisabled={clientProfile === "bring_your_own" && profileRefInput.trim().length === 0}
            onPress={() => {
              const scopes = requestedScopesInput
                .split(",")
                .map((s) => s.trim())
                .filter((s) => s.length > 0);
              void cmd.submit("ConnectAccount", {
                projectId: null,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  provider: selectedProvider,
                  auth_mode: "oauth_pkce",
                  client_profile: clientProfile,
                  pkce: true,
                  ...(clientProfile === "bring_your_own" && profileRefInput.trim()
                    ? { profile_ref: profileRefInput.trim() }
                    : {}),
                  ...(scopes.length > 0 ? { requested_scopes: scopes } : {}),
                },
              });
            }}
          >
            Connecter compte OAuth PKCE (ConnectAccount)
          </Button>
        )}
        <Button
          className="control-button"
          isDisabled={!selectedAccount}
          onPress={() => {
            if (!selectedAccount) {
              return;
            }
            void cmd.submit("TestConnectorAccount", {
              projectId: null,
              aggregateId: selectedAccount.id,
              expectedRevision: selectedAccount.revision,
              payload: { bounded_check: true },
            });
          }}
        >
          Tester connexion bornée
        </Button>
        <Button
          className="control-button"
          isDisabled={!activeProject || !allowedRoot.trim()}
          onPress={() => {
            if (!activeProject || !allowedRoot.trim()) {
              return;
            }
            void cmd.submit("AssignDocumentScope", {
              projectId: activeProject,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: { root: allowedRoot.trim(), access_mode: "read_only" },
            });
          }}
        >
          Assigner racine autorisée
        </Button>
        <Button
          className="control-button"
          isDisabled={!activeProject || !selectedAccount}
          onPress={() => {
            if (!activeProject || !selectedAccount) {
              return;
            }
            void cmd.submit("RefreshResource", {
              projectId: activeProject,
              aggregateId: selectedAccount.id,
              expectedRevision: selectedAccount.revision,
              payload: { mode: "delta_sync" },
            });
          }}
        >
          Synchronisation delta (RefreshResource)
        </Button>
        <Button
          className="control-button"
          isDisabled={!selectedAccount}
          onPress={() => {
            if (!selectedAccount) {
              return;
            }
            void cmd.submit("DisconnectAccount", {
              projectId: null,
              aggregateId: selectedAccount.id,
              expectedRevision: selectedAccount.revision,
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

      <ParityOperationDrawer
        spaceId="settings"
        transport={transport}
        projectId={activeProject}
        defaultAggregateId={selectedAccount?.id ?? null}
      />
    </section>
  );
}

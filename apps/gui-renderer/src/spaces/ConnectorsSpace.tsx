// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import "./explorationV2.css";
import {
  ConnectorSetup,
  connectorProviderLabel,
  scopeLabels as permissionLabels,
  type ConnectorAccount,
} from "./ConnectorSetup";
import {
  CatalogDetails,
  CatalogHeader,
  CatalogMeta,
  CatalogStatus,
  CatalogSteps,
} from "./catalogPresentation";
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

const states: Readonly<Record<string, string>> = {
  connected: "Connecté",
  active: "Actif",
  user_action_required: "Autorisation attendue",
  pending: "En attente",
  auth_required: "Autorisation à renouveler",
  access_unverified: "Accès à vérifier",
  disconnected: "Déconnecté",
  canceled: "Annulé",
  failed: "Échec",
};

const readScopes = new Set([
  "read:metadata",
  "read:content",
  "https://www.googleapis.com/auth/drive.readonly",
  "drive.readonly",
  "https://www.googleapis.com/auth/drive.metadata.readonly",
  "Files.Read",
  "Files.Read.All",
  "https://www.googleapis.com/auth/drive.file",
  "Files.ReadWrite",
  "Files.ReadWrite.All",
]);
const writeScopes = new Set([
  "write:content",
  "https://www.googleapis.com/auth/drive.file",
  "Files.ReadWrite",
  "Files.ReadWrite.All",
]);

function decodeConnectors(value: unknown): ConnectorAccount[] {
  return decodeRecordList(value, ["accounts", "connectors", "items"]).flatMap((record) => {
    const id = readOptionalString(record, "account_id");
    if (!id) return [];
    const rawScopes = Array.isArray(record.consented_scopes)
      ? record.consented_scopes.filter(
          (item): item is string => typeof item === "string" && item.length > 0,
        )
      : [];
    const scope = readOptionalString(record, "scope");
    return [
      {
        id,
        provider: readString(record, "provider", "unknown"),
        status: readString(record, "status", "unknown"),
        clientProfile: readString(record, "client_profile", "unknown"),
        profileRef: readOptionalString(record, "profile_ref"),
        secretRefId: readOptionalString(record, "secret_ref_id"),
        consentedScopes: rawScopes.length > 0 ? rawScopes : scope ? [scope] : [],
        revision: readNumber(record, "revision", 1),
      },
    ];
  });
}

function decodeAssignments(value: unknown) {
  return decodeRecordList(value, ["assignments", "items"]).map((record, index) => ({
    id: readString(record, "assignment_id", String(index)),
    root: readString(record, "root", "/"),
    mode: readString(record, "access_mode", "unknown"),
  }));
}

function decodeConnection(value: unknown) {
  const record = asRecord(value);
  return {
    state: readString(record, "state", "unknown"),
    message: readOptionalString(record, "error_message") ?? readOptionalString(record, "reason"),
  };
}

function ConnectionStatus({ status, scopes = [] }: { status: string; scopes?: readonly string[] }) {
  if (status === "active" || status === "connected") {
    const canRead = scopes.some((scope) => readScopes.has(scope));
    const canWrite = scopes.some((scope) => writeScopes.has(scope));
    const access = canWrite
      ? canRead
        ? " · lecture et écriture"
        : " · écriture"
      : canRead
        ? " · lecture"
        : "";
    return <CatalogStatus label={`${states[status] ?? status}${access}`} tone="success" />;
  }
  return (
    <CatalogStatus
      label={states[status] ?? "État non renseigné"}
      tone={status === "failed" ? "danger" : "attention"}
    />
  );
}

export function ConnectorsSpace({
  transport,
  projectId,
  projectName: explicitProjectName = null,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
  projectName?: string | null;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [selectedAccountId, setSelectedAccountId] = useState<string | null>(null);
  const [allowedRoot, setAllowedRoot] = useState("");
  const [connectionId, setConnectionId] = useState<string | null>(null);
  const projectsDir = useProjectDirectory(transport, projectId, attempt, projectId === undefined);
  const activeProject = projectId ?? projectsDir.selectedProjectId;
  const projectName = explicitProjectName ?? projectsDir.selectedProject?.name ?? null;

  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const assignReq = useMemo<GuiQueryInput | null>(
    () => (activeProject ? { project_id: activeProject, payload: {} } : null),
    [activeProject],
  );
  const connectionReq = useMemo<GuiQueryInput | null>(
    () => (connectionId ? { project_id: null, payload: { connection_id: connectionId } } : null),
    [connectionId],
  );

  const accountsRead = useIpcRead(
    transport,
    "ListConnectorAccounts",
    emptyReq,
    decodeConnectors,
    attempt,
  );
  const refsRead = useIpcRead(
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
  const connection = useIpcRead(
    transport,
    "GetAccountConnection",
    connectionReq,
    decodeConnection,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((number) => number + 1);
  }, []);
  const command = useSpaceCommand(transport, (operation, receipt) => {
    if (operation === "ConnectAccount") setConnectionId(`conn-${receipt.aggregate_id}`);
    if (operation === "CancelAccountConnection") setConnectionId(null);
    refresh();
  });
  const busy = command.state.kind === "submitting";
  const accounts =
    accountsRead.state === "ready" ? accountsRead.data : (accountsRead.previousData ?? []);
  const selectedAccount =
    accounts.find((account) => account.id === selectedAccountId) ?? accounts[0] ?? null;
  const refs = refsRead.state === "ready" ? refsRead.data : [];
  const assignments = assignmentsRead.state === "ready" ? assignmentsRead.data : [];
  const validAccountTarget = selectedAccount && accountsRead.state === "ready" && !busy;
  const selectedName = selectedAccount
    ? connectorProviderLabel(selectedAccount.provider)
    : "Compte documentaire";

  return (
    <section className="catalog-page exploration-page connectors-page" aria-labelledby={headingId}>
      <CatalogHeader
        id={headingId}
        title="Connecteurs"
        description="Reliez vos documents à Unleash et choisissez les dossiers du projet."
        actions={
          <Button className="control-button" onPress={refresh}>
            Actualiser les comptes
          </Button>
        }
      />
      <div className="catalog-layout">
        <section className="catalog-pane" aria-label="Comptes documentaires connectés">
          <h3>Comptes connectés</h3>
          <ConnectorSetup
            accounts={accounts}
            selectedAccount={selectedAccount}
            refs={refs}
            command={command}
          />
          <QueryStateView
            reading={accountsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun compte connecté. Ajoutez Google Drive, OneDrive ou Notion."
            loadingLabel="Chargement des comptes…"
            errorLabel="Impossible de charger les comptes."
            onRetry={refresh}
          >
            {(items) => (
              <ul className="exploration-cards">
                {items.map((account) => (
                  <li key={account.id} className="exploration-card">
                    <Button
                      className="catalog-row"
                      aria-pressed={selectedAccount?.id === account.id}
                      onPress={() => {
                        setSelectedAccountId(account.id);
                      }}
                    >
                      <strong>{connectorProviderLabel(account.provider)}</strong>
                      <ConnectionStatus status={account.status} scopes={account.consentedScopes} />
                    </Button>
                    {account.consentedScopes.length > 0 ? (
                      <ul className="exploration-permissions" aria-label="Autorisations accordées">
                        {[
                          ...new Set(
                            account.consentedScopes.map(
                              (scope) =>
                                permissionLabels[scope] ?? "Autorisation spécifique au fournisseur",
                            ),
                          ),
                        ].map((label) => (
                          <li key={label}>{label}</li>
                        ))}
                      </ul>
                    ) : (
                      <p className="catalog-caption">Autorisations accordées non renseignées.</p>
                    )}
                    <CatalogDetails title="Détails techniques du compte">
                      <CatalogMeta
                        rows={[
                          ["Identifiant", account.id],
                          ["État", account.status],
                          ["Profil client", account.clientProfile],
                          ["Référence du profil", account.profileRef],
                          ["Référence de secret", account.secretRefId],
                          [
                            "Autorisations consenties",
                            account.consentedScopes.join(", ") || "Aucune",
                          ],
                          ["Révision", account.revision],
                        ]}
                      />
                    </CatalogDetails>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
          {connectionId ? (
            <section className="catalog-stack" aria-label="Connexion en cours">
              <h4>Suivi de la connexion</h4>
              <QueryStateView
                reading={connection}
                emptyCheck={() => false}
                emptyLabel=""
                loadingLabel="Lecture de l’état de la connexion…"
                errorLabel="Statut de la connexion indisponible."
                onRetry={refresh}
              >
                {(data) => (
                  <>
                    <ConnectionStatus status={data.state} />
                    {data.message ? <p>{data.message}</p> : null}
                  </>
                )}
              </QueryStateView>
              <div className="space-actions">
                <Button
                  className="control-button"
                  isDisabled={readOnlySession || busy}
                  onPress={() => {
                    if (readOnlySession) return;
                    const aggregateId = connectionId.replace(/^conn-/, "");
                    if (!isValidUuid(aggregateId)) return;
                    void command.submit("CancelAccountConnection", {
                      projectId: null,
                      aggregateId,
                      payload: {
                        connection_id: connectionId,
                        reason: "Annulation depuis les connecteurs",
                      },
                    });
                  }}
                >
                  Annuler la tentative
                </Button>
              </div>
            </section>
          ) : null}
          {selectedAccount ? (
            <section className="catalog-stack" aria-label={`Actions pour ${selectedName}`}>
              <div className="space-actions">
                <Button
                  className="control-button"
                  isDisabled={readOnlySession || !validAccountTarget}
                  onPress={() => {
                    if (readOnlySession) return;
                    void command.submit("TestConnectorAccount", {
                      projectId: null,
                      aggregateId: selectedAccount.id,
                      expectedRevision: selectedAccount.revision,
                      payload: { bounded_check: true },
                    });
                  }}
                >
                  Vérifier la connexion
                </Button>
                <Button
                  className="control-button"
                  isDisabled={readOnlySession || !validAccountTarget || !activeProject}
                  onPress={() => {
                    if (readOnlySession) return;
                    void command.submit("RefreshResource", {
                      projectId: activeProject,
                      aggregateId: selectedAccount.id,
                      expectedRevision: selectedAccount.revision,
                      payload: { mode: "delta_sync" },
                    });
                  }}
                >
                  Synchroniser les documents
                </Button>
              </div>
              <CatalogDetails title={`Déconnecter ${selectedName}`}>
                <p className="catalog-caption">
                  Retirer ce compte de cette installation d’Unleash.
                </p>
                <div className="space-actions">
                  <Button
                    className="control-button"
                    isDisabled={readOnlySession || !validAccountTarget}
                    onPress={() => {
                      if (readOnlySession) return;
                      void command.submit("DisconnectAccount", {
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
              </CatalogDetails>
            </section>
          ) : null}
        </section>

        <section className="catalog-pane" aria-label="Dossiers autorisés">
          <h3>Dossiers du projet</h3>
          {!projectsDir.isGlobal && projectId === undefined && projectsDir.projects.length > 1 ? (
            <SmartField
              label="Projet cible des portées"
              options={projectsDir.projects.map((project) => ({
                value: project.id,
                label: project.name,
                keywords: [project.id],
              }))}
              value={activeProject ?? ""}
              onValueChange={(id) => {
                setAllowedRoot("");
                projectsDir.setSelectedProjectId(id || null);
              }}
            />
          ) : null}
          {activeProject ? (
            <>
              <CatalogSteps
                label="Source et périmètre de synchronisation"
                labels={[
                  selectedAccount ? selectedName : "Compte",
                  projectName ?? "Projet actif",
                  "Dossiers autorisés",
                ]}
              />
              <QueryStateView
                reading={assignmentsRead}
                emptyCheck={(items) => items.length === 0}
                emptyLabel="Aucun dossier autorisé pour ce projet."
                loadingLabel="Chargement des dossiers…"
                errorLabel="Impossible de lire les dossiers autorisés."
                onRetry={refresh}
              >
                {(items) => (
                  <ul className="catalog-list">
                    {items.map((item) => (
                      <li key={item.id} className="catalog-row">
                        <strong>{item.root}</strong>
                        <CatalogStatus
                          label={
                            item.mode === "read_only"
                              ? "Lecture seule"
                              : item.mode === "read_write"
                                ? "Lecture et écriture"
                                : "Accès non renseigné"
                          }
                        />
                      </li>
                    ))}
                  </ul>
                )}
              </QueryStateView>
              <CatalogDetails title="Autoriser un dossier en lecture">
                <SmartField
                  label="Dossier à autoriser"
                  placeholder="Chemin exact du dossier dans le service"
                  options={[...new Set(assignments.map((item) => item.root))].map((root) => ({
                    value: root,
                    label: root,
                  }))}
                  value={allowedRoot}
                  onValueChange={setAllowedRoot}
                  allowCustomValue
                />
                <div className="space-actions">
                  <Button
                    className="control-button"
                    isDisabled={readOnlySession || busy || !allowedRoot.trim()}
                    onPress={() => {
                      if (readOnlySession) return;
                      void command.submit("AssignDocumentScope", {
                        projectId: activeProject,
                        payload: { root: allowedRoot.trim(), access_mode: "read_only" },
                      });
                    }}
                  >
                    Autoriser ce dossier
                  </Button>
                </div>
              </CatalogDetails>
            </>
          ) : (
            <p className="catalog-empty">
              Sélectionnez un projet pour consulter ses dossiers autorisés.
            </p>
          )}
        </section>
      </div>
      <CommandFeedbackBox
        state={command.state}
        testId="connectors-command-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
      <ParityOperationDrawer
        spaceId="settings"
        groupFilter={["PAR-SETTINGS-02"]}
        transport={transport}
        projectId={activeProject}
        defaultAggregateId={selectedAccount?.id ?? null}
      />
    </section>
  );
}

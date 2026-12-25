// SPDX-License-Identifier: Apache-2.0

import { useCallback, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { Lock } from "lucide-react";
import { SmartField } from "../../components/SmartField";
import { FilterableSelect } from "../../components/ui/FilterableSelect";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { newUuid } from "../../ipc/uuid";
import {
  CommandFeedbackBox,
  QueryStateView,
  decodeSecretRefs,
  decodeRecordList,
  extractErrorDetails,
  formatEnumLabel,
  isValidUuid,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "../shared";

function decodeConnectorTargets(value: unknown) {
  return decodeRecordList(value, ["accounts", "connectors", "items"]).flatMap((record) => {
    const id = readOptionalString(record, "account_id");
    return id && record.provider === "notion"
      ? [
          {
            id,
            label: readString(record, "display_name", "Compte Notion"),
            status: readString(record, "status", ""),
          },
        ]
      : [];
  });
}

export function NativeSecretsSettings({ transport }: { transport: TransportAdapter }) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const managedModelsOnly = !runtime.allowLocalApiKeys;
  const isRemoteWebWithoutNativeVault =
    managedModelsOnly || (runtime.runtimeMode === "web" && !transport.completeNativeSecretImport);
  const [attempt, setAttempt] = useState(0);
  const [targetPreset, setTargetPreset] = useState<"native_os_prompt" | "connector">(
    "native_os_prompt",
  );
  const [namespace, setNamespace] = useState("providers.openai");
  const [purpose, setPurpose] = useState("api_key");
  const [newConnectorId, setNewConnectorId] = useState(() => newUuid());
  const [selectedConnectorId, setConnectorTargetId] = useState<string | null>(null);
  const connectorTargetId = selectedConnectorId ?? newConnectorId;
  const [selectedRefId, setSelectedRefId] = useState<string | null>(null);
  const [nativeImportInFlight, setNativeImportInFlight] = useState(false);
  const [nativeSecretStatus, setNativeSecretStatus] = useState<{
    readonly kind: "pending" | "completed" | "error";
    readonly message: string;
  } | null>(null);
  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const { projects } = useProjectDirectory(transport, null, attempt);
  const projectNames = new Map(projects.map(({ id, name }) => [id, name]));
  const connectors = useIpcRead(
    transport,
    "ListConnectorAccounts",
    targetPreset === "connector" ? emptyReq : null,
    decodeConnectorTargets,
    attempt,
  );
  const connectorOptions = connectors.state === "ready" ? connectors.data : [];
  const secretRefsRead = useIpcRead(
    transport,
    "GetSecretReferenceStatus",
    emptyReq,
    decodeSecretRefs,
    attempt,
  );
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, () => {
    refresh();
  });

  const refs = useMemo(
    () => (secretRefsRead.state === "ready" ? secretRefsRead.data : []),
    [secretRefsRead],
  );
  const selectedRef = selectedRefId
    ? (refs.find((reference) => reference.refId === selectedRefId) ?? null)
    : (refs[0] ?? null);
  const revocableUuid = selectedRef?.aggregateId ?? null;
  const revocationProjectId = selectedRef?.scopeKind === "project" ? selectedRef.scopeId : null;
  const knownRevocationScope =
    selectedRef?.scopeKind === "user"
      ? Boolean(selectedRef.scopeId)
      : isValidUuid(revocationProjectId ?? "");

  const submitting = cmd.state.kind === "submitting";
  const connectorTargetValid =
    targetPreset !== "connector" || isValidUuid(connectorTargetId.trim());

  return (
    <section className="panel-card space-panel" aria-label="Import natif de secrets OS">
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Coffre de secrets</h3>
          <p className="space-subtitle">
            {managedModelsOnly
              ? "Modèles gérés par votre organisation via AIFM : aucune clé API locale n’est stockée ni requise dans ce workspace confiné."
              : isRemoteWebWithoutNativeVault
                ? "Mode Web sécurisé : vos clés API et jetons restent isolés côté hôte et ne transitent jamais par le navigateur."
                : "Les imports utilisateur passent par la fenêtre sécurisée du système."}
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser les références
        </Button>
      </div>

      <QueryStateView
        reading={secretRefsRead}
        emptyCheck={(items) => items.length === 0}
        emptyLabel="Aucune référence de secret enregistrée."
        onRetry={refresh}
      >
        {(items) => (
          <ul className="space-list">
            {items.map((item) => (
              <li
                key={item.refId}
                className="space-list-row"
                data-selected={selectedRef?.refId === item.refId}
              >
                <div>
                  <strong>{item.namespace}</strong>
                  {item.purpose ? (
                    <p className="space-subtitle">{formatEnumLabel(item.purpose)}</p>
                  ) : null}
                  <p className="space-subtitle">
                    {item.scopeKind === "user"
                      ? "Utilisateur"
                      : item.scopeKind === "project" && item.scopeId
                        ? "Projet · " + (projectNames.get(item.scopeId) ?? "Nom indisponible")
                        : "Portée indisponible"}
                  </p>
                  <details className="local-disclosure">
                    <summary>Détails techniques</summary>
                    <p className="mono">{item.refId}</p>
                    {item.scopeKind === "project" && item.scopeId ? (
                      <p className="mono">Projet {item.scopeId}</p>
                    ) : null}
                    {item.targetKind ? <p>{formatEnumLabel(item.targetKind)}</p> : null}
                    {item.targetId ? <p className="mono">{item.targetId}</p> : null}
                  </details>
                </div>
                <div className="header-meta">
                  <span className={item.status === "active" ? "badge badge-success" : "badge"}>
                    {formatEnumLabel(item.status)}
                  </span>
                  <Button
                    className="control-button"
                    aria-pressed={selectedRef?.refId === item.refId}
                    onPress={() => {
                      setSelectedRefId(item.refId);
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

      {isRemoteWebWithoutNativeVault ? (
        <div
          className="ui-wizard-info-box space-mt-2"
          role="note"
          data-testid={
            managedModelsOnly ? "managed-secrets-aifm-notice" : "web-secrets-isolation-notice"
          }
        >
          <Lock size={15} strokeWidth={2} aria-hidden="true" />
          <span>
            {managedModelsOnly
              ? "Modèles gérés par votre organisation via AIFM — l’ajout de clés API brutes est désactivé dans ce workspace persistant confiné."
              : "L’import interactif de nouveaux secrets est désactivé dans le navigateur pour protéger vos clés. Vous pouvez consulter l’état des références ci-dessus ou en révoquer une en un clic."}
          </span>
        </div>
      ) : (
        <>
          <div className="space-inline-form">
            <FilterableSelect
              label="Type de secret"
              value={targetPreset}
              options={[
                { value: "native_os_prompt", label: "Clé API générale" },
                { value: "connector", label: "Jeton de connecteur Notion" },
              ]}
              onChange={(next) => {
                if (next === "connector") {
                  setTargetPreset("connector");
                  setNamespace("connectors");
                  setPurpose("connector_auth");
                } else {
                  setTargetPreset("native_os_prompt");
                  setNamespace("providers.openai");
                  setPurpose("api_key");
                }
              }}
            />
            {targetPreset === "connector" ? (
              <SmartField
                label="Compte Notion"
                value={connectorTargetId}
                options={[
                  { value: newConnectorId, label: "Nouveau compte Notion" },
                  ...connectorOptions.map(({ id, label, status }) => ({
                    value: id,
                    label,
                    description: formatEnumLabel(status),
                    keywords: [id],
                  })),
                ]}
                disabled={nativeImportInFlight}
                onValueChange={(id) => {
                  setConnectorTargetId(id || null);
                }}
              />
            ) : null}
          </div>
          <details className="local-disclosure">
            <summary>Paramètres avancés de l’import</summary>
            <div className="space-form-grid">
              <label className="space-field">
                <span>Espace de noms</span>
                <input
                  aria-label="Espace de noms"
                  className="control-input mono"
                  value={namespace}
                  onChange={(e) => {
                    setNamespace(e.currentTarget.value);
                  }}
                />
              </label>
              <label className="space-field">
                <span>Usage</span>
                <input
                  aria-label="Usage"
                  className="control-input mono"
                  value={purpose}
                  onChange={(e) => {
                    setPurpose(e.currentTarget.value);
                  }}
                />
              </label>
              {targetPreset === "connector" ? (
                <label className="space-field">
                  <span>Identifiant du compte</span>
                  <input
                    aria-label="Identifiant du compte"
                    className="control-input mono"
                    value={connectorTargetId}
                    onChange={(e) => {
                      setConnectorTargetId(e.currentTarget.value);
                    }}
                  />
                </label>
              ) : null}
            </div>
            {targetPreset === "connector" ? (
              <Button
                className="control-button space-mt-2"
                onPress={() => {
                  setNewConnectorId(newUuid());
                  setConnectorTargetId(null);
                }}
              >
                Préparer un nouveau compte
              </Button>
            ) : null}
          </details>
        </>
      )}

      <div className="space-actions space-mt-2">
        {!isRemoteWebWithoutNativeVault ? (
          <Button
            className="control-button control-button-primary"
            isPending={nativeImportInFlight || submitting}
            isDisabled={
              readOnlySession || submitting || !connectorTargetValid || nativeImportInFlight
            }
            onPress={() => {
              if (readOnlySession || submitting || !connectorTargetValid || nativeImportInFlight) {
                return;
              }
              const cleanTargetId = connectorTargetId.trim();
              const isConnector = targetPreset === "connector";
              const importSessionId = isConnector ? cleanTargetId : newUuid();
              const cleanNamespace =
                namespace.trim() || (isConnector ? "connectors" : "providers.openai");
              const cleanPurpose = purpose.trim() || (isConnector ? "connector_auth" : "api_key");
              const resolvedTargetKind = isConnector ? "connector" : "native_os_prompt";
              const resolvedTargetId = isConnector ? cleanTargetId : importSessionId;
              const boundSecretRefId = resolvedTargetId;

              setNativeImportInFlight(true);
              setNativeSecretStatus({
                kind: "pending",
                message: "Ouverture de la fenêtre sécurisée…",
              });

              void (async () => {
                try {
                  const beginReceipt = await cmd.submitReceipt("BeginSecretImport", {
                    projectId: null,
                    aggregateId: importSessionId,
                    expectedRevision: 0,
                    payload: isConnector
                      ? {
                          namespace: cleanNamespace,
                          purpose: cleanPurpose,
                          secret_kind: "bearer_token",
                          target_kind: "connector",
                          target_id: cleanTargetId,
                        }
                      : {
                          namespace: cleanNamespace,
                          purpose: cleanPurpose,
                          target_kind: "native_os_prompt",
                        },
                  });
                  if (!beginReceipt) {
                    setNativeSecretStatus({
                      kind: "error",
                      message:
                        "La session d'import de secret n'a pas pu être initialisée auprès du service local.",
                    });
                    return;
                  }

                  if (!transport.completeNativeSecretImport) {
                    setNativeSecretStatus({
                      kind: "pending",
                      message:
                        "Session d'import ouverte en attente de capture sécurisée côté système.",
                    });
                    return;
                  }

                  setNativeSecretStatus({
                    kind: "pending",
                    message: "Session ouverte — attente de saisie masquée dans la fenêtre système…",
                  });

                  const outcome = await transport.completeNativeSecretImport({
                    import_session_id: importSessionId,
                    secret_ref_id: boundSecretRefId,
                    prompt_label: `${cleanNamespace} (${cleanPurpose})`,
                    purpose: cleanPurpose,
                    max_bytes: null,
                  });

                  if (outcome.state !== "completed") {
                    const stateMessage =
                      outcome.state === "cancelled"
                        ? "Import annulé par l'opérateur : aucun secret enregistré."
                        : outcome.state === "no_interactive_channel"
                          ? "Aucun canal interactif système disponible. Utilisez la ligne de commande locale pour importer ce secret."
                          : outcome.state === "empty_rejected"
                            ? "Entrée vide rejetée : aucun secret enregistré."
                            : "Secret trop volumineux (> 64 Kio) : rejeté et effacé.";
                    setNativeSecretStatus({
                      kind: "error",
                      message: stateMessage,
                    });
                    return;
                  }

                  const opaqueRef = outcome.secret_ref_id.startsWith("os-secret:")
                    ? outcome.secret_ref_id
                    : `os-secret:${outcome.secret_ref_id}`;
                  const bindReceipt = await cmd.submitReceipt("SetSecretReference", {
                    projectId: null,
                    aggregateId: boundSecretRefId,
                    expectedRevision: 0,
                    payload: {
                      secret_ref_id: boundSecretRefId,
                      opaque_secret_ref: opaqueRef,
                      target_kind: resolvedTargetKind,
                      target_id: resolvedTargetId,
                      reason: "Capture sécurisée système confirmée",
                    },
                  });
                  if (bindReceipt) {
                    setNativeSecretStatus({
                      kind: "completed",
                      message: "Référence enregistrée dans le coffre.",
                    });
                  } else {
                    setNativeSecretStatus({
                      kind: "error",
                      message:
                        "Secret capturé côté système mais échec d'enregistrement de la référence côté service local.",
                    });
                  }
                } catch (err) {
                  setNativeSecretStatus({
                    kind: "error",
                    message: `Import sécurisé interrompu : ${extractErrorDetails(err).message}`,
                  });
                } finally {
                  setNativeImportInFlight(false);
                }
              })();
            }}
          >
            Importer un secret
          </Button>
        ) : null}
        <Button
          className="control-button"
          isPending={submitting}
          isDisabled={
            readOnlySession || submitting || !revocableUuid || !selectedRef || !knownRevocationScope
          }
          onPress={() => {
            if (
              readOnlySession ||
              submitting ||
              !revocableUuid ||
              !selectedRef ||
              !knownRevocationScope
            ) {
              return;
            }
            void cmd.submit("RevokeSecretReference", {
              projectId: revocationProjectId,
              aggregateId: revocableUuid,
              expectedRevision: selectedRef.revision,
              payload: { secret_ref_id: selectedRef.refId, revocation: "local_only" },
            });
          }}
        >
          Révoquer la référence
        </Button>
      </div>

      {nativeSecretStatus ? (
        <div
          className={
            nativeSecretStatus.kind === "error"
              ? "space-error-box space-mt-2"
              : nativeSecretStatus.kind === "completed"
                ? "space-receipt-card space-mt-2"
                : "space-warning-box space-mt-2"
          }
          role={nativeSecretStatus.kind === "error" ? "alert" : "status"}
          data-testid="native-secret-status"
        >
          <span>{nativeSecretStatus.message}</span>
        </div>
      ) : null}

      <CommandFeedbackBox
        state={cmd.state}
        testId="settings-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />
    </section>
  );
}

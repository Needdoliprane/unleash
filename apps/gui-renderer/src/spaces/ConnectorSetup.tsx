// SPDX-License-Identifier: Apache-2.0

import { useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import { useRuntimeContext } from "../ipc/runtimeContext";
import { CatalogDetails, CatalogMeta } from "./catalogPresentation";
import { isValidUuid, type SecretRefRow, type useSpaceCommand } from "./shared";

export const PROVIDER_DISPLAY: Readonly<Record<string, string>> = {
  google_drive: "Google Drive",
  onedrive: "OneDrive",
  notion: "Notion",
};

export const CONNECTOR_PROVIDER_LABELS: Readonly<Record<string, string>> = {
  ...PROVIDER_DISPLAY,
  mcp: "Serveur MCP",
};

export function connectorProviderLabel(provider: string): string {
  return CONNECTOR_PROVIDER_LABELS[provider] ?? "Compte documentaire";
}
const providers = Object.entries(PROVIDER_DISPLAY).map(([value, label]) => ({ value, label }));
const authModes = [
  { value: "secret_ref", label: "Référence de secret enregistrée" },
  { value: "oauth_pkce", label: "Autoriser dans le navigateur" },
];
const profiles = [
  { value: "ovpt_official", label: "Profil Unleash" },
  { value: "bring_your_own", label: "Profil personnalisé" },
];
export const scopeLabels: Readonly<Record<string, string>> = {
  "read:metadata": "Lire les métadonnées",
  "read:content": "Lire le contenu",
  "read:catalog": "Lire le catalogue",
  "read:finops": "Lire les métriques FinOps",
  "write:content": "Modifier les documents",
  "https://www.googleapis.com/auth/drive.readonly": "Lire les fichiers Drive",
  "drive.readonly": "Lire les fichiers Drive",
  "https://www.googleapis.com/auth/drive.metadata.readonly": "Lire les métadonnées Drive",
  "https://www.googleapis.com/auth/drive.file": "Gérer les fichiers choisis",
  "Files.Read": "Lire les fichiers",
  "Files.Read.All": "Lire les fichiers accessibles",
  "Files.ReadWrite": "Lire et modifier les fichiers",
  "Files.ReadWrite.All": "Lire et modifier les fichiers accessibles",
  offline_access: "Maintenir la connexion",
  openid: "Vérifier l’identité du compte",
  profile: "Lire le profil du compte",
};

const scopeSuggestions: Readonly<Record<string, readonly string[]>> = {
  google_drive: ["openid", "https://www.googleapis.com/auth/drive.readonly"],
  onedrive: ["openid", "offline_access", "Files.Read", "Files.Read.All"],
  notion: ["read:metadata", "read:content"],
};

export type ConnectorAccount = {
  readonly id: string;
  readonly provider: string;
  readonly status: string;
  readonly clientProfile: string;
  readonly profileRef: string | null;
  readonly secretRefId: string | null;
  readonly consentedScopes: readonly string[];
  readonly revision: number;
};

export function ConnectorSetup({
  accounts,
  selectedAccount,
  refs,
  command,
}: {
  accounts: readonly ConnectorAccount[];
  selectedAccount: ConnectorAccount | null;
  refs: readonly SecretRefRow[];
  command: ReturnType<typeof useSpaceCommand>;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const [provider, setProvider] = useState("google_drive");
  const [notionAuthMode, setNotionAuthMode] = useState("secret_ref");
  const [profile, setProfile] = useState("ovpt_official");
  const [customProfile, setCustomProfile] = useState("");
  const [selectedRef, setSelectedRef] = useState("");
  const [scopes, setScopes] = useState<readonly string[]>([]);
  const [lastScope, setLastScope] = useState("");
  const [customScopes, setCustomScopes] = useState("");
  const providerAccounts = accounts.filter((account) => account.provider === provider);
  const knownScopes = [
    ...new Set([
      ...(scopeSuggestions[provider] ?? []),
      ...providerAccounts.flatMap((account) => account.consentedScopes),
    ]),
  ];
  const knownProfiles = [
    ...new Set(
      providerAccounts.flatMap((account) => (account.profileRef ? [account.profileRef] : [])),
    ),
  ];
  const secretFlow = provider === "notion" && notionAuthMode === "secret_ref";
  const compatibleRefs = refs.filter((ref) => {
    const account = accounts.find((item) => item.id === ref.targetId);
    return (
      ref.status === "active" &&
      ref.namespace === "connectors" &&
      ref.purpose === "connector_auth" &&
      ref.targetKind === "connector" &&
      (!account || account.provider === "notion")
    );
  });
  const secretRef =
    compatibleRefs.find((ref) => ref.refId === selectedRef) ?? compatibleRefs[0] ?? null;
  const targetId =
    secretRef?.targetId ??
    (!secretRef?.targetId && selectedAccount?.provider === "notion" ? selectedAccount.id : null);
  const target = targetId && isValidUuid(targetId) ? targetId.trim() : null;
  const matchingAccount = accounts.find((account) => account.id === target);
  const busy = command.state.kind === "submitting";
  const canConnect =
    !readOnlySession &&
    !busy &&
    (secretFlow
      ? Boolean(target && secretRef)
      : profile !== "bring_your_own" || Boolean(customProfile.trim()));

  function connect() {
    if (!canConnect) return;
    const additionalScopes = customScopes
      .split(",")
      .map((scope) => scope.trim())
      .filter(Boolean);
    const requestedScopes = [...new Set([...scopes, ...additionalScopes])];
    const requested = requestedScopes.length > 0 ? { requested_scopes: requestedScopes } : {};

    if (secretFlow && secretRef && target) {
      void command.submit("ConnectAccount", {
        projectId: null,
        aggregateId: target,
        expectedRevision: matchingAccount?.revision ?? 0,
        payload: {
          provider: "notion",
          auth_mode: "secret_ref",
          client_profile: "internal_token",
          secret_ref_id: secretRef.refId,
          ...(matchingAccount ? { account_id: matchingAccount.id } : {}),
          ...requested,
        },
      });
    } else {
      void command.submit("ConnectAccount", {
        projectId: null,
        payload: {
          provider,
          auth_mode: "oauth_pkce",
          client_profile: profile,
          pkce: true,
          ...(profile === "bring_your_own" ? { profile_ref: customProfile.trim() } : {}),
          ...requested,
        },
      });
    }
  }

  return (
    <CatalogDetails title="Ajouter un compte" action>
      <div className="catalog-fields">
        <SmartField
          label="Fournisseur documentaire"
          options={providers}
          value={provider}
          onValueChange={(value) => {
            if (value !== provider) {
              setProvider(value);
              setScopes([]);
              setLastScope("");
              setCustomScopes("");
              setCustomProfile("");
            }
          }}
          disabled={busy}
        />
        {provider === "notion" ? (
          <SmartField
            label="Connexion Notion"
            options={authModes}
            value={notionAuthMode}
            onValueChange={setNotionAuthMode}
            disabled={busy}
          />
        ) : null}
        {secretFlow ? (
          <SmartField
            label="Référence de secret Notion"
            options={compatibleRefs.map((ref, index) => ({
              value: ref.refId,
              label: `Référence Notion ${String(index + 1)}`,
              description: accounts.some((account) => account.id === ref.targetId)
                ? "Compte Notion existant"
                : "Nouveau compte Notion",
              keywords: ref.targetId ? [ref.refId, ref.targetId] : [ref.refId],
            }))}
            value={secretRef?.refId ?? ""}
            onValueChange={setSelectedRef}
            disabled={busy}
            emptyMessage="Aucune référence de connecteur disponible."
          />
        ) : null}
      </div>
      {secretFlow && !secretRef ? (
        <p className="catalog-caption">
          Importez d’abord une référence de connecteur dans Secrets natifs.
        </p>
      ) : null}
      <CatalogDetails title="Options d’authentification">
        <div className="catalog-fields">
          {!secretFlow ? (
            <SmartField
              label="Profil client"
              options={profiles}
              value={profile}
              onValueChange={setProfile}
              disabled={busy}
            />
          ) : null}
          {!secretFlow && profile === "bring_your_own" ? (
            <SmartField
              label="Référence du profil personnalisé"
              options={knownProfiles.map((ref) => ({ value: ref, label: ref }))}
              value={customProfile}
              onValueChange={setCustomProfile}
              allowCustomValue
              disabled={busy}
            />
          ) : null}
          {knownScopes.length > 0 ? (
            <SmartField
              label="Ajouter une autorisation connue"
              options={knownScopes.map((scope) => ({
                value: scope,
                label: scopeLabels[scope] ?? scope,
                description: scopes.includes(scope) ? "Déjà ajoutée" : undefined,
                keywords: [scope],
              }))}
              value={lastScope}
              onValueChange={(scope) => {
                if (scope) {
                  setScopes((current) => [...new Set([...current, scope])]);
                  setLastScope(scope);
                }
              }}
              disabled={busy}
            />
          ) : null}
        </div>
        {scopes.length > 0 ? (
          <ul className="catalog-list" aria-label="Autorisations demandées">
            {scopes.map((scope) => (
              <li key={scope}>
                <div className="catalog-row">
                  <span>{scopeLabels[scope] ?? scope}</span>
                  <Button
                    className="control-button"
                    aria-label={`Retirer l’autorisation ${scopeLabels[scope] ?? scope}`}
                    onPress={() => {
                      setScopes((current) => current.filter((value) => value !== scope));
                      if (scope === lastScope) setLastScope("");
                    }}
                    isDisabled={busy}
                  >
                    Retirer
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        ) : null}
        <CatalogDetails title="Détails techniques de l’authentification">
          {secretFlow && secretRef ? (
            <CatalogMeta
              rows={[
                ["Référence du coffre", secretRef.refId],
                ["Cible", secretRef.targetId],
              ]}
            />
          ) : null}
          <label className="space-field">
            <span>Autorisations supplémentaires</span>
            <input
              className="control-input"
              value={customScopes}
              onChange={(event) => {
                setCustomScopes(event.currentTarget.value);
              }}
              placeholder="Séparez les valeurs par des virgules"
              disabled={busy}
            />
          </label>
        </CatalogDetails>
      </CatalogDetails>
      <div className="space-actions">
        <Button
          className="control-button control-button-primary"
          isDisabled={!canConnect}
          onPress={connect}
        >
          {secretFlow ? "Connecter avec la référence" : "Connecter le compte"}
        </Button>
      </div>
    </CatalogDetails>
  );
}

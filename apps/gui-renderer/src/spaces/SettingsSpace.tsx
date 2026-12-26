// SPDX-License-Identifier: Apache-2.0

import { Suspense, useContext, useEffect, useId, useRef, useState } from "react";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import { Tab, TabList, TabPanel, Tabs } from "react-aria-components";
import { ProviderProfilesPanel } from "../components/ProviderProfilesPanel";
import { Skeleton } from "../components/Skeleton";
import { SpaceErrorBoundary } from "../components/SpaceErrorBoundary";
import { RemoteAccessWizard } from "../components/wizards/RemoteAccessWizard";
import type { TransportAdapter } from "../ipc/types";
import { ConnectorsSpace } from "./lazySpaces";
import { BackupsPanel } from "./terminals/BackupsPanel";
import { BudgetSettings } from "./settings/BudgetSettings";
import { DisplaySettings } from "./settings/DisplaySettings";
import { GuardSettings } from "./settings/GuardSettings";
import { MaintenanceSettings } from "./settings/MaintenanceSettings";
import { NativeSecretsSettings } from "./settings/NativeSecretsSettings";
import { SpaceSubNav } from "./shared";
import "../styles/settings-terminals.css";

const categories = [
  { id: "models", label: "Modèles IA" },
  { id: "security", label: "Sécurité & Garde" },
  { id: "capacity", label: "Budgets & Capacité" },
  { id: "system", label: "Système & Sauvegardes" },
] as const;

const securitySections = [
  { id: "guard_isolation", label: "Protection et approbations" },
  { id: "secrets", label: "Coffre de secrets" },
  { id: "connectors", label: "Connecteurs" },
] as const;

const systemSections = [
  { id: "backups", label: "Sauvegardes" },
  { id: "accessibility", label: "Affichage & raccourcis" },
  { id: "maintenance", label: "Maintenance" },
] as const;

type SettingsView =
  | "profiles"
  | "budgets"
  | (typeof securitySections)[number]["id"]
  | (typeof systemSections)[number]["id"];

function resolveSettingsView(view: SettingsView): {
  category: "models" | "security" | "capacity" | "system";
  security?: (typeof securitySections)[number]["id"];
  system?: (typeof systemSections)[number]["id"];
} {
  const securityMatch = securitySections.find(({ id }) => id === view);
  if (securityMatch) return { category: "security", security: securityMatch.id };
  const systemMatch = systemSections.find(({ id }) => id === view);
  if (systemMatch) return { category: "system", system: systemMatch.id };
  if (view === "budgets") return { category: "capacity" };
  return { category: "models" };
}

export function SettingsSpace({
  transport,
  activeProject = null,
  initialSubView = "profiles",
  subViewRequest,
  providerWizardRequest,
  onMutation,
}: {
  transport: TransportAdapter;
  activeProject?: string | null;
  initialSubView?: SettingsView;
  subViewRequest?: number;
  providerWizardRequest?: number;
  onMutation?: () => void;
}) {
  const titleId = useId();
  const target = useContext(NavigationTargetContext);
  const initialResolved = resolveSettingsView(initialSubView);
  const [security, setSecurity] = useState<(typeof securitySections)[number]["id"]>(
    initialResolved.security ?? "guard_isolation",
  );
  const [system, setSystem] = useState<(typeof systemSections)[number]["id"]>(
    initialResolved.system ?? "backups",
  );
  const [category, setCategory] = useState<{ id: string; nonce: number | null }>({
    id: initialResolved.category,
    nonce: null,
  });
  const targetNonceRef = useRef(target?.nonce ?? null);
  targetNonceRef.current = target?.nonce ?? null;
  const lastSyncedRef = useRef<{
    initialSubView: SettingsView;
    subViewRequest: number | undefined;
  }>({ initialSubView, subViewRequest });

  useEffect(() => {
    if (
      lastSyncedRef.current.initialSubView === initialSubView &&
      lastSyncedRef.current.subViewRequest === subViewRequest
    ) {
      return;
    }
    lastSyncedRef.current = { initialSubView, subViewRequest };
    const resolved = resolveSettingsView(initialSubView);
    if (resolved.security) setSecurity(resolved.security);
    if (resolved.system) setSystem(resolved.system);
    setCategory({ id: resolved.category, nonce: targetNonceRef.current });
  }, [initialSubView, subViewRequest]);

  const selectedCategory =
    target?.kind === "model" && target.nonce !== category.nonce ? "models" : category.id;

  return (
    <section className="settings-space" aria-labelledby={titleId}>
      <h2 className="local-page-heading" id={titleId}>
        Paramètres
      </h2>

      <Tabs
        selectedKey={selectedCategory}
        onSelectionChange={(key) => {
          if (typeof key === "string") setCategory({ id: key, nonce: target?.nonce ?? null });
        }}
        className="settings-tabs"
      >
        <TabList aria-label="Paramètres" className="settings-tablist">
          {categories.map(({ id, label }) => (
            <Tab key={id} id={id} className="settings-tab">
              {label}
            </Tab>
          ))}
        </TabList>

        <TabPanel id="models" className="settings-tabpanel">
          <ProviderProfilesPanel
            transport={transport}
            {...(providerWizardRequest !== undefined
              ? { openWizardRequest: providerWizardRequest }
              : {})}
          />
        </TabPanel>

        <TabPanel id="security" className="settings-tabpanel">
          <SpaceSubNav
            label="Réglages de sécurité"
            items={securitySections}
            activeId={security}
            onChange={(id) => {
              const section = securitySections.find((item) => item.id === id);
              if (section) setSecurity(section.id);
            }}
          />
          {security === "guard_isolation" ? <GuardSettings transport={transport} /> : null}
          {security === "secrets" ? <NativeSecretsSettings transport={transport} /> : null}
          {security === "connectors" ? (
            <SpaceErrorBoundary
              spaceLabel="les connecteurs"
              resetKey={`${selectedCategory}/${security}`}
            >
              <Suspense fallback={<Skeleton variant="space" label="Chargement des connecteurs…" />}>
                <ConnectorsSpace transport={transport} />
              </Suspense>
            </SpaceErrorBoundary>
          ) : null}
        </TabPanel>

        <TabPanel id="capacity" className="settings-tabpanel">
          <BudgetSettings transport={transport} projectId={activeProject} />
        </TabPanel>

        <TabPanel id="system" className="settings-tabpanel space-stack">
          <RemoteAccessWizard />
          <SpaceSubNav
            label="Réglages du système"
            items={systemSections}
            activeId={system}
            onChange={(id) => {
              const section = systemSections.find((item) => item.id === id);
              if (section) setSystem(section.id);
            }}
          />
          {system === "backups" ? (
            <BackupsPanel transport={transport} onMutation={onMutation} />
          ) : null}
          {system === "accessibility" ? <DisplaySettings /> : null}
          {system === "maintenance" ? (
            <MaintenanceSettings
              transport={transport}
              projectId={activeProject}
              onMutation={onMutation}
            />
          ) : null}
        </TabPanel>
      </Tabs>
    </section>
  );
}

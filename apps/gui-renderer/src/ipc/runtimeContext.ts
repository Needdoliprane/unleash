// SPDX-License-Identifier: Apache-2.0

import { createContext, useContext } from "react";
import type {
  DataWorkspaceScopeStatus,
  PersistentWorkspaceStatus,
  WebAuthStatus,
} from "./webBridge";

export type AppRuntimeMode = "web" | "tauri" | "demo";

export type RuntimeContextValue = {
  readonly runtimeMode: AppRuntimeMode;
  readonly remoteSession: WebAuthStatus | null;
  readonly persistentWorkspace: PersistentWorkspaceStatus | null;
  readonly dataWorkspaceScope?: DataWorkspaceScopeStatus | null;
  readonly scribePublicUrl?: string | null;
  readonly allowLocalApiKeys: boolean;
  readonly hasNativeSecretChannel: boolean;
  readonly hasAifmConfigured: boolean;
  readonly localOnlyEnforced: boolean;
  readonly openrouterFreeOnly?: boolean;
  readonly sseConnected: boolean;
  readonly openProviderWizard: () => void;
  readonly openProviderSettings?: () => void;
  readonly openWorkflowWizard: () => void;
  readonly openQuickModelSwitch: () => void;
  readonly openSecurityGuard: () => void;
  readonly openDiffWorkspace: () => void;
  readonly openTerminalActivity: () => void;
};

const DEFAULT_RUNTIME_CONTEXT: RuntimeContextValue = {
  runtimeMode: "tauri",
  remoteSession: null,
  persistentWorkspace: null,
  dataWorkspaceScope: null,
  scribePublicUrl: null,
  allowLocalApiKeys: true,
  hasNativeSecretChannel: true,
  hasAifmConfigured: false,
  localOnlyEnforced: false,
  openrouterFreeOnly: false,
  sseConnected: true,
  openProviderWizard: () => {},
  openProviderSettings: () => {},
  openWorkflowWizard: () => {},
  openQuickModelSwitch: () => {},
  openSecurityGuard: () => {},
  openDiffWorkspace: () => {},
  openTerminalActivity: () => {},
};

export const RuntimeContext = createContext<RuntimeContextValue>(DEFAULT_RUNTIME_CONTEXT);

export function useRuntimeContext(): RuntimeContextValue {
  return useContext(RuntimeContext);
}

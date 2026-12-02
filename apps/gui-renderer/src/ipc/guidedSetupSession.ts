// SPDX-License-Identifier: Apache-2.0

import type { TransportAdapter } from "./types";

export type GuidedPolicyModeChoice = "" | "forbidden" | "supervised" | "dev_workflow";

export type GuidedDraftFormSnapshot = {
  readonly draftId: string;
  readonly projectId: string | null;
  readonly templateId: string;
  readonly name: string;
  readonly goalText: string;
  readonly completionCriteriaText: string;
  readonly sourcesText: string;
  readonly parametersJson: string;
  readonly policyMode: GuidedPolicyModeChoice;
  readonly providerProfileRef: string;
  readonly budgetMicrosText: string;
  readonly policyRefsText: string;
  readonly revision: number;
  readonly state: "draft" | "applied";
  readonly contentHash: string | null;
  readonly validationId: string | null;
  readonly previewDigest: string | null;
};

type TransportSessionStore = {
  snapshots: Map<string, GuidedDraftFormSnapshot>;
  lastDraftByProject: Map<string, string>;
};

const storeByTransport = new WeakMap<TransportAdapter, TransportSessionStore>();

function getStore(transport: TransportAdapter): TransportSessionStore {
  let existing = storeByTransport.get(transport);
  if (!existing) {
    existing = {
      snapshots: new Map<string, GuidedDraftFormSnapshot>(),
      lastDraftByProject: new Map<string, string>(),
    };
    storeByTransport.set(transport, existing);
  }
  return existing;
}

function projectKey(projectId: string | null): string {
  return projectId ?? "__global__";
}

export function stripTemplateVersion(raw: string): string {
  const trimmed = raw.trim();
  const atIndex = trimmed.lastIndexOf("@");
  if (atIndex > 0) {
    return trimmed.slice(0, atIndex);
  }
  return trimmed;
}

export function saveGuidedDraftSnapshot(
  transport: TransportAdapter,
  snapshot: GuidedDraftFormSnapshot,
): void {
  const store = getStore(transport);
  store.snapshots.set(snapshot.draftId, snapshot);
  store.lastDraftByProject.set(projectKey(snapshot.projectId), snapshot.draftId);
}

export function loadGuidedDraftSnapshot(
  transport: TransportAdapter,
  draftId: string,
): GuidedDraftFormSnapshot | null {
  return getStore(transport).snapshots.get(draftId) ?? null;
}

export function updateGuidedDraftProofs(
  transport: TransportAdapter,
  draftId: string,
  patch: Partial<
    Pick<
      GuidedDraftFormSnapshot,
      "revision" | "state" | "contentHash" | "validationId" | "previewDigest"
    >
  >,
): void {
  const store = getStore(transport);
  const existing = store.snapshots.get(draftId);
  if (!existing) {
    return;
  }
  store.snapshots.set(draftId, {
    ...existing,
    ...patch,
  });
}

export function getLastGuidedDraftId(
  transport: TransportAdapter,
  projectId: string | null,
): string | null {
  return getStore(transport).lastDraftByProject.get(projectKey(projectId)) ?? null;
}

export function clearLastGuidedDraftId(
  transport: TransportAdapter,
  projectId: string | null,
): void {
  getStore(transport).lastDraftByProject.delete(projectKey(projectId));
}

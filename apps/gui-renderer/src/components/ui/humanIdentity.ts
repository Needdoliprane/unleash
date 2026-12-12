// SPDX-License-Identifier: Apache-2.0

import type { WebAuthMode, WebAuthStatus } from "../../ipc/webBridge";

const UUID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const HEX_TOKEN_PATTERN = /^[0-9a-f]{16,}$/i;
const PREFIXED_MACHINE_PATTERN = /^(?:oidc|otp|local|sub|token|session|sha256):/i;
const HUMAN_PREFIX_PATTERN = /^(?:password|proxy|aiguard):(.+)$/i;

export function looksLikeMachineId(value: string): boolean {
  const trimmed = value.trim();
  if (trimmed.length === 0) return true;
  if (UUID_PATTERN.test(trimmed) || HEX_TOKEN_PATTERN.test(trimmed)) return true;
  if (PREFIXED_MACHINE_PATTERN.test(trimmed)) return true;
  return /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i.test(trimmed);
}

export function formatAuthModeFallbackName(mode: WebAuthMode): string {
  switch (mode) {
    case "oidc":
      return "Opérateur SSO";
    case "one_time_code":
      return "Opérateur connecté";
    case "password":
      return "Opérateur";
    case "trusted_proxy":
      return "Opérateur délégué";
    case "persistent_confined_ui":
      return "Propriétaire du workspace";
    case "none":
      return "Session locale";
  }
}

export function computeInitials(label: string): string {
  const cleaned = label
    .trim()
    .replace(/@.*$/, "")
    .replace(/[._-]+/g, " ")
    .trim();
  const parts = cleaned.split(/\s+/).filter(Boolean);
  if (parts.length >= 2) {
    return `${(parts[0] ?? "")[0] ?? ""}${(parts[1] ?? "")[0] ?? ""}`.toUpperCase();
  }
  const single = parts[0] ?? "OP";
  return single.slice(0, 2).toUpperCase();
}

export type ResolvedHumanActor = {
  readonly displayName: string;
  readonly initials: string;
  readonly isFallback: boolean;
  readonly technicalId: string | null;
};

export function resolveHumanActor(session: WebAuthStatus): ResolvedHumanActor {
  const technicalId = session.actor_label?.trim() || null;
  const candidateDisplay = session.display_name?.trim() ?? "";
  if (candidateDisplay.length > 0 && !looksLikeMachineId(candidateDisplay)) {
    return {
      displayName: candidateDisplay,
      initials: computeInitials(candidateDisplay),
      isFallback: false,
      technicalId,
    };
  }
  if (technicalId !== null) {
    const prefixedMatch = HUMAN_PREFIX_PATTERN.exec(technicalId);
    const extracted = prefixedMatch?.[1]?.trim() ?? technicalId;
    if (extracted.length > 0 && !looksLikeMachineId(extracted)) {
      return {
        displayName: extracted,
        initials: computeInitials(extracted),
        isFallback: false,
        technicalId,
      };
    }
  }
  const fallback = formatAuthModeFallbackName(session.auth_mode);
  return {
    displayName: fallback,
    initials: computeInitials(fallback),
    isFallback: true,
    technicalId,
  };
}

// SPDX-License-Identifier: Apache-2.0

import { useMemo } from "react";
import { number, record, text } from "../../ipc/projections";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";

function readPreference(value: unknown) {
  const settings = record(value);
  if (settings.chat_default_profile === null || settings.chat_default_profile === undefined)
    return null;
  const profile = record(settings.chat_default_profile);
  return {
    id: text(profile.profile_id),
    version: number(profile.profile_version),
    configurationDigest: text(profile.configuration_digest),
  };
}

export function useChatProfilePreference(
  transport: TransportAdapter,
  projectId: string | null,
  enabled: boolean,
) {
  const projectRequest = useMemo<GuiQueryInput | null>(
    () =>
      enabled && projectId !== null
        ? { project_id: projectId, payload: { scope_kind: "project", scope_id: projectId } }
        : null,
    [enabled, projectId],
  );
  const project = useIpcRead(transport, "ReadSettings", projectRequest, readPreference);
  const needsUser =
    enabled && (projectId === null || (project.state === "ready" && project.data === null));
  const userRequest = useMemo<GuiQueryInput | null>(
    () =>
      needsUser ? { project_id: null, payload: { scope_kind: "user", scope_id: "default" } } : null,
    [needsUser],
  );
  const user = useIpcRead(transport, "ReadSettings", userRequest, readPreference);
  if (!enabled) return { preference: null, loading: false, error: false };
  if (projectId !== null && project.state === "error")
    return { preference: null, loading: false, error: true };
  if (projectId !== null && project.state === "loading")
    return { preference: null, loading: true, error: false };
  if (projectId !== null && project.state === "ready" && project.data !== null)
    return { preference: project.data, loading: false, error: false };
  return {
    preference: user.state === "ready" ? user.data : null,
    loading: user.state === "loading",
    error: user.state === "error",
  };
}

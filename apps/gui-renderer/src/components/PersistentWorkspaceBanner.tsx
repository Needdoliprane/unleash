// SPDX-License-Identifier: Apache-2.0

import { ArrowLeft, Cpu, Lock, ShieldCheck } from "lucide-react";
import {
  formatReadableWorkspaceLabel,
  formatWorkspaceScopeTooltip,
  sanitizeHttpsUrl,
  type DataWorkspaceScopeStatus,
  type PersistentWorkspaceStatus,
} from "../ipc/webBridge";

export type PersistentWorkspaceBannerProps = {
  readonly workspace: PersistentWorkspaceStatus;
  readonly dataWorkspaceScope?: DataWorkspaceScopeStatus | null;
  readonly connected: boolean;
};

export function PersistentWorkspaceBanner({
  workspace,
  dataWorkspaceScope = null,
  connected,
}: PersistentWorkspaceBannerProps) {
  const safeReturnUrl = workspace.return_url ? sanitizeHttpsUrl(workspace.return_url) : null;
  const guardRequired = workspace.guardport_mode === "required_fail_closed";
  const effectiveScope: DataWorkspaceScopeStatus | null =
    dataWorkspaceScope ??
    (workspace.data_workspace_id || workspace.data_workspace_slug || workspace.data_workspace_label
      ? {
          workspace_id: workspace.data_workspace_id ?? null,
          slug: workspace.data_workspace_slug ?? "workspace",
          label: formatReadableWorkspaceLabel(
            workspace.data_workspace_label,
            workspace.data_workspace_slug,
          ),
          allow_public_workspace_read: workspace.allow_public_workspace_read === true,
          confined: true,
          authorized_workspaces: [],
        }
      : null);
  const scopeLabel = effectiveScope
    ? formatReadableWorkspaceLabel(effectiveScope.label, effectiveScope.slug)
    : null;
  const scopeTooltip = effectiveScope ? formatWorkspaceScopeTooltip(effectiveScope) : null;

  return (
    <div
      className="persistent-workspace-banner"
      role="region"
      aria-label="Workspace persistant confiné"
      data-testid="persistent-workspace-banner"
    >
      <div className="persistent-workspace-banner-lead">
        <span className="persistent-workspace-badge" data-testid="persistent-workspace-badge">
          <ShieldCheck size={14} strokeWidth={2} aria-hidden="true" />
          <span>Workspace persistant · Confiné par AI-Guard · Modèles via AIFM</span>
        </span>
        {workspace.label.length > 0 ? (
          <strong className="persistent-workspace-name" data-testid="persistent-workspace-label">
            {workspace.label}
          </strong>
        ) : null}
        {scopeLabel && scopeTooltip ? (
          <span
            className="persistent-workspace-pill persistent-workspace-pill-ok"
            data-testid="data-workspace-scope-badge"
            title={scopeTooltip}
            aria-label={`Workspace : ${scopeLabel} — ${scopeTooltip}`}
          >
            <Lock size={13} strokeWidth={2} aria-hidden="true" />
            <span>Workspace : {scopeLabel}</span>
          </span>
        ) : null}
      </div>

      <div className="persistent-workspace-banner-meta">
        <span
          className={
            guardRequired && connected
              ? "persistent-workspace-pill persistent-workspace-pill-ok"
              : "persistent-workspace-pill"
          }
          data-testid="persistent-workspace-guard-pill"
        >
          <ShieldCheck size={13} strokeWidth={2} aria-hidden="true" />
          <span>
            {guardRequired
              ? connected
                ? "GuardPort v1.1 actif"
                : "GuardPort v1.1 requis"
              : "GuardPort"}
          </span>
        </span>
        <span
          className={
            workspace.c14_relay_configured
              ? "persistent-workspace-pill persistent-workspace-pill-ok"
              : "persistent-workspace-pill"
          }
          data-testid="persistent-workspace-c14-pill"
        >
          <Cpu size={13} strokeWidth={2} aria-hidden="true" />
          <span>
            {workspace.c14_relay_configured
              ? workspace.model_profile_id
                ? `Relais AIFM C14 · ${workspace.model_profile_id}`
                : "Relais AIFM C14"
              : "Modèles organisation"}
          </span>
        </span>
        {safeReturnUrl ? (
          <a
            href={safeReturnUrl}
            rel="noopener noreferrer"
            className="persistent-workspace-return-link"
            data-testid="persistent-workspace-return-link"
          >
            <ArrowLeft size={14} strokeWidth={2} aria-hidden="true" />
            <span>Retour vers Hector / AIFM</span>
          </a>
        ) : null}
      </div>
    </div>
  );
}

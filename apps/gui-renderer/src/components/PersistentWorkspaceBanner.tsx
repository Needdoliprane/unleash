// SPDX-License-Identifier: Apache-2.0

import { ArrowLeft, Cpu, ShieldCheck } from "lucide-react";
import { sanitizeHttpsUrl, type PersistentWorkspaceStatus } from "../ipc/webBridge";

export type PersistentWorkspaceBannerProps = {
  readonly workspace: PersistentWorkspaceStatus;
  readonly connected: boolean;
};

export function PersistentWorkspaceBanner({
  workspace,
  connected,
}: PersistentWorkspaceBannerProps) {
  const safeReturnUrl = workspace.return_url ? sanitizeHttpsUrl(workspace.return_url) : null;
  const guardRequired = workspace.guardport_mode === "required_fail_closed";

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

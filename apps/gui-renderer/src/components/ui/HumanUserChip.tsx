// SPDX-License-Identifier: Apache-2.0

import { useEffect, useRef } from "react";
import { ShieldCheck, UserCheck } from "lucide-react";
import type { WebAuthMode, WebAuthStatus } from "../../ipc/webBridge";
import { resolveHumanActor } from "./humanIdentity";
import { TechnicalDetails } from "./TechnicalDetails";

function formatAuthModeLabel(mode: WebAuthMode): string {
  switch (mode) {
    case "none":
      return "Sans authentification";
    case "one_time_code":
      return "Code à usage unique";
    case "password":
      return "Compte opérateur";
    case "oidc":
      return "SSO OIDC";
    case "trusted_proxy":
      return "Proxy de confiance";
    case "persistent_confined_ui":
      return "Passerelle AI-Guard";
  }
}

export function HumanUserChip({ session }: { readonly session: WebAuthStatus }) {
  const detailsRef = useRef<HTMLDetailsElement>(null);
  const actor = resolveHumanActor(session);

  useEffect(() => {
    const details = detailsRef.current;
    function closeOnEscape(event: KeyboardEvent) {
      if (event.key === "Escape" && details?.open) {
        details.open = false;
        details.querySelector("summary")?.focus();
      }
    }
    function closeOnOutsidePointerDown(event: PointerEvent) {
      if (details?.open && event.target instanceof Node && !details.contains(event.target)) {
        details.open = false;
      }
    }
    details?.addEventListener("keydown", closeOnEscape);
    document.addEventListener("pointerdown", closeOnOutsidePointerDown);
    return () => {
      details?.removeEventListener("keydown", closeOnEscape);
      document.removeEventListener("pointerdown", closeOnOutsidePointerDown);
    };
  }, []);

  return (
    <details ref={detailsRef} className="ui-user-popover">
      <summary
        className="ui-user-chip"
        data-testid="remote-actor-badge"
        title={`Compte connecté · ${actor.displayName}`}
        aria-label={`Compte connecté : ${actor.displayName}`}
      >
        <span className="ui-user-avatar" aria-hidden="true">
          {actor.initials}
        </span>
        <span className="ui-user-name">{actor.displayName}</span>
      </summary>
      <section className="ui-user-menu" aria-label="Session utilisateur">
        <div className="ui-user-menu-head">
          <span className="ui-user-avatar ui-user-avatar-lg" aria-hidden="true">
            {actor.initials}
          </span>
          <div className="ui-user-menu-meta">
            <strong>{actor.displayName}</strong>
            <span className="ui-user-menu-mode">
              <UserCheck size={13} strokeWidth={1.85} aria-hidden="true" />
              {formatAuthModeLabel(session.auth_mode)}
            </span>
          </div>
        </div>
        <p className="ui-user-menu-note">
          <ShieldCheck size={13} strokeWidth={1.85} aria-hidden="true" />
          Session protégée par cookie HttpOnly côté serveur.
        </p>
        {actor.technicalId ? (
          <TechnicalDetails
            title="Détails techniques"
            entries={[
              {
                label: "Identifiant de session",
                value: actor.technicalId,
                copyable: true,
              },
              {
                label: "Mode d’authentification",
                value: session.auth_mode,
              },
            ]}
          />
        ) : null}
      </section>
    </details>
  );
}

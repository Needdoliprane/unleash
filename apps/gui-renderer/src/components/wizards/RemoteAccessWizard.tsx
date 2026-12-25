// SPDX-License-Identifier: Apache-2.0

import { useState } from "react";
import { Check, Copy, Globe, Laptop, Lock, ShieldCheck, Wifi } from "lucide-react";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import { useToast } from "../ui/ToastProvider";
import { resolveHumanActor } from "../ui/humanIdentity";
import type { WebAuthMode } from "../../ipc/webBridge";

function authModeHumanLabel(mode: WebAuthMode): string {
  switch (mode) {
    case "oidc":
      return "Connexion unique d’entreprise (SSO)";
    case "password":
      return "Mot de passe dédié";
    case "one_time_code":
      return "Code temporaire à usage unique";
    case "trusted_proxy":
      return "Authentification par passerelle frontale";
    case "persistent_confined_ui":
      return "Workspace persistant confiné par AI-Guard";
    case "none":
      return "Accès local sans authentification";
  }
}

export function RemoteAccessWizard() {
  const runtime = useRuntimeContext();
  const { notify } = useToast();
  const [step, setStep] = useState<1 | 2>(1);
  const [copiedCmd, setCopiedCmd] = useState(false);

  const session = runtime.remoteSession;
  const actor = session ? resolveHumanActor(session) : null;
  const isWeb = runtime.runtimeMode === "web";
  const isSecure = typeof window === "undefined" ? true : window.isSecureContext;

  const recommendedCli = isWeb
    ? "unleash worker pair --help"
    : "unleash web serve --bind 127.0.0.1:8443 --auth-mode one_time_code";

  function copyCommand() {
    const notifyFailure = () => {
      notify({
        title: "Copie indisponible",
        description: "Le presse-papiers requiert une connexion sécurisée (HTTPS ou localhost).",
        tone: "attention",
      });
    };
    try {
      const clipboard = typeof navigator !== "undefined" ? navigator.clipboard : undefined;
      if (!clipboard?.writeText) {
        notifyFailure();
        return;
      }
      void clipboard.writeText(recommendedCli).then(() => {
        setCopiedCmd(true);
        notify({ title: "Commande copiée", tone: "success", durationMs: 2200 });
        window.setTimeout(() => {
          setCopiedCmd(false);
        }, 1600);
      }, notifyFailure);
    } catch {
      notifyFailure();
    }
  }

  return (
    <section
      className="panel-card space-panel space-stack"
      aria-label="Accès Web distant et appairage"
      data-testid="remote-access-wizard"
    >
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Accès distant &amp; Appairage</h3>
          <p className="space-subtitle">
            {isWeb
              ? "Vous utilisez actuellement Unleash via son interface Web sécurisée."
              : "Configurez un accès Web chiffré ou appairez un poste distant en deux étapes."}
          </p>
        </div>
        <span className="badge badge-success">
          {isWeb
            ? session?.remote_mode
              ? "Mode Web distant"
              : "Mode Web local"
            : "Application bureau"}
        </span>
      </div>

      <nav className="ui-wizard-steps" aria-label="Étapes de l’assistant d’accès distant">
        <button
          type="button"
          className="ui-wizard-step-tab"
          aria-current={step === 1 ? "step" : undefined}
          onClick={() => {
            setStep(1);
          }}
        >
          <span>1</span>
          État de la connexion
        </button>
        <button
          type="button"
          className="ui-wizard-step-tab"
          aria-current={step === 2 ? "step" : undefined}
          onClick={() => {
            setStep(2);
          }}
        >
          <span>2</span>
          Guide d’appairage
        </button>
      </nav>

      {step === 1 ? (
        <div className="ui-remote-cards">
          <article className="space-subcard">
            <div className="ui-remote-card-head">
              {isWeb ? (
                <Globe size={17} strokeWidth={1.85} aria-hidden="true" />
              ) : (
                <Laptop size={17} strokeWidth={1.85} aria-hidden="true" />
              )}
              <strong>Mode d’exécution actif</strong>
            </div>
            <p className="space-subtitle">
              {isWeb
                ? "Interface Web servie par la passerelle dédiée, sans exposer le service local sur le réseau."
                : "Application bureau connectée directement au service local de votre session."}
            </p>
            <dl className="ui-struct-kv-grid">
              <div className="ui-struct-kv-item">
                <dt>Authentification</dt>
                <dd>
                  {session ? authModeHumanLabel(session.auth_mode) : "Session locale du poste"}
                </dd>
              </div>
              {actor ? (
                <div className="ui-struct-kv-item">
                  <dt>Opérateur connecté</dt>
                  <dd>{actor.displayName}</dd>
                </div>
              ) : null}
              <div className="ui-struct-kv-item">
                <dt>Transport sécurisé</dt>
                <dd>{isSecure ? "HTTPS / contexte sécurisé actif" : "HTTP local non chiffré"}</dd>
              </div>
              <div className="ui-struct-kv-item">
                <dt>Flux temps réel</dt>
                <dd>{runtime.sseConnected ? "Synchronisé" : "En attente de reconnexion"}</dd>
              </div>
            </dl>
          </article>

          <article className="space-subcard">
            <div className="ui-remote-card-head">
              <ShieldCheck size={17} strokeWidth={1.85} aria-hidden="true" />
              <strong>Garanties de sécurité actives</strong>
            </div>
            <ul className="ui-remote-checklist">
              <li>
                <Lock size={14} strokeWidth={2} aria-hidden="true" />
                <span>
                  Clés API et secrets conservés uniquement côté hôte — jamais stockés dans le
                  navigateur.
                </span>
              </li>
              <li>
                <Wifi size={14} strokeWidth={2} aria-hidden="true" />
                <span>
                  Protection anti-falsification et politique de sécurité de contenu strictes
                  appliquées par défaut.
                </span>
              </li>
            </ul>
          </article>
        </div>
      ) : (
        <div className="space-subcard space-stack">
          <strong>
            {isWeb
              ? "Appairer un poste ou un exécuteur complémentaire"
              : "Activer l’accès Web distant en toute sécurité"}
          </strong>
          <p className="space-subtitle">
            {isWeb
              ? "Depuis un terminal sur la machine hôte, exécutez la commande ci-dessous pour générer un lien d’appairage chiffré à durée limitée."
              : "Lancez le serveur Web opt-in derrière un proxy HTTPS ou sur votre poste local :"}
          </p>
          <div className="ui-remote-cmd-box">
            <code className="mono">{recommendedCli}</code>
            <button
              type="button"
              className="control-button"
              onClick={copyCommand}
              aria-label="Copier la commande d’appairage"
            >
              {copiedCmd ? (
                <Check size={14} strokeWidth={2} aria-hidden="true" />
              ) : (
                <Copy size={14} strokeWidth={1.85} aria-hidden="true" />
              )}
              <span>{copiedCmd ? "Copié" : "Copier"}</span>
            </button>
          </div>
          <p className="space-muted">
            Aucun mot de passe ni jeton n’est affiché dans cette interface. Les réglages réseau et
            certificats restent gérés côté hôte.
          </p>
        </div>
      )}
    </section>
  );
}

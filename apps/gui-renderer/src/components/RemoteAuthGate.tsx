// SPDX-License-Identifier: Apache-2.0

import { useRef, useState, type SyntheticEvent } from "react";
import { Eye, EyeOff, KeyRound, Lock, LogIn, RefreshCw, ShieldCheck } from "lucide-react";
import type { ThemeMode } from "../ipc/types";
import {
  readWebBasePath,
  sanitizeHttpsUrl,
  type WebAuthMode,
  type WebAuthStatus,
  type WebLoginPayload,
  type WebLogoutRevocationPropagation,
} from "../ipc/webBridge";
import { extractErrorDetails } from "../spaces/shared";
import { Icon } from "./Icons";
import { ShellIcon } from "./ShellIcon";
import "./remoteAuth.css";

export type RemoteAuthGateProps = {
  readonly authStatus: WebAuthStatus;
  readonly theme: ThemeMode;
  readonly onToggleTheme?: () => void;
  readonly onSubmitLogin: (payload: WebLoginPayload) => Promise<WebAuthStatus>;
  readonly onAuthenticated: (status: WebAuthStatus) => void;
  readonly onRetryStatus: () => void | Promise<void>;
  readonly oidcLoginUrl?: string;
  readonly onNavigateUrl?: (url: string) => void;
  readonly postLogoutEndSessionUrl?: string | null;
  readonly postLogoutPropagation?: WebLogoutRevocationPropagation | null;
};

type InvalidField = "username" | "password" | "code" | null;

const USERNAME_INPUT_ID = "remote-auth-username";
const PASSWORD_INPUT_ID = "remote-auth-password";
const OTP_INPUT_ID = "remote-auth-otp";
const OTP_HINT_ID = "remote-auth-otp-hint";
const ERROR_ALERT_ID = "remote-auth-error";

function describeAuthModeHeading(mode: WebAuthMode): { title: string; subtitle: string } {
  switch (mode) {
    case "password":
      return {
        title: "Connexion à l’instance distante",
        subtitle: "Identifiez-vous avec votre compte opérateur pour ouvrir une session sécurisée.",
      };
    case "one_time_code":
      return {
        title: "Validation par code unique",
        subtitle:
          "Saisissez le code à usage unique délivré sur la console de l’hôte distant Unleash.",
      };
    case "oidc":
      return {
        title: "Connexion unique SSO",
        subtitle:
          "Cette instance Unleash requiert une authentification auprès de votre service de connexion unique (SSO).",
      };
    case "trusted_proxy":
      return {
        title: "Authentification déléguée requise",
        subtitle:
          "L’accès est contrôlé par le proxy frontal de confiance. Aucune identité autorisée n’a été reçue.",
      };
    case "persistent_confined_ui":
      return {
        title: "Accès réservé au propriétaire du workspace",
        subtitle:
          "Ce workspace persistant est confiné par AI-Guard. Si la session a été révoquée ou arrêtée, rouvrez-le depuis Hector ou AIFM avec une identité signée valide.",
      };
    case "none":
      return {
        title: "Lien de lancement requis",
        subtitle:
          "Ouvrez le lien affiché par `unleash web serve` ou `make up`. Le jeton est aussi dans le fichier 0600 de `--launch-token-file`. Un autre compte local ne peut pas ouvrir de session.",
      };
  }
}

function describeLogoutPropagationNotice(
  propagation: WebLogoutRevocationPropagation | null,
): { readonly severity: "info" | "warning"; readonly text: string } | null {
  switch (propagation) {
    case null:
      return null;
    case "local_only":
      return {
        severity: "info",
        text: "Session locale fermée sur cette instance (portée locale seule).",
      };
    case "confirmed":
      return {
        severity: "info",
        text: "Déconnexion confirmée et propagée au registre partagé.",
      };
    case "pending_propagation":
      return {
        severity: "warning",
        text: "Session locale fermée, mais la propagation vers les autres réplicas est en attente de confirmation (reprise durable enregistrée).",
      };
    case "failed":
      return {
        severity: "warning",
        text: "Session locale fermée, mais l’enregistrement de la révocation partagée a échoué — reprise automatique non garantie sur les autres réplicas.",
      };
    case "unconfirmed":
      return {
        severity: "warning",
        text: "Session locale fermée, mais le statut de propagation globale n’a pas pu être confirmé par le serveur.",
      };
  }
}

export function RemoteAuthGate({
  authStatus,
  theme,
  onToggleTheme,
  onSubmitLogin,
  onAuthenticated,
  onRetryStatus,
  oidcLoginUrl,
  onNavigateUrl,
  postLogoutEndSessionUrl = null,
  postLogoutPropagation = null,
}: RemoteAuthGateProps) {
  const effectiveOidcLoginUrl = oidcLoginUrl ?? `${readWebBasePath()}/api/v1/auth/oidc/login`;
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [oneTimeCode, setOneTimeCode] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [invalidField, setInvalidField] = useState<InvalidField>(null);

  const usernameRef = useRef<HTMLInputElement>(null);
  const passwordRef = useRef<HTMLInputElement>(null);
  const codeRef = useRef<HTMLInputElement>(null);

  const heading = describeAuthModeHeading(authStatus.auth_mode);
  const safeEndSessionUrl =
    postLogoutEndSessionUrl !== null ? sanitizeHttpsUrl(postLogoutEndSessionUrl) : null;
  const logoutPropagationNotice = describeLogoutPropagationNotice(postLogoutPropagation);

  const navigateTo = (url: string): void => {
    if (onNavigateUrl) {
      onNavigateUrl(url);
      return;
    }
    window.location.assign(url);
  };

  const handlePasswordSubmit = async (event: SyntheticEvent<HTMLFormElement>): Promise<void> => {
    event.preventDefault();
    if (submitting) {
      return;
    }
    const trimmedUser = username.trim();
    if (trimmedUser.length === 0) {
      setErrorMessage("Saisissez votre identifiant.");
      setInvalidField("username");
      usernameRef.current?.focus();
      return;
    }
    if (password.length === 0) {
      setErrorMessage("Saisissez votre mot de passe.");
      setInvalidField("password");
      passwordRef.current?.focus();
      return;
    }
    setSubmitting(true);
    setErrorMessage(null);
    setInvalidField(null);
    try {
      const nextStatus = await onSubmitLogin({ username: trimmedUser, password });
      setPassword("");
      onAuthenticated(nextStatus);
    } catch (error) {
      const details = extractErrorDetails(error);
      setErrorMessage(
        details.message.length > 0 ? details.message : "Identifiant ou mot de passe refusé.",
      );
      setInvalidField("password");
      passwordRef.current?.focus();
    } finally {
      setSubmitting(false);
    }
  };

  const handleOtpSubmit = async (event: SyntheticEvent<HTMLFormElement>): Promise<void> => {
    event.preventDefault();
    if (submitting) {
      return;
    }
    const trimmedCode = oneTimeCode.trim();
    if (trimmedCode.length === 0) {
      setErrorMessage("Saisissez ou collez le code à usage unique.");
      setInvalidField("code");
      codeRef.current?.focus();
      return;
    }
    setSubmitting(true);
    setErrorMessage(null);
    setInvalidField(null);
    try {
      const nextStatus = await onSubmitLogin({ code: trimmedCode });
      setOneTimeCode("");
      onAuthenticated(nextStatus);
    } catch (error) {
      const details = extractErrorDetails(error);
      setErrorMessage(
        details.message.length > 0 ? details.message : "Code à usage unique invalide ou expiré.",
      );
      setInvalidField("code");
      codeRef.current?.focus();
    } finally {
      setSubmitting(false);
    }
  };

  const handleOidcLogin = (): void => {
    navigateTo(effectiveOidcLoginUrl);
  };

  const usernameHasError = errorMessage !== null && invalidField === "username";
  const passwordHasError = errorMessage !== null && invalidField === "password";
  const codeHasError = errorMessage !== null && invalidField === "code";
  const otpDescribedBy = codeHasError ? `${OTP_HINT_ID} ${ERROR_ALERT_ID}` : OTP_HINT_ID;

  return (
    <div className="remote-auth-gate" data-theme={theme} data-testid="remote-auth-gate">
      <div className="remote-auth-shell">
        <header className="remote-auth-topbar">
          <div className="remote-auth-brand">
            <span className="remote-auth-brand-prefix">OVPT</span>
            <span>Unleash</span>
            <span className="badge">
              {authStatus.remote_mode ? "Accès Web distant" : "Accès Web local"}
            </span>
          </div>
          {onToggleTheme ? (
            <button
              type="button"
              className="shell-icon-button"
              data-testid="remote-auth-theme-toggle"
              aria-label={theme === "light" ? "Activer le thème sombre" : "Activer le thème clair"}
              onClick={onToggleTheme}
            >
              <ShellIcon name={theme === "light" ? "moon" : "sun"} />
            </button>
          ) : null}
        </header>

        <main className="remote-auth-card" aria-labelledby="remote-auth-heading">
          <div className="remote-auth-header">
            <div className="remote-auth-emblem" aria-hidden="true">
              {authStatus.auth_mode === "one_time_code" ? (
                <KeyRound size={20} strokeWidth={1.85} />
              ) : authStatus.auth_mode === "oidc" ? (
                <ShieldCheck size={20} strokeWidth={1.85} />
              ) : (
                <Lock size={20} strokeWidth={1.85} />
              )}
            </div>
            <h1 id="remote-auth-heading" className="remote-auth-title">
              {heading.title}
            </h1>
            <p className="remote-auth-subtitle">{heading.subtitle}</p>
          </div>

          {logoutPropagationNotice !== null ? (
            <div
              className={
                logoutPropagationNotice.severity === "warning"
                  ? "remote-auth-alert"
                  : "remote-auth-notice"
              }
              role={logoutPropagationNotice.severity === "warning" ? "alert" : "status"}
              data-testid="logout-propagation-notice"
              data-propagation={postLogoutPropagation ?? undefined}
            >
              {logoutPropagationNotice.severity === "warning" ? <Icon name="alert" /> : null}
              <span>{logoutPropagationNotice.text}</span>
            </div>
          ) : null}

          {safeEndSessionUrl !== null ? (
            <div className="remote-auth-notice" role="status" data-testid="oidc-end-session-notice">
              <p>
                Votre session Unleash a été fermée. Vous pouvez également fermer la session auprès
                du fournisseur d’identité SSO.
              </p>
              <a
                href={safeEndSessionUrl}
                rel="noopener noreferrer"
                className="remote-auth-secondary-action"
                data-testid="oidc-end-session-link"
              >
                Fermer aussi la session SSO
              </a>
            </div>
          ) : null}

          {errorMessage !== null ? (
            <div
              id={ERROR_ALERT_ID}
              className="remote-auth-alert"
              role="alert"
              data-testid="remote-auth-error"
            >
              <Icon name="alert" />
              <span>{errorMessage}</span>
            </div>
          ) : null}

          {authStatus.auth_mode === "password" ? (
            <form
              className="remote-auth-form"
              onSubmit={(event) => {
                void handlePasswordSubmit(event);
              }}
              noValidate
              data-testid="remote-auth-password-form"
            >
              <div className="remote-auth-field">
                <label htmlFor={USERNAME_INPUT_ID} className="remote-auth-label">
                  Identifiant
                </label>
                <input
                  ref={usernameRef}
                  id={USERNAME_INPUT_ID}
                  name="username"
                  type="text"
                  className="remote-auth-input"
                  autoComplete="username"
                  spellCheck={false}
                  autoCapitalize="none"
                  autoCorrect="off"
                  enterKeyHint="next"
                  required
                  value={username}
                  aria-invalid={usernameHasError ? "true" : "false"}
                  aria-describedby={usernameHasError ? ERROR_ALERT_ID : undefined}
                  onChange={(event) => {
                    setUsername(event.currentTarget.value);
                    if (invalidField === "username") {
                      setInvalidField(null);
                      setErrorMessage(null);
                    }
                  }}
                />
              </div>

              <div className="remote-auth-field">
                <label htmlFor={PASSWORD_INPUT_ID} className="remote-auth-label">
                  Mot de passe
                </label>
                <div className="remote-auth-password-row">
                  <input
                    ref={passwordRef}
                    id={PASSWORD_INPUT_ID}
                    name="password"
                    type={showPassword ? "text" : "password"}
                    className="remote-auth-input"
                    autoComplete="current-password"
                    spellCheck={false}
                    autoCapitalize="none"
                    autoCorrect="off"
                    enterKeyHint="done"
                    required
                    value={password}
                    aria-invalid={passwordHasError ? "true" : "false"}
                    aria-describedby={passwordHasError ? ERROR_ALERT_ID : undefined}
                    onChange={(event) => {
                      setPassword(event.currentTarget.value);
                      if (invalidField === "password") {
                        setInvalidField(null);
                        setErrorMessage(null);
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="remote-auth-toggle"
                    aria-pressed={showPassword}
                    aria-controls={PASSWORD_INPUT_ID}
                    aria-label={
                      showPassword ? "Masquer le mot de passe" : "Afficher le mot de passe"
                    }
                    data-testid="remote-auth-password-toggle"
                    onClick={() => {
                      setShowPassword((current) => !current);
                    }}
                  >
                    {showPassword ? (
                      <EyeOff size={15} strokeWidth={1.85} aria-hidden="true" />
                    ) : (
                      <Eye size={15} strokeWidth={1.85} aria-hidden="true" />
                    )}
                    <span>{showPassword ? "Masquer" : "Afficher"}</span>
                  </button>
                </div>
              </div>

              <button
                type="submit"
                className="remote-auth-submit"
                disabled={submitting}
                aria-busy={submitting}
                data-testid="remote-auth-submit"
              >
                <LogIn size={16} strokeWidth={2} aria-hidden="true" />
                <span>{submitting ? "Connexion en cours…" : "Se connecter"}</span>
              </button>
            </form>
          ) : authStatus.auth_mode === "one_time_code" ? (
            <form
              className="remote-auth-form"
              onSubmit={(event) => {
                void handleOtpSubmit(event);
              }}
              noValidate
              data-testid="remote-auth-otp-form"
            >
              <div className="remote-auth-field">
                <label htmlFor={OTP_INPUT_ID} className="remote-auth-label">
                  Code à usage unique
                </label>
                <p id={OTP_HINT_ID} className="remote-auth-hint">
                  Copiez-collez le code affiché par l’hôte distant. Il expire automatiquement après
                  son délai de validité.
                </p>
                <input
                  ref={codeRef}
                  id={OTP_INPUT_ID}
                  name="one-time-code"
                  type="text"
                  inputMode="text"
                  className="remote-auth-input remote-auth-otp-input"
                  autoComplete="one-time-code"
                  spellCheck={false}
                  autoCapitalize="none"
                  autoCorrect="off"
                  enterKeyHint="done"
                  required
                  value={oneTimeCode}
                  aria-invalid={codeHasError ? "true" : "false"}
                  aria-describedby={otpDescribedBy}
                  onChange={(event) => {
                    setOneTimeCode(event.currentTarget.value);
                    if (invalidField === "code") {
                      setInvalidField(null);
                      setErrorMessage(null);
                    }
                  }}
                />
              </div>

              <button
                type="submit"
                className="remote-auth-submit"
                disabled={submitting}
                aria-busy={submitting}
                data-testid="remote-auth-submit"
              >
                <KeyRound size={16} strokeWidth={2} aria-hidden="true" />
                <span>{submitting ? "Vérification en cours…" : "Valider le code"}</span>
              </button>
            </form>
          ) : authStatus.auth_mode === "oidc" ? (
            <div className="remote-auth-form" data-testid="remote-auth-oidc-panel">
              <button
                type="button"
                className="remote-auth-submit"
                onClick={handleOidcLogin}
                data-testid="remote-auth-oidc-button"
              >
                <ShieldCheck size={17} strokeWidth={2} aria-hidden="true" />
                <span>Se connecter avec SSO</span>
              </button>
            </div>
          ) : (
            <div className="remote-auth-form" data-testid="remote-auth-proxy-panel">
              <button
                type="button"
                className="remote-auth-submit"
                onClick={() => {
                  void onRetryStatus();
                }}
                data-testid="remote-auth-retry-button"
              >
                <RefreshCw size={16} strokeWidth={2} aria-hidden="true" />
                <span>Vérifier la session</span>
              </button>
              {authStatus.auth_mode === "persistent_confined_ui" &&
              authStatus.persistent_workspace?.return_url ? (
                <a
                  href={sanitizeHttpsUrl(authStatus.persistent_workspace.return_url) ?? undefined}
                  rel="noopener noreferrer"
                  className="remote-auth-secondary-action"
                  data-testid="remote-auth-workspace-return-link"
                >
                  Retour vers Hector / AIFM
                </a>
              ) : null}
            </div>
          )}

          <footer className="remote-auth-footer">
            <div className="remote-auth-pillars" aria-label="Garanties de sécurité">
              <span className="remote-auth-pillar">
                <Lock size={12} strokeWidth={2} aria-hidden="true" />
                Cookie HttpOnly
              </span>
              <span className="remote-auth-pillar">
                <ShieldCheck size={12} strokeWidth={2} aria-hidden="true" />
                Zéro secret navigateur
              </span>
            </div>
            <p>
              Session protégée par cookie HttpOnly côté serveur — aucun jeton ni mot de passe n’est
              enregistré dans le navigateur.
            </p>
            {!authStatus.capabilities.secret_write_only ? (
              <p>
                Les secrets fournisseurs restent gérés côté hôte/sandbox et sont désactivés dans le
                navigateur par défaut.
              </p>
            ) : null}
          </footer>
        </main>

        <p className="remote-auth-motto">Omnia Vincit Progressus Technologicus</p>
      </div>
    </div>
  );
}

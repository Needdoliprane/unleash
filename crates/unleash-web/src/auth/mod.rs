// SPDX-License-Identifier: Apache-2.0
//! Orchestration des 5 profils d'authentification d'`unleash-web` (`ADR-27`).
//!
//! Expose les contrats JSON exacts attendus par `apps/gui-renderer/src/ipc/webBridge.ts` :
//! - [`WebAuthStatus`] (`GET /api/v1/auth/status`, `POST /api/v1/auth/login`)
//! - [`WebLogoutResult`] (`POST /api/v1/auth/logout`)
//! - [`WebLoginPayload`] (`POST /api/v1/auth/login`)

pub mod aiguard_proxy;
pub mod oidc;
mod oidc_tx;
pub mod otp;
pub mod password;
pub mod proxy;

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use zeroize::Zeroizing;

use crate::auth::aiguard_proxy::AiGuardProxyAuthenticator;
use crate::auth::oidc::OidcAuthenticator;
use crate::auth::otp::OtpAuthenticator;
use crate::auth::password::PasswordAuthenticator;
use crate::auth::proxy::TrustedProxyAuthenticator;
use crate::config::{AuthMode, ValidatedConfig};
use crate::error::WebError;

/// Métadonnées non secrètes d'un workspace persistant confiné `ai-guard` (`Mandat 42`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentWorkspaceStatus {
    /// Identifiant UUID du workspace.
    pub workspace_id: String,
    /// Identifiant UUID du tenant propriétaire.
    pub tenant_id: String,
    /// Libellé humain du workspace affiché dans le bandeau supérieur.
    pub label: String,
    /// URL `https://` optionnelle de retour vers Hector / AIFM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_url: Option<String>,
    /// Mode `GuardPort` en vigueur (`required_fail_closed`).
    pub guardport_mode: String,
    /// Indique si le Relais LLM AIFM C14 Zero-Secret est actif.
    pub c14_relay_configured: bool,
    /// Identifiant de profil modèle souverain C14 actif.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_profile_id: Option<String>,
    /// Indique si la saisie de clés API locales est autorisée (`false` par défaut en mode confiné).
    pub allow_local_api_keys: bool,
    /// Identifiant UUID optionnel du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<String>,
    /// Slug canonique optionnel du workspace métier/données (`ws-rh`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_slug: Option<String>,
    /// Libellé humain lisible du workspace métier/données (jamais un UUID brut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_label: Option<String>,
    /// Indique si la lecture seule du workspace commun `public` est autorisée.
    #[serde(default)]
    pub allow_public_workspace_read: bool,
}

/// Périmètre Workspace métier/données actif exposé au renderer (`ovpt.workspaces.v1`, Mandat 55).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataWorkspaceScopeStatus {
    /// Identifiant UUID optionnel du workspace métier (utilisé pour l'audit/header, jamais affiché brut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// Slug canonique du workspace actif (`ws-rh`, `public`, etc.).
    pub slug: String,
    /// Libellé humain lisible affiché dans l'UI (ex. « Ressources Humaines »).
    pub label: String,
    /// Indique si la lecture seule du workspace commun `public` est autorisée.
    pub allow_public_workspace_read: bool,
    /// `true` lorsque la session est confinée à un unique workspace (mode Atelier AI-Guard).
    pub confined: bool,
    /// Liste des slugs de workspaces autorisés pour la session (mode Web autonome OIDC Keycloak).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorized_workspaces: Vec<String>,
}

/// Capacités locales exposées au renderer dans `/api/v1/auth/status`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Contrat JSON exact de WebCapabilities aligné avec apps/gui-renderer/src/ipc/webBridge.ts"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebCapabilities {
    /// `true` uniquement si `allow_web_secret_write_only = true` sous HTTPS + auth forte.
    pub secret_write_only: bool,
    /// OAuth connecteurs loopback reste local (`false` en mode distant tant que non qualifié).
    pub remote_oauth: bool,
    /// `true` lorsque l'instance impose un fonctionnement souverain/airgap sans appel cloud externe
    /// (`OVPT_STACK=airgap`, `AIFM_ALLOW_EXTERNAL=false`, `AIFM_EGRESS_CLOUD_ALLOWED=false`,
    /// ou endpoint confiné Airgap `UNLEASH_C14_RELAY_URL` / `UNLEASH_GUARD_URL` / `return_url` / `public_origin`).
    #[serde(default)]
    pub local_only_enforced: bool,
    /// `true` lorsque `OPENROUTER_FREE_ONLY=true` interdit tout modèle `OpenRouter` non `:free` (`AUD-P5-UNLEASH-003`).
    #[serde(default)]
    pub openrouter_free_only: bool,
}

/// Réponse JSON canonique de `GET /api/v1/auth/status` et `POST /api/v1/auth/login`.
///
/// Alignée champ pour champ sur `WebAuthStatus` dans `apps/gui-renderer/src/ipc/webBridge.ts`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Contrat JSON exact de WebAuthStatus attendu par apps/gui-renderer/src/ipc/webBridge.ts"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebAuthStatus {
    /// Mode d'authentification actif (`none`, `one_time_code`, `password`, `oidc`, `trusted_proxy`).
    pub auth_mode: AuthMode,
    /// `true` si la session courante est authentifiée.
    pub authenticated: bool,
    /// Étiquette non secrète de l'acteur connecté (`null` hors session).
    pub actor_label: Option<String>,
    /// Nom d'affichage humain non technique (`null` hors session ou si non disponible).
    #[serde(default)]
    pub display_name: Option<String>,
    /// `true` lorsque la session authentifiée est en lecture seule (`viewer`, `CDX-UNL-008`).
    #[serde(default)]
    pub read_only: bool,
    /// Jeton CSRF associé à la session (ou pré-auth), `null` si aucun cookie émis.
    pub csrf_token: Option<String>,
    /// `true` en mode `none` distant opt-in (affiche le bandeau permanent dans l'UI).
    pub unauthenticated_remote_warning: bool,
    /// `true` lorsque l'hôte sert une exposition distante.
    pub remote_mode: bool,
    /// Toujours `true` : rappelle que `navigator.clipboard` exige un contexte sécurisé.
    pub secure_context_required_for_clipboard: bool,
    /// Capacités locales autorisées sur cette instance.
    pub capabilities: WebCapabilities,
    /// Métadonnées du workspace persistant confiné lorsqu'`auth_mode == persistent_confined_ui`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_workspace: Option<PersistentWorkspaceStatus>,
    /// URL publique optionnelle d'OVPT Scribe (`OVPT_SCRIBE_PUBLIC_URL`, HTTPS ou loopback)
    /// pour ouvrir les documents AIFM référencés dans Knowledge Studio (`#doc/<doc_id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scribe_public_url: Option<String>,
    /// Périmètre Workspace métier/données actif (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_scope: Option<DataWorkspaceScopeStatus>,
}

/// Valide et normalise une URL publique optionnelle OVPT Scribe (`OVPT_SCRIBE_PUBLIC_URL`).
///
/// Politique fail-closed : accepte uniquement `https://` ou `http://` sur loopback
/// (`127.0.0.1`, `localhost`, `[::1]`), sans identifiants intégrés, caractères de contrôle,
/// requête ni fragment, et supprime les `/` finaux.
#[must_use]
pub fn sanitize_scribe_public_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?;
    let allowed = match parsed.scheme() {
        "https" => true,
        "http" => matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]"),
        _ => false,
    };
    if !allowed {
        return None;
    }
    Some(parsed.as_str().trim_end_matches('/').to_owned())
}

/// Réponse JSON canonique de `POST /api/v1/auth/logout`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebLogoutResult {
    /// Toujours `true` après révocation de la session locale serveur.
    pub logged_out: bool,
    /// URL HTTPS optionnelle de fin de session OIDC (`end_session_endpoint`).
    pub end_session_url: Option<String>,
    /// Confirmation explicite de portée locale ou de propagation au registre partagé (`ASTRA-144`).
    pub revocation_propagation: crate::session::RevocationPropagation,
}

/// Champ secret zéroïsé dans les requêtes de login (jamais affiché en `Debug`).
pub struct RedactedLoginField(Zeroizing<String>);

impl RedactedLoginField {
    /// Retourne le contenu zéroïsé consommable une seule fois.
    #[must_use]
    pub fn into_zeroizing(self) -> Zeroizing<String> {
        self.0
    }
}

impl fmt::Debug for RedactedLoginField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl<'de> Deserialize<'de> for RedactedLoginField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(Self(Zeroizing::new(raw)))
    }
}

/// Charge utile JSON fermée acceptée par `POST /api/v1/auth/login`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum WebLoginPayload {
    /// Authentification `password` (`username` + `password`).
    Password(PasswordLoginPayload),
    /// Authentification `one_time_code` (`code`).
    OneTimeCode(OtpLoginPayload),
}

/// Charge utile fermée pour `auth_mode = "password"`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordLoginPayload {
    /// Identifiant utilisateur.
    pub username: String,
    /// Mot de passe en mémoire zéroïsée.
    pub password: RedactedLoginField,
}

/// Charge utile fermée pour `auth_mode = "one_time_code"`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtpLoginPayload {
    /// Code unique en mémoire zéroïsée.
    pub code: RedactedLoginField,
}

/// Moteur d'authentification instancié selon [`AuthMode`].
#[derive(Debug)]
pub enum AuthRuntime {
    /// Mode `none` (local loopback ou distant opt-in explicite).
    None {
        /// `true` si exposé hors loopback avec `allow_unauthenticated_remote = true`.
        unauthenticated_remote: bool,
        /// OPUS-024 : empreinte SHA-256 du jeton de lancement exigé en loopback (`None` en distant opt-in).
        launch_token_sha256: Option<[u8; 32]>,
    },
    /// Mode `one_time_code`.
    OneTimeCode(OtpAuthenticator),
    /// Mode `password` Argon2id.
    Password(PasswordAuthenticator),
    /// Mode `oidc` (Keycloak Authorization Code + PKCE S256).
    Oidc(Box<OidcAuthenticator>),
    /// Mode `trusted_proxy`.
    TrustedProxy(TrustedProxyAuthenticator),
    /// Mode opt-in `persistent_confined_ui` (passerelle signée HMAC `ai-guard`).
    PersistentConfinedUi(AiGuardProxyAuthenticator),
}

impl AuthRuntime {
    /// Construit le moteur d'authentification à partir d'une [`ValidatedConfig`].
    ///
    /// En mode `one_time_code`, retourne également le code unique initial destiné à l'opérateur
    /// (jamais conservé en clair ni écrit dans les logs `tracing`).
    ///
    /// # Errors
    /// Retourne [`WebError`] si l'initialisation crypto/TLS/OTP échoue.
    pub fn from_validated(
        validated: &ValidatedConfig,
    ) -> Result<(Self, Option<Zeroizing<String>>), WebError> {
        match validated.config.auth_mode {
            AuthMode::None => {
                let unauthenticated_remote =
                    validated.remote_mode && validated.config.allow_unauthenticated_remote;
                // OPUS-024 : le daemon n'admet que le même UID ; en loopback, seul le porteur du
                // jeton de lancement (fichier 0600 ou fragment d'URL) obtient une auto-session.
                let launch_token = if unauthenticated_remote {
                    None
                } else {
                    Some(crate::session::generate_random_token_256()?)
                };
                let launch_token_sha256 = launch_token
                    .as_ref()
                    .map(|t| crate::session::sha256_digest(t.as_bytes()));
                Ok((
                    Self::None {
                        unauthenticated_remote,
                        launch_token_sha256,
                    },
                    launch_token,
                ))
            }
            AuthMode::OneTimeCode => {
                let otp_cfg = validated
                    .config
                    .auth
                    .one_time_code
                    .clone()
                    .unwrap_or_default();
                let (otp, initial_code) = OtpAuthenticator::generate(&otp_cfg)?;
                Ok((Self::OneTimeCode(otp), Some(initial_code)))
            }
            AuthMode::Password => {
                let pw_cfg = validated.config.auth.password.as_ref().ok_or_else(|| {
                    WebError::Auth(String::from("configuration [web.auth.password] absente"))
                })?;
                let hash = validated
                    .password_hash
                    .clone()
                    .ok_or_else(|| WebError::Auth(String::from("hash Argon2id non chargé")))?;
                let auth = PasswordAuthenticator::new(pw_cfg.username.clone(), hash)?;
                Ok((Self::Password(auth), None))
            }
            AuthMode::Oidc => {
                let oidc_cfg = validated.config.auth.oidc.clone().ok_or_else(|| {
                    WebError::Auth(String::from("configuration [web.auth.oidc] absente"))
                })?;
                let auth = OidcAuthenticator::new(
                    oidc_cfg,
                    validated.oidc_client_secret.clone(),
                    validated.oidc_ca_pem.as_deref(),
                    validated.session_signing_key.as_deref().map(Vec::as_slice),
                )?;
                Ok((Self::Oidc(Box::new(auth)), None))
            }
            AuthMode::TrustedProxy => {
                let tp_cfg = validated
                    .config
                    .auth
                    .trusted_proxy
                    .clone()
                    .unwrap_or_default();
                Ok((
                    Self::TrustedProxy(TrustedProxyAuthenticator::new(tp_cfg)),
                    None,
                ))
            }
            AuthMode::PersistentConfinedUi => {
                let pc_cfg = validated
                    .config
                    .auth
                    .persistent_confined_ui
                    .clone()
                    .ok_or_else(|| {
                        WebError::Auth(String::from(
                            "configuration [web.auth.persistent_confined_ui] absente",
                        ))
                    })?;
                let key = validated
                    .aiguard_proxy_hmac_key
                    .clone()
                    .ok_or_else(|| WebError::Auth(String::from("clé HMAC ai-guard non chargée")))?;
                Ok((
                    Self::PersistentConfinedUi(AiGuardProxyAuthenticator::new(pc_cfg, key)?),
                    None,
                ))
            }
        }
    }

    /// Retourne le mode d'authentification correspondant.
    #[must_use]
    pub const fn mode(&self) -> AuthMode {
        match self {
            Self::None { .. } => AuthMode::None,
            Self::OneTimeCode(_) => AuthMode::OneTimeCode,
            Self::Password(_) => AuthMode::Password,
            Self::Oidc(_) => AuthMode::Oidc,
            Self::TrustedProxy(_) => AuthMode::TrustedProxy,
            Self::PersistentConfinedUi(_) => AuthMode::PersistentConfinedUi,
        }
    }

    /// Indique si le bandeau d'avertissement `unauthenticated_remote_warning` doit être affiché.
    #[must_use]
    pub const fn unauthenticated_remote_warning(&self) -> bool {
        matches!(
            self,
            Self::None {
                unauthenticated_remote: true,
                ..
            }
        )
    }
}

#[cfg(test)]
mod scribe_url_tests {
    use super::sanitize_scribe_public_url;

    #[test]
    fn accepts_https_and_loopback_http_and_rejects_unsafe_urls() {
        assert_eq!(
            sanitize_scribe_public_url("https://scribe.ovpt.test/"),
            Some(String::from("https://scribe.ovpt.test"))
        );
        assert_eq!(
            sanitize_scribe_public_url("http://127.0.0.1:18448/app/"),
            Some(String::from("http://127.0.0.1:18448/app"))
        );
        assert_eq!(sanitize_scribe_public_url("http://scribe.ovpt.test"), None);
        assert_eq!(sanitize_scribe_public_url("javascript:alert(1)"), None);
        assert_eq!(
            sanitize_scribe_public_url("https://user:pass@scribe.ovpt.test"),
            None
        );
        assert_eq!(
            sanitize_scribe_public_url("https://scribe.ovpt.test/#frag"),
            None
        );
        assert_eq!(sanitize_scribe_public_url("   "), None);
    }
}

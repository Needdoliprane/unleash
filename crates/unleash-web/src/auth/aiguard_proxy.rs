// SPDX-License-Identifier: Apache-2.0
//! Authentification cryptographique déléguée par la passerelle `ai-guard` (`Mandat 42` /
//! `aifm.persistent-workspace.v1`, alignée octet pour octet sur `ai-guard` `src/api/ui_proxy.rs`
//! et `src/aifm/persistent_workspaces.rs`).
//!
//! Contrat filaire vérifié en temps constant (`HMAC-SHA256`) :
//! - Domaine : `aiguard.ui_proxy.identity.v1\0`
//! - Message canonique :
//!   `domain || tenant_id || "\n" || owner_principal_id || "\n" || owner_display_name || "\n" || workspace_id || "\n" || generation || "\n" || ts_unix`
//! - En-têtes HTTP requis :
//!   - `x-aiguard-tenant-id`
//!   - `x-aiguard-owner-principal`
//!   - `x-aiguard-owner-display-name`
//!   - `x-aiguard-workspace-id`
//!   - `x-aiguard-generation`
//!   - `x-aiguard-auth-ts`
//!   - `x-aiguard-auth-sig` (hexadécimal `HMAC-SHA256`, 64 caractères)
//!
//! Politique fail-closed :
//! - En-tête manquant/malformé, signature invalide ou horodatage expiré → **`401 Unauthorized`**.
//! - Signature valide mais `tenant_id`, `workspace_id` ou `owner_principal_id` différent de la
//!   cible épinglée au démarrage → **`403 Forbidden`**.
//! - Aucun cookie requis côté `unleash-web` (`ai-guard` retire `Cookie` et `Set-Cookie`) :
//!   le jeton `X-Unleash-CSRF` est dérivé par `HMAC-SHA256` avec une clé éphémère par démarrage
//!   liée à `(tenant_id, owner_principal_id, workspace_id, generation)`.

use std::fmt;

use http::HeaderMap;
use ring::hmac;
use subtle::ConstantTimeEq as _;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::config::PersistentConfinedUiConfig;
use crate::error::{HttpApiError, WebError};

/// Domaine cryptographique canonique v1 des en-têtes d'identité signés par `ai-guard`.
pub const AIGUARD_PROXY_IDENTITY_HMAC_DOMAIN: &[u8] = b"aiguard.ui_proxy.identity.v1\0";

/// Domaine cryptographique canonique v2 incluant `x-aiguard-data-workspace-id` (`ovpt.workspaces.v1`, Mandat 55).
pub const AIGUARD_PROXY_IDENTITY_HMAC_DOMAIN_V2: &[u8] = b"aiguard.ui_proxy.identity.v2\0";

/// Domaine interne de dérivation du jeton CSRF sans cookie par session AI-Guard.
const PERSISTENT_UI_CSRF_DOMAIN: &[u8] = b"unleash.persistent_ui.csrf.v1\0";

/// En-tête `tenant_id` signé par `ai-guard`.
pub const HEADER_AIGUARD_TENANT_ID: &str = "x-aiguard-tenant-id";
/// En-tête `owner_principal_id` signé par `ai-guard`.
pub const HEADER_AIGUARD_OWNER_PRINCIPAL: &str = "x-aiguard-owner-principal";
/// En-tête `owner_display_name` signé par `ai-guard`.
pub const HEADER_AIGUARD_OWNER_DISPLAY_NAME: &str = "x-aiguard-owner-display-name";
/// En-tête `workspace_id` (Atelier persistant) signé par `ai-guard`.
pub const HEADER_AIGUARD_WORKSPACE_ID: &str = "x-aiguard-workspace-id";
/// En-tête `data_workspace_id` (Workspace métier/données `ovpt.workspaces.v1`, Mandat 55) signé par `ai-guard`.
pub const HEADER_AIGUARD_DATA_WORKSPACE_ID: &str = "x-aiguard-data-workspace-id";
/// En-tête `generation` de session signé par `ai-guard`.
pub const HEADER_AIGUARD_GENERATION: &str = "x-aiguard-generation";
/// En-tête d'horodatage Unix (secondes) signé par `ai-guard`.
pub const HEADER_AIGUARD_AUTH_TS: &str = "x-aiguard-auth-ts";
/// En-tête de signature hexadécimale `HMAC-SHA256` produite par `ai-guard`.
pub const HEADER_AIGUARD_AUTH_SIG: &str = "x-aiguard-auth-sig";

/// Identité propriétaire vérifiée cryptographiquement pour une requête `persistent_confined_ui`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAiGuardIdentity {
    /// Identifiant canonique transmis au daemon (`aiguard:<owner_principal_id>`).
    pub actor_label: String,
    /// Nom d'affichage humain non technique.
    pub display_name: Option<String>,
    /// Identifiant stable de session pour les quotas SSE (`aiguard-ws:<workspace>:<generation>`).
    pub session_id: String,
    /// Jeton `X-Unleash-CSRF` déterministe par démarrage et génération (zéro cookie requis).
    pub csrf_token: Zeroizing<String>,
    /// Génération de session proxy signée par `ai-guard`.
    pub generation: u64,
    /// Identifiant UUID vérifié du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    pub data_workspace_id: Option<Uuid>,
}

/// Vérificateur HMAC-SHA256 des requêtes relayées par la passerelle `ai-guard`.
pub struct AiGuardProxyAuthenticator {
    config: PersistentConfinedUiConfig,
    hmac_key: Zeroizing<Vec<u8>>,
    csrf_secret: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for AiGuardProxyAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiGuardProxyAuthenticator")
            .field("workspace_id", &self.config.workspace_id)
            .field("tenant_id", &self.config.tenant_id)
            .field("owner_principal_id", &self.config.owner_principal_id)
            .field("max_clock_skew_secs", &self.config.max_clock_skew_secs)
            .field("hmac_key", &"[REDACTED]")
            .field("csrf_secret", &"[REDACTED]")
            .finish()
    }
}

impl AiGuardProxyAuthenticator {
    /// Construit le vérificateur à partir de la configuration validée et de la clé HMAC décodée.
    ///
    /// # Errors
    /// Retourne [`WebError::Auth`] si la source d'entropie CSRF échoue ou si la clé est trop courte.
    pub fn new(
        config: PersistentConfinedUiConfig,
        hmac_key: Zeroizing<Vec<u8>>,
    ) -> Result<Self, WebError> {
        if hmac_key.len() < 32 {
            return Err(WebError::Auth(String::from(
                "clé HMAC ai-guard trop courte (minimum 32 octets)",
            )));
        }
        let mut csrf_bytes = [0u8; 32];
        getrandom::fill(&mut csrf_bytes)
            .map_err(|err| WebError::Auth(format!("échec RNG clé CSRF persistent_ui : {err}")))?;
        Ok(Self {
            config,
            hmac_key,
            csrf_secret: Zeroizing::new(csrf_bytes),
        })
    }

    /// Retourne la configuration associée à ce workspace confiné.
    #[must_use]
    pub fn config(&self) -> &PersistentConfinedUiConfig {
        &self.config
    }

    /// Vérifie cryptographiquement les en-têtes `x-aiguard-*` à l'horodatage courant UTC.
    ///
    /// # Errors
    /// - `401 Unauthorized` si un en-tête manque, est malformé, expiré ou si la signature HMAC échoue.
    /// - `403 Forbidden` si la signature est valide mais que `tenant_id`, `workspace_id` ou
    ///   `owner_principal_id` ne correspond pas au propriétaire épinglé de ce workspace.
    pub(crate) fn verify_headers(
        &self,
        headers: &HeaderMap,
    ) -> Result<VerifiedAiGuardIdentity, HttpApiError> {
        let now_unix = chrono::Utc::now().timestamp();
        self.verify_headers_at(headers, now_unix)
    }

    /// Variante déterministe avec horodatage injecté (tests).
    ///
    /// # Errors
    /// Retourne `401` (signature/horodatage/en-tête invalide) ou `403` (propriétaire/tenant/workspace divergent).
    pub(crate) fn verify_headers_at(
        &self,
        headers: &HeaderMap,
        now_unix: i64,
    ) -> Result<VerifiedAiGuardIdentity, HttpApiError> {
        let raw_tenant = extract_single_header(headers, HEADER_AIGUARD_TENANT_ID, false)?;
        let raw_owner = extract_single_header(headers, HEADER_AIGUARD_OWNER_PRINCIPAL, false)?;
        let raw_display = extract_single_header(headers, HEADER_AIGUARD_OWNER_DISPLAY_NAME, true)?;
        let raw_workspace = extract_single_header(headers, HEADER_AIGUARD_WORKSPACE_ID, false)?;
        let raw_gen = extract_single_header(headers, HEADER_AIGUARD_GENERATION, false)?;
        let raw_ts = extract_single_header(headers, HEADER_AIGUARD_AUTH_TS, false)?;
        let raw_sig = extract_single_header(headers, HEADER_AIGUARD_AUTH_SIG, false)?;
        let raw_data_workspace =
            extract_optional_single_header(headers, HEADER_AIGUARD_DATA_WORKSPACE_ID)?;

        let tenant_id = Uuid::parse_str(raw_tenant)
            .map_err(|_| HttpApiError::unauthorized("En-tête x-aiguard-tenant-id invalide."))?;
        let workspace_id = Uuid::parse_str(raw_workspace)
            .map_err(|_| HttpApiError::unauthorized("En-tête x-aiguard-workspace-id invalide."))?;
        let header_data_workspace_id = Self::parse_data_workspace_header(raw_data_workspace)?;
        let generation = raw_gen
            .parse::<u64>()
            .map_err(|_| HttpApiError::unauthorized("En-tête x-aiguard-generation invalide."))?;
        let ts_unix = raw_ts
            .parse::<i64>()
            .map_err(|_| HttpApiError::unauthorized("En-tête x-aiguard-auth-ts invalide."))?;

        let presented_sig_bytes = hex::decode(raw_sig).map_err(|_| {
            HttpApiError::unauthorized("Signature x-aiguard-auth-sig hexadécimale invalide.")
        })?;
        if presented_sig_bytes.len() != 32 {
            return Err(HttpApiError::unauthorized(
                "Signature x-aiguard-auth-sig de taille invalide.",
            ));
        }

        if !self.verify_hmac_signature(
            tenant_id,
            raw_owner,
            raw_display,
            workspace_id,
            generation,
            ts_unix,
            header_data_workspace_id,
            &presented_sig_bytes,
        ) {
            return Err(HttpApiError::unauthorized(
                "Signature cryptographique AI-Guard invalide.",
            ));
        }

        // Vérification anti-rejeu temporel (fenêtre symétrique bornée).
        let max_skew = i64::try_from(self.config.max_clock_skew_secs).unwrap_or(300);
        let delta = now_unix.saturating_sub(ts_unix).abs();
        if delta > max_skew {
            return Err(HttpApiError::unauthorized(
                "Horodatage d'identité AI-Guard expiré ou hors tolérance.",
            ));
        }

        // Étanchéité stricte (zero IDOR) : la signature est valide, vérifier la cible exacte.
        if tenant_id != self.config.tenant_id {
            return Err(HttpApiError::forbidden(
                "Accès refusé : tenant AI-Guard non autorisé sur ce workspace.",
            ));
        }
        if workspace_id != self.config.workspace_id {
            return Err(HttpApiError::forbidden(
                "Accès refusé : identifiant de workspace AI-Guard incompatible.",
            ));
        }
        if !bool::from(
            raw_owner
                .as_bytes()
                .ct_eq(self.config.owner_principal_id.as_bytes()),
        ) {
            return Err(HttpApiError::forbidden(
                "Accès refusé : seul le propriétaire du workspace peut ouvrir cette interface.",
            ));
        }

        // Mandat 55 (ovpt.workspaces.v1) : cohérence stricte fail-closed HTTP 403 entre
        // AIGUARD_DATA_WORKSPACE_ID (config démarrage) et X-AIGuard-Data-Workspace-Id.
        self.enforce_data_workspace_match(header_data_workspace_id)?;

        let display_name = sanitize_display_name(raw_display);
        let csrf_token = self.derive_csrf_token(tenant_id, raw_owner, workspace_id, generation);
        let actor_label = format!("aiguard:{raw_owner}");
        let session_id = format!("aiguard-ws:{workspace_id}:{generation}");

        Ok(VerifiedAiGuardIdentity {
            actor_label,
            display_name,
            session_id,
            csrf_token,
            generation,
            data_workspace_id: header_data_workspace_id.or(self.config.data_workspace_id),
        })
    }

    fn parse_data_workspace_header(
        raw_data_workspace: Option<&str>,
    ) -> Result<Option<Uuid>, HttpApiError> {
        match raw_data_workspace {
            Some(raw) => {
                let parsed = Uuid::parse_str(raw).ok().filter(|id| !id.is_nil());
                if parsed.is_none() {
                    return Err(HttpApiError::forbidden(
                        "Accès refusé : en-tête x-aiguard-data-workspace-id invalide ou nul.",
                    ));
                }
                Ok(parsed)
            }
            None => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_hmac_signature(
        &self,
        tenant_id: Uuid,
        raw_owner: &str,
        raw_display: &str,
        workspace_id: Uuid,
        generation: u64,
        ts_unix: i64,
        header_data_workspace_id: Option<Uuid>,
        presented_sig_bytes: &[u8],
    ) -> bool {
        // ASTRA-075 : une seule représentation contractuelle par contexte (aucun repli v1 quand
        // l'en-tête `x-aiguard-data-workspace-id` est présent).
        if let Some(data_ws) = header_data_workspace_id {
            let expected_sig_v2 = compute_aiguard_identity_hmac_v2(
                &self.hmac_key,
                tenant_id,
                raw_owner,
                raw_display,
                workspace_id,
                generation,
                ts_unix,
                data_ws,
            );
            return bool::from(expected_sig_v2.as_ref().ct_eq(presented_sig_bytes));
        }
        let expected_sig_v1 = compute_aiguard_identity_hmac(
            &self.hmac_key,
            tenant_id,
            raw_owner,
            raw_display,
            workspace_id,
            generation,
            ts_unix,
        );
        bool::from(expected_sig_v1.as_ref().ct_eq(presented_sig_bytes))
    }

    fn enforce_data_workspace_match(
        &self,
        header_data_workspace_id: Option<Uuid>,
    ) -> Result<(), HttpApiError> {
        if let Some(expected_data_ws) = self.config.data_workspace_id {
            match header_data_workspace_id {
                Some(actual_data_ws) if actual_data_ws == expected_data_ws => {}
                Some(_) => {
                    return Err(HttpApiError::forbidden(
                        "Accès refusé : x-aiguard-data-workspace-id divergent du workspace métier verrouillé au démarrage.",
                    ));
                }
                None => {
                    return Err(HttpApiError::forbidden(
                        "Accès refusé : en-tête x-aiguard-data-workspace-id obligatoire absent.",
                    ));
                }
            }
        }
        Ok(())
    }

    fn derive_csrf_token(
        &self,
        tenant_id: Uuid,
        owner_principal_id: &str,
        workspace_id: Uuid,
        generation: u64,
    ) -> Zeroizing<String> {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.csrf_secret.as_ref());
        let mut ctx = hmac::Context::with_key(&key);
        ctx.update(PERSISTENT_UI_CSRF_DOMAIN);
        ctx.update(tenant_id.to_string().as_bytes());
        ctx.update(b"\n");
        ctx.update(owner_principal_id.as_bytes());
        ctx.update(b"\n");
        ctx.update(workspace_id.to_string().as_bytes());
        ctx.update(b"\n");
        ctx.update(generation.to_string().as_bytes());
        let tag = ctx.sign();
        Zeroizing::new(hex::encode(tag.as_ref()))
    }
}

/// Calcule le tag `HMAC-SHA256` canonique `aiguard.ui_proxy.identity.v1\0`.
///
/// Aligné octet pour octet sur `ai-guard::aifm::persistent_workspaces::sign_proxy_identity_headers`.
#[must_use]
pub fn compute_aiguard_identity_hmac(
    hmac_key: &[u8],
    tenant_id: Uuid,
    owner_principal_id: &str,
    owner_display_name: &str,
    workspace_id: Uuid,
    generation: u64,
    ts_unix: i64,
) -> hmac::Tag {
    let key = hmac::Key::new(hmac::HMAC_SHA256, hmac_key);
    let mut ctx = hmac::Context::with_key(&key);
    ctx.update(AIGUARD_PROXY_IDENTITY_HMAC_DOMAIN);
    ctx.update(tenant_id.to_string().as_bytes());
    ctx.update(b"\n");
    ctx.update(owner_principal_id.as_bytes());
    ctx.update(b"\n");
    ctx.update(owner_display_name.as_bytes());
    ctx.update(b"\n");
    ctx.update(workspace_id.to_string().as_bytes());
    ctx.update(b"\n");
    ctx.update(generation.to_string().as_bytes());
    ctx.update(b"\n");
    ctx.update(ts_unix.to_string().as_bytes());
    ctx.sign()
}

/// Calcule le tag `HMAC-SHA256` canonique `aiguard.ui_proxy.identity.v2\0` liant également
/// `x-aiguard-data-workspace-id` (`ovpt.workspaces.v1`, Mandat 55).
#[expect(
    clippy::too_many_arguments,
    reason = "Signature cryptographique canonique des 7 champs AI-Guard v2 (ovpt.workspaces.v1)"
)]
#[must_use]
pub fn compute_aiguard_identity_hmac_v2(
    hmac_key: &[u8],
    tenant_id: Uuid,
    owner_principal_id: &str,
    owner_display_name: &str,
    workspace_id: Uuid,
    generation: u64,
    ts_unix: i64,
    data_workspace_id: Uuid,
) -> hmac::Tag {
    let key = hmac::Key::new(hmac::HMAC_SHA256, hmac_key);
    let mut ctx = hmac::Context::with_key(&key);
    ctx.update(AIGUARD_PROXY_IDENTITY_HMAC_DOMAIN_V2);
    ctx.update(tenant_id.to_string().as_bytes());
    ctx.update(b"\n");
    ctx.update(owner_principal_id.as_bytes());
    ctx.update(b"\n");
    ctx.update(owner_display_name.as_bytes());
    ctx.update(b"\n");
    ctx.update(workspace_id.to_string().as_bytes());
    ctx.update(b"\n");
    ctx.update(generation.to_string().as_bytes());
    ctx.update(b"\n");
    ctx.update(ts_unix.to_string().as_bytes());
    ctx.update(b"\n");
    ctx.update(data_workspace_id.to_string().as_bytes());
    ctx.sign()
}

fn extract_optional_single_header<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Result<Option<&'a str>, HttpApiError> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(HttpApiError::forbidden(format!(
            "En-tête d'identité AI-Guard dupliqué refusé : {name}."
        )));
    }
    let text = first.to_str().map_err(|_| {
        HttpApiError::forbidden(format!("En-tête d'identité AI-Guard non ASCII : {name}."))
    })?;
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return Err(HttpApiError::forbidden(format!(
            "En-tête d'identité AI-Guard invalide : {name}."
        )));
    }
    Ok(Some(trimmed))
}

fn extract_single_header<'a>(
    headers: &'a HeaderMap,
    name: &str,
    allow_empty: bool,
) -> Result<&'a str, HttpApiError> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Err(HttpApiError::unauthorized(format!(
            "En-tête d'identité AI-Guard manquant : {name}."
        )));
    };
    if values.next().is_some() {
        return Err(HttpApiError::unauthorized(format!(
            "En-tête d'identité AI-Guard dupliqué refusé : {name}."
        )));
    }
    let text = if name == HEADER_AIGUARD_OWNER_DISPLAY_NAME {
        std::str::from_utf8(first.as_bytes()).ok()
    } else {
        first.to_str().ok()
    }
    .ok_or_else(|| {
        HttpApiError::unauthorized(format!(
            "En-tête d'identité AI-Guard non UTF-8/ASCII : {name}."
        ))
    })?;
    let trimmed = text.trim();
    if (!allow_empty && trimmed.is_empty())
        || trimmed.len() > 256
        || trimmed.chars().any(char::is_control)
    {
        return Err(HttpApiError::unauthorized(format!(
            "En-tête d'identité AI-Guard invalide : {name}."
        )));
    }
    Ok(trimmed)
}

fn sanitize_display_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 128 || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use std::path::PathBuf;

    fn sample_authenticator() -> (AiGuardProxyAuthenticator, Vec<u8>, Uuid, Uuid) {
        let tenant_id = Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
        let workspace_id = Uuid::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111);
        let key = vec![0x42u8; 32];
        let cfg = PersistentConfinedUiConfig {
            workspace_id,
            tenant_id,
            owner_principal_id: String::from("user-alice"),
            proxy_auth_key_file: PathBuf::from("/run/secrets/ui-proxy-hmac.key"),
            workspace_label: Some(String::from("Atelier Projet Alpha")),
            return_url: Some(String::from("https://hector.qa.k8s.home.arpa/workspaces")),
            model_profile_id: Some(String::from("sovereign-c14-default")),
            c14_relay_configured: true,
            allow_local_api_keys: false,
            max_clock_skew_secs: 300,
            data_workspace_id: None,
            data_workspace_slug: None,
            data_workspace_label: None,
            allow_public_workspace_read: false,
        };
        let auth =
            AiGuardProxyAuthenticator::new(cfg, Zeroizing::new(key.clone())).expect("auth init");
        (auth, key, tenant_id, workspace_id)
    }

    fn signed_headers(
        key: &[u8],
        tenant_id: Uuid,
        owner: &str,
        display: &str,
        workspace_id: Uuid,
        generation: u64,
        ts_unix: i64,
    ) -> HeaderMap {
        let sig = hex::encode(
            compute_aiguard_identity_hmac(
                key,
                tenant_id,
                owner,
                display,
                workspace_id,
                generation,
                ts_unix,
            )
            .as_ref(),
        );
        let mut map = HeaderMap::new();
        map.insert(
            HEADER_AIGUARD_TENANT_ID,
            HeaderValue::from_str(&tenant_id.to_string()).expect("hdr"),
        );
        map.insert(
            HEADER_AIGUARD_OWNER_PRINCIPAL,
            HeaderValue::from_str(owner).expect("hdr"),
        );
        map.insert(
            HEADER_AIGUARD_OWNER_DISPLAY_NAME,
            HeaderValue::from_str(display).expect("hdr"),
        );
        map.insert(
            HEADER_AIGUARD_WORKSPACE_ID,
            HeaderValue::from_str(&workspace_id.to_string()).expect("hdr"),
        );
        map.insert(
            HEADER_AIGUARD_GENERATION,
            HeaderValue::from_str(&generation.to_string()).expect("hdr"),
        );
        map.insert(
            HEADER_AIGUARD_AUTH_TS,
            HeaderValue::from_str(&ts_unix.to_string()).expect("hdr"),
        );
        map.insert(
            HEADER_AIGUARD_AUTH_SIG,
            HeaderValue::from_str(&sig).expect("hdr"),
        );
        map
    }

    #[test]
    fn proxy_preserves_utf8_display_name() {
        let (auth, key, tenant_id, workspace_id) = sample_authenticator();
        let name = "Élodie Martin";
        let headers = signed_headers(
            &key,
            tenant_id,
            "user-alice",
            name,
            workspace_id,
            7,
            1_800_000_000,
        );
        let identity = auth
            .verify_headers_at(&headers, 1_800_000_010)
            .expect("signed UTF-8 display name");
        assert_eq!(identity.display_name.as_deref(), Some(name));
    }

    #[test]
    fn valid_signature_authenticates_and_derives_stable_csrf() {
        let (auth, key, tenant_id, workspace_id) = sample_authenticator();
        let hdrs = signed_headers(
            &key,
            tenant_id,
            "user-alice",
            "Alice Martin",
            workspace_id,
            7,
            1_800_000_000,
        );
        let id1 = auth
            .verify_headers_at(&hdrs, 1_800_000_010)
            .expect("valid sig");
        let id2 = auth
            .verify_headers_at(&hdrs, 1_800_000_020)
            .expect("valid sig 2");
        assert_eq!(id1.actor_label, "aiguard:user-alice");
        assert_eq!(id1.display_name.as_deref(), Some("Alice Martin"));
        assert_eq!(id1.csrf_token.as_str(), id2.csrf_token.as_str());
        assert_eq!(id1.generation, 7);
    }

    #[test]
    fn missing_or_bad_signature_returns_401_and_wrong_owner_or_workspace_returns_403() {
        let (auth, key, tenant_id, workspace_id) = sample_authenticator();
        // Missing headers -> 401
        let err = auth
            .verify_headers_at(&HeaderMap::new(), 1_800_000_000)
            .expect_err("unsigned");
        assert_eq!(err.status, http::StatusCode::UNAUTHORIZED);

        // Wrong key -> 401
        let bad_key = vec![0x99u8; 32];
        let bad_sig_hdrs = signed_headers(
            &bad_key,
            tenant_id,
            "user-alice",
            "Alice",
            workspace_id,
            1,
            1_800_000_000,
        );
        let err = auth
            .verify_headers_at(&bad_sig_hdrs, 1_800_000_000)
            .expect_err("bad sig");
        assert_eq!(err.status, http::StatusCode::UNAUTHORIZED);

        // Expired ts -> 401
        let expired_hdrs = signed_headers(
            &key,
            tenant_id,
            "user-alice",
            "Alice",
            workspace_id,
            1,
            1_800_000_000,
        );
        let err = auth
            .verify_headers_at(&expired_hdrs, 1_800_000_400)
            .expect_err("expired");
        assert_eq!(err.status, http::StatusCode::UNAUTHORIZED);

        // Valid signature, different owner -> 403
        let wrong_owner = signed_headers(
            &key,
            tenant_id,
            "user-bob",
            "Bob",
            workspace_id,
            1,
            1_800_000_000,
        );
        let err = auth
            .verify_headers_at(&wrong_owner, 1_800_000_000)
            .expect_err("wrong owner");
        assert_eq!(err.status, http::StatusCode::FORBIDDEN);

        // Valid signature, different workspace -> 403
        let other_ws = Uuid::from_u128(0xdead_beef_dead_beef_dead_beef_dead_beef);
        let wrong_ws = signed_headers(
            &key,
            tenant_id,
            "user-alice",
            "Alice",
            other_ws,
            1,
            1_800_000_000,
        );
        let err = auth
            .verify_headers_at(&wrong_ws, 1_800_000_000)
            .expect_err("wrong workspace");
        assert_eq!(err.status, http::StatusCode::FORBIDDEN);

        // Valid signature, different tenant -> 403
        let other_tenant = Uuid::from_u128(0x9999_8888_7777_6666_5555_4444_3333_2222);
        let wrong_tenant = signed_headers(
            &key,
            other_tenant,
            "user-alice",
            "Alice",
            workspace_id,
            1,
            1_800_000_000,
        );
        let err = auth
            .verify_headers_at(&wrong_tenant, 1_800_000_000)
            .expect_err("wrong tenant");
        assert_eq!(err.status, http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn astra_075_data_workspace_header_requires_v2_signature_without_v1_fallback() {
        let (auth, key, tenant_id, workspace_id) = sample_authenticator();
        let data_ws = Uuid::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111);
        let ts = 1_800_000_000;

        // 1. v1 signature with an injected x-aiguard-data-workspace-id header MUST be rejected (401).
        let mut v1_with_injected_ws =
            signed_headers(&key, tenant_id, "user-alice", "Alice", workspace_id, 7, ts);
        v1_with_injected_ws.insert(
            HEADER_AIGUARD_DATA_WORKSPACE_ID,
            HeaderValue::from_str(&data_ws.to_string()).expect("hdr"),
        );
        let err = auth
            .verify_headers_at(&v1_with_injected_ws, ts + 5)
            .expect_err("v1 signature with data_workspace header must fail closed");
        assert_eq!(err.status, http::StatusCode::UNAUTHORIZED);

        // 2. Malformed x-aiguard-data-workspace-id MUST be rejected even without configured data_workspace_id.
        let mut malformed_ws =
            signed_headers(&key, tenant_id, "user-alice", "Alice", workspace_id, 7, ts);
        malformed_ws.insert(
            HEADER_AIGUARD_DATA_WORKSPACE_ID,
            HeaderValue::from_static("not-a-uuid"),
        );
        let err = auth
            .verify_headers_at(&malformed_ws, ts + 5)
            .expect_err("malformed data_workspace header must fail closed");
        assert_eq!(err.status, http::StatusCode::FORBIDDEN);

        // 3. Canonical v2 signature with matching x-aiguard-data-workspace-id succeeds.
        let sig_v2 = hex::encode(
            compute_aiguard_identity_hmac_v2(
                &key,
                tenant_id,
                "user-alice",
                "Alice",
                workspace_id,
                7,
                ts,
                data_ws,
            )
            .as_ref(),
        );
        let mut valid_v2 = v1_with_injected_ws;
        valid_v2.insert(
            HEADER_AIGUARD_AUTH_SIG,
            HeaderValue::from_str(&sig_v2).expect("hdr"),
        );
        let verified = auth
            .verify_headers_at(&valid_v2, ts + 5)
            .expect("canonical v2 signature must succeed");
        assert_eq!(verified.data_workspace_id, Some(data_ws));

        // 4. v2 signature without x-aiguard-data-workspace-id header MUST fail closed (401).
        let mut v2_without_header = valid_v2;
        v2_without_header.remove(HEADER_AIGUARD_DATA_WORKSPACE_ID);
        let err = auth
            .verify_headers_at(&v2_without_header, ts + 5)
            .expect_err("v2 signature without data_workspace header must fail");
        assert_eq!(err.status, http::StatusCode::UNAUTHORIZED);
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Magasin borné de sessions serveur opaques (`ADR-27`, `INV-052`).
//!
//! - Les jetons de cookie (`256 bits` via `getrandom`) ne sont jamais stockés en clair côté serveur :
//!   seule leur empreinte SHA-256 sert de clé d'indexation.
//! - Chaque session possède un `session_id` interne (isolation des flux SSE), un `csrf_token`
//!   (`256 bits`), un `actor_label` non secret, une durée de vie absolue (`session_ttl_secs`) et
//!   un délai d'inactivité (`session_idle_timeout_secs`) mesurés par horloge monotone (`Instant`).
//! - Aucun jeton OIDC (`id_token`, `access_token`) n'est conservé en session après vérification.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use ring::hmac;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::error::WebError;

/// Plafond maximal de sessions simultanées conservées en mémoire.
pub const MAX_ACTIVE_SESSIONS: usize = 4_096;

const SIGNED_SESSION_PREFIX: &str = "u1.";
const SIGNED_SESSION_DOMAIN: &[u8] = b"unleash.web.session.v1\0";
const MAX_SIGNED_COOKIE_BYTES: usize = 3_072;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedSessionPayload {
    v: u8,
    sid: String,
    act: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dn: Option<String>,
    #[serde(default)]
    ro: bool,
    csrf: String,
    iat: i64,
    exp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ws: Vec<String>,
}

fn sign_session_payload(
    signing_key: &[u8],
    payload: &SignedSessionPayload,
) -> Result<Zeroizing<String>, WebError> {
    let json = serde_json::to_vec(payload)
        .map_err(|err| WebError::Server(format!("sérialisation session signée : {err}")))?;
    let body_b64 = URL_SAFE_NO_PAD.encode(&json);
    let key = hmac::Key::new(hmac::HMAC_SHA256, signing_key);
    let mut msg = Vec::with_capacity(SIGNED_SESSION_DOMAIN.len() + body_b64.len());
    msg.extend_from_slice(SIGNED_SESSION_DOMAIN);
    msg.extend_from_slice(body_b64.as_bytes());
    let tag = hmac::sign(&key, &msg);
    let sig_b64 = URL_SAFE_NO_PAD.encode(tag.as_ref());
    Ok(Zeroizing::new(format!(
        "{SIGNED_SESSION_PREFIX}{body_b64}.{sig_b64}"
    )))
}

fn verify_signed_session_payload(
    signing_key: &[u8],
    raw_token: &str,
    now_unix: i64,
) -> Option<SignedSessionPayload> {
    if raw_token.len() > MAX_SIGNED_COOKIE_BYTES {
        return None;
    }
    let rest = raw_token.strip_prefix(SIGNED_SESSION_PREFIX)?;
    let (body_b64, sig_b64) = rest.split_once('.')?;
    if body_b64.is_empty() || sig_b64.is_empty() || sig_b64.contains('.') {
        return None;
    }
    let sig_bytes = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, signing_key);
    let mut msg = Vec::with_capacity(SIGNED_SESSION_DOMAIN.len() + body_b64.len());
    msg.extend_from_slice(SIGNED_SESSION_DOMAIN);
    msg.extend_from_slice(body_b64.as_bytes());
    hmac::verify(&key, &msg, &sig_bytes).ok()?;
    let json_bytes = URL_SAFE_NO_PAD.decode(body_b64).ok()?;
    let payload: SignedSessionPayload = serde_json::from_slice(&json_bytes).ok()?;
    if payload.v != 1
        || payload.sid.is_empty()
        || payload.act.is_empty()
        || payload.csrf.len() < 32
        || payload.exp <= now_unix
        || payload.iat > payload.exp
    {
        return None;
    }
    Some(payload)
}

/// Génère un jeton aléatoire cryptographique de 256 bits encodé en base64url sans padding.
///
/// # Errors
/// Retourne [`WebError::Server`] si l'entropie OS (`getrandom`) échoue.
pub fn generate_random_token_256() -> Result<Zeroizing<String>, WebError> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes)
        .map_err(|err| WebError::Server(format!("échec génération aléatoire OS : {err}")))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(*bytes)))
}

/// Génère un identifiant interne non secret de session (`sess-<16 hex>`).
///
/// # Errors
/// Retourne [`WebError::Server`] si l'entropie OS (`getrandom`) échoue.
fn generate_session_id() -> Result<String, WebError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes)
        .map_err(|err| WebError::Server(format!("échec génération identifiant session : {err}")))?;
    Ok(format!("sess-{}", hex::encode(bytes)))
}

/// Calcule le condensat SHA-256 brut d'une tranche d'octets.
#[must_use]
pub(crate) fn sha256_digest(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Comparaison en temps constant de deux chaînes UTF-8 (évite les oracles de temps).
#[must_use]
pub fn constant_time_eq_str(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

struct SessionEntry {
    session_id: String,
    actor_label: String,
    display_name: Option<String>,
    read_only: bool,
    csrf_token: Zeroizing<String>,
    created_at: Instant,
    lifetime: Duration,
    signed_expiry: Option<i64>,
    last_seen: Instant,
    oidc_end_session_endpoint: Option<String>,
    authorized_workspaces: Vec<String>,
}

/// Vue non secrète d'une session authentifiée active.
#[derive(Clone)]
pub struct SessionSnapshot {
    /// Identifiant interne de session (clé de regroupement SSE).
    pub session_id: String,
    /// Identité d'acteur auditée (`oidc:<sub>`, `password:<user>`, `otp:<prefix>`, `proxy:<user>`, `local:none`, `remote:none`).
    pub actor_label: String,
    /// Nom d'affichage humain non technique (`None` si non disponible).
    pub display_name: Option<String>,
    /// `true` lorsque la session est cantonnée à la lecture seule (`viewer`, `CDX-UNL-008`).
    pub read_only: bool,
    /// Jeton CSRF associé à cette session (envoyé au navigateur dans `/api/v1/auth/status`).
    pub csrf_token: Zeroizing<String>,
    /// Slugs canoniques de workspaces métier autorisés pour la session (mode Web autonome OIDC).
    pub authorized_workspaces: Vec<String>,
}

impl fmt::Debug for SessionSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionSnapshot")
            .field("session_id", &self.session_id)
            .field("actor_label", &self.actor_label)
            .field("display_name", &self.display_name)
            .field("read_only", &self.read_only)
            .field("authorized_workspaces", &self.authorized_workspaces)
            .field("csrf_token", &"[REDACTED]")
            .finish()
    }
}

/// Session fraîchement créée lors d'une connexion réussie (contient le jeton cookie unique).
pub struct CreatedSession {
    /// Jeton opaque à placer dans le cookie `HttpOnly` (jamais conservé en clair dans le magasin).
    pub cookie_token: Zeroizing<String>,
    /// Vue de session associée.
    pub snapshot: SessionSnapshot,
}

impl fmt::Debug for CreatedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedSession")
            .field("cookie_token", &"[REDACTED]")
            .field("snapshot", &self.snapshot)
            .finish()
    }
}

/// Résultat d'une création ou rotation de session dans [`SessionStore`].
#[derive(Debug)]
pub struct SessionCreateOutcome {
    /// Nouvelle session créée (avec cookie opaque et jeton CSRF).
    pub created: CreatedSession,
    /// Identifiant de l'ancienne session remplacée lors d'une rotation explicite.
    pub replaced_session_id: Option<String>,
    /// Identifiant de la session LRU évincée lorsque la capacité maximale était atteinte.
    pub evicted_session_id: Option<String>,
}

/// Métadonnées retournées lors de la révocation d'une session (logout).
pub struct RevokedSession {
    /// Identifiant interne de la session révoquée (pour annuler ses flux SSE).
    pub session_id: String,
    /// Acteur authentifié de la session révoquée.
    pub actor_label: String,
    /// Endpoint OIDC `end_session_endpoint` optionnel découvert sur l'`IdP`.
    pub oidc_end_session_endpoint: Option<String>,
}

impl fmt::Debug for RevokedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevokedSession")
            .field("session_id", &self.session_id)
            .field("actor_label", &self.actor_label)
            .field("oidc_end_session_endpoint", &self.oidc_end_session_endpoint)
            .finish()
    }
}

/// Magasin en mémoire borné des sessions authentifiées d'`unleash-web`.
///
/// Lorsque `signing_key` est renseigné (`HA-Active`, `replicas >= 2`), les jetons cookie sont
/// signés en HMAC-SHA256 afin que tout réplica partageant la même clé valide immédiatement
/// une session ouverte sur un autre Pod sans état partagé supplémentaire.
pub struct SessionStore {
    ttl: Duration,
    idle_timeout: Duration,
    max_sessions: usize,
    signing_key: Option<Zeroizing<Vec<u8>>>,
    revocation_file: Option<PathBuf>,
    sessions: Mutex<HashMap<[u8; 32], SessionEntry>>,
    revoked: Mutex<HashMap<String, i64>>,
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.sessions.lock().map(|g| g.len()).unwrap_or(0);
        let revoked_count = self.revoked.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("SessionStore")
            .field("ttl", &self.ttl)
            .field("idle_timeout", &self.idle_timeout)
            .field("max_sessions", &self.max_sessions)
            .field("multi_pod_signed", &self.signing_key.is_some())
            .field("shared_revocation_file", &self.revocation_file.is_some())
            .field("active_count", &count)
            .field("revoked_count", &revoked_count)
            .finish_non_exhaustive()
    }
}

impl SessionStore {
    /// Crée un magasin de sessions avec les délais absolu et d'inactivité donnés.
    #[must_use]
    pub fn new(ttl: Duration, idle_timeout: Duration) -> Self {
        Self::with_capacity(ttl, idle_timeout, MAX_ACTIVE_SESSIONS)
    }

    /// Crée un magasin de sessions avec une capacité maximale explicite (`>= 1`).
    #[must_use]
    pub fn with_capacity(ttl: Duration, idle_timeout: Duration, max_sessions: usize) -> Self {
        Self::with_capacity_and_signing_key(ttl, idle_timeout, max_sessions, None)
    }

    /// Crée un magasin de sessions avec capacité maximale et clé HMAC-SHA256 optionnelle
    /// pour la compatibilité multi-Pod (`HA-Active`).
    #[must_use]
    pub fn with_capacity_and_signing_key(
        ttl: Duration,
        idle_timeout: Duration,
        max_sessions: usize,
        signing_key: Option<Zeroizing<Vec<u8>>>,
    ) -> Self {
        Self::with_capacity_signing_and_revocation(
            ttl,
            idle_timeout,
            max_sessions,
            signing_key,
            None,
        )
    }

    /// Crée un magasin de sessions multi-Pod avec registre partagé de révocations (`HYP-UNL-037`).
    #[must_use]
    pub fn with_capacity_signing_and_revocation(
        ttl: Duration,
        idle_timeout: Duration,
        max_sessions: usize,
        signing_key: Option<Zeroizing<Vec<u8>>>,
        revocation_file: Option<PathBuf>,
    ) -> Self {
        Self {
            ttl,
            idle_timeout,
            max_sessions: max_sessions.max(1),
            signing_key,
            revocation_file,
            sessions: Mutex::new(HashMap::new()),
            revoked: Mutex::new(HashMap::new()),
        }
    }

    /// Indique si le mode sessions signées multi-Pod (`HA-Active`) est actif.
    #[must_use]
    pub const fn is_multi_pod_signed(&self) -> bool {
        self.signing_key.is_some()
    }

    /// Retourne la durée de vie maximale absolue configurée en secondes.
    #[must_use]
    pub const fn ttl_secs(&self) -> u64 {
        self.ttl.as_secs()
    }

    /// Crée une nouvelle session (avec rotation si `previous_token` est fourni : l'ancienne session
    /// est immédiatement révoquée contre toute fixation de session).
    ///
    /// Purge d'abord les sessions expirées ; si la capacité maximale est encore atteinte, évince
    /// la session la moins récemment utilisée et retourne son `evicted_session_id` afin que
    /// l'appelant puisse annuler ses flux SSE immédiatement.
    ///
    /// # Errors
    /// Retourne [`WebError::Server`] si l'aléa cryptographique échoue.
    pub fn create_or_rotate(
        &self,
        previous_token: Option<&str>,
        actor_label: String,
        oidc_end_session_endpoint: Option<String>,
    ) -> Result<SessionCreateOutcome, WebError> {
        self.create_or_rotate_with_display_name(
            previous_token,
            actor_label,
            None,
            oidc_end_session_endpoint,
        )
    }

    /// Crée ou fait tourner une session en conservant un `display_name` humain non technique.
    ///
    /// # Errors
    /// Retourne [`WebError::Server`] si l'aléa cryptographique échoue.
    pub fn create_or_rotate_with_display_name(
        &self,
        previous_token: Option<&str>,
        actor_label: String,
        display_name: Option<String>,
        oidc_end_session_endpoint: Option<String>,
    ) -> Result<SessionCreateOutcome, WebError> {
        self.create_or_rotate_with_access(
            previous_token,
            actor_label,
            display_name,
            false,
            oidc_end_session_endpoint,
        )
    }

    /// Crée ou fait tourner une session avec son niveau d'accès (`read_only` pour `viewer`, `CDX-UNL-008`).
    ///
    /// # Errors
    /// Retourne [`WebError::Server`] si l'aléa cryptographique échoue.
    pub fn create_or_rotate_with_access(
        &self,
        previous_token: Option<&str>,
        actor_label: String,
        display_name: Option<String>,
        read_only: bool,
        oidc_end_session_endpoint: Option<String>,
    ) -> Result<SessionCreateOutcome, WebError> {
        self.create_or_rotate_with_access_and_workspaces(
            previous_token,
            actor_label,
            display_name,
            read_only,
            oidc_end_session_endpoint,
            Vec::new(),
        )
    }

    /// Crée ou fait tourner une session avec son niveau d'accès et ses workspaces autorisés
    /// (`ovpt.workspaces.v1`, Mandat 55).
    ///
    /// # Errors
    /// Retourne [`WebError::Server`] si l'aléa cryptographique échoue.
    pub fn create_or_rotate_with_access_and_workspaces(
        &self,
        previous_token: Option<&str>,
        actor_label: String,
        display_name: Option<String>,
        read_only: bool,
        oidc_end_session_endpoint: Option<String>,
        authorized_workspaces: Vec<String>,
    ) -> Result<SessionCreateOutcome, WebError> {
        let csrf_token = generate_random_token_256()?;
        let session_id = generate_session_id()?;
        let now_unix = Utc::now().timestamp();
        let ttl_secs = i64::try_from(self.ttl.as_secs()).unwrap_or(28_800);
        let cookie_token = if let Some(ref signing_key) = self.signing_key {
            sign_session_payload(
                signing_key,
                &SignedSessionPayload {
                    v: 1,
                    sid: session_id.clone(),
                    act: actor_label.clone(),
                    dn: display_name.clone(),
                    ro: read_only,
                    csrf: csrf_token.to_string(),
                    iat: now_unix,
                    exp: now_unix.saturating_add(ttl_secs),
                    end: oidc_end_session_endpoint.clone(),
                    ws: authorized_workspaces.clone(),
                },
            )?
        } else {
            generate_random_token_256()?
        };
        let key = sha256_digest(cookie_token.as_bytes());
        let now = Instant::now();

        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let replaced_session_id = previous_token.and_then(|old| {
            let old_key = sha256_digest(old.as_bytes());
            if let Some(entry) = guard.remove(&old_key) {
                self.record_revoked_id(&entry.session_id, now_unix.saturating_add(ttl_secs));
                Some(entry.session_id)
            } else if let Some(ref signing_key) = self.signing_key {
                verify_signed_session_payload(signing_key, old, now_unix).map(|p| {
                    self.record_revoked_id(&p.sid, p.exp);
                    p.sid
                })
            } else {
                None
            }
        });

        self.purge_expired_locked(&mut guard, now);

        let evicted_session_id = if guard.len() >= self.max_sessions
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.last_seen)
                .map(|(k, _)| *k)
        {
            guard.remove(&oldest_key).map(|entry| entry.session_id)
        } else {
            None
        };

        let snapshot = SessionSnapshot {
            session_id: session_id.clone(),
            actor_label: actor_label.clone(),
            display_name: display_name.clone(),
            read_only,
            csrf_token: csrf_token.clone(),
            authorized_workspaces: authorized_workspaces.clone(),
        };

        guard.insert(
            key,
            SessionEntry {
                session_id,
                actor_label,
                display_name,
                read_only,
                csrf_token,
                created_at: now,
                lifetime: self.ttl,
                signed_expiry: self
                    .signing_key
                    .as_ref()
                    .map(|_| now_unix.saturating_add(ttl_secs)),
                last_seen: now,
                oidc_end_session_endpoint,
                authorized_workspaces,
            },
        );
        drop(guard);

        Ok(SessionCreateOutcome {
            created: CreatedSession {
                cookie_token,
                snapshot,
            },
            replaced_session_id,
            evicted_session_id,
        })
    }

    /// Résout une session par son jeton cookie opaque, vérifie les expirations absolue et
    /// d'inactivité, et rafraîchit `last_seen`.
    #[must_use]
    pub fn get_and_touch(&self, raw_token: &str) -> Option<SessionSnapshot> {
        let now = Instant::now();
        self.get_and_touch_at(raw_token, now)
    }

    /// Variante testable avec horloge explicite `now`.
    #[must_use]
    pub fn get_and_touch_at(&self, raw_token: &str, now: Instant) -> Option<SessionSnapshot> {
        if raw_token.is_empty() {
            return None;
        }
        let key = sha256_digest(raw_token.as_bytes());
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get(&key) {
            if self.expire_locally(entry, now)
                || self.is_revoked_id(&entry.session_id, Utc::now().timestamp())
            {
                guard.remove(&key);
                return None;
            }
            let entry = guard.get_mut(&key)?;
            entry.last_seen = now;
            return Some(SessionSnapshot {
                session_id: entry.session_id.clone(),
                actor_label: entry.actor_label.clone(),
                display_name: entry.display_name.clone(),
                read_only: entry.read_only,
                csrf_token: entry.csrf_token.clone(),
                authorized_workspaces: entry.authorized_workspaces.clone(),
            });
        }

        // Repli multi-Pod (`HA-Active`) : validation cryptographique HMAC-SHA256 d'un cookie
        // émis par un autre réplica partageant `session_signing_key_file`.
        let signing_key = self.signing_key.as_ref()?;
        let now_unix = Utc::now().timestamp();
        let payload = verify_signed_session_payload(signing_key, raw_token, now_unix)?;
        let remaining =
            Duration::from_secs(u64::try_from(payload.exp.checked_sub(now_unix)?).ok()?);
        let age =
            Duration::from_secs(u64::try_from(now_unix.saturating_sub(payload.iat).max(0)).ok()?);
        let lifetime = remaining.min(self.ttl.checked_sub(age)?);
        if lifetime.is_zero() {
            return None;
        }
        if self.is_revoked_id(&payload.sid, now_unix) {
            return None;
        }
        self.purge_expired_locked(&mut guard, now);
        if guard.len() >= self.max_sessions
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.last_seen)
                .map(|(k, _)| *k)
        {
            guard.remove(&oldest_key);
        }
        let csrf_token = Zeroizing::new(payload.csrf);
        let snapshot = SessionSnapshot {
            session_id: payload.sid.clone(),
            actor_label: payload.act.clone(),
            display_name: payload.dn.clone(),
            read_only: payload.ro,
            csrf_token: csrf_token.clone(),
            authorized_workspaces: payload.ws.clone(),
        };
        guard.insert(
            key,
            SessionEntry {
                session_id: payload.sid,
                actor_label: payload.act,
                display_name: payload.dn,
                read_only: payload.ro,
                csrf_token,
                created_at: now,
                lifetime,
                signed_expiry: Some(payload.exp),
                last_seen: now,
                oidc_end_session_endpoint: payload.end,
                authorized_workspaces: payload.ws,
            },
        );
        Some(snapshot)
    }

    /// Révoque immédiatement la session associée au jeton cookie opaque ou signé.
    #[must_use]
    pub fn revoke(&self, raw_token: &str) -> Option<RevokedSession> {
        if raw_token.is_empty() {
            return None;
        }
        let key = sha256_digest(raw_token.as_bytes());
        let now_unix = Utc::now().timestamp();
        let ttl_secs = i64::try_from(self.ttl.as_secs()).unwrap_or(28_800);
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.remove(&key) {
            self.record_revoked_id(&entry.session_id, now_unix.saturating_add(ttl_secs));
            return Some(RevokedSession {
                session_id: entry.session_id,
                actor_label: entry.actor_label,
                oidc_end_session_endpoint: entry.oidc_end_session_endpoint,
            });
        }
        let signing_key = self.signing_key.as_ref()?;
        let payload = verify_signed_session_payload(signing_key, raw_token, now_unix)?;
        if self.is_revoked_id(&payload.sid, now_unix) {
            return None;
        }
        self.record_revoked_id(&payload.sid, payload.exp);
        Some(RevokedSession {
            session_id: payload.sid,
            actor_label: payload.act,
            oidc_end_session_endpoint: payload.end,
        })
    }

    fn record_revoked_id(&self, session_id: &str, expires_at_unix: i64) {
        if self.signing_key.is_none() {
            return;
        }
        let now_unix = Utc::now().timestamp();
        let mut revoked = self
            .revoked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.merge_shared_revocations_locked(&mut revoked, now_unix);
        revoked.retain(|_, exp| *exp > now_unix);
        if revoked.len() >= self.max_sessions
            && let Some(oldest_sid) = revoked
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone())
        {
            revoked.remove(&oldest_sid);
        }
        revoked.insert(session_id.to_owned(), expires_at_unix);
        self.persist_shared_revocations_locked(&revoked);
    }

    fn is_revoked_id(&self, session_id: &str, now_unix: i64) -> bool {
        let mut revoked = self
            .revoked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.merge_shared_revocations_locked(&mut revoked, now_unix);
        revoked.retain(|_, exp| *exp > now_unix);
        revoked.contains_key(session_id)
    }

    fn merge_shared_revocations_locked(&self, revoked: &mut HashMap<String, i64>, now_unix: i64) {
        let Some(ref path) = self.revocation_file else {
            return;
        };
        let Ok(raw) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(disk_map) = serde_json::from_str::<HashMap<String, i64>>(&raw) else {
            return;
        };
        for (sid, exp) in disk_map {
            if exp > now_unix {
                revoked
                    .entry(sid)
                    .and_modify(|cur| *cur = (*cur).max(exp))
                    .or_insert(exp);
            }
        }
    }

    fn persist_shared_revocations_locked(&self, revoked: &HashMap<String, i64>) {
        let Some(ref path) = self.revocation_file else {
            return;
        };
        let Ok(payload) = serde_json::to_vec(revoked) else {
            return;
        };
        let mut nonce = [0u8; 8];
        if getrandom::fill(&mut nonce).is_err() {
            return;
        }
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or("revocations"),
            hex::encode(nonce)
        );
        let tmp_path = path.with_file_name(tmp_name);
        #[cfg(unix)]
        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt as _;
            let Ok(mut f) = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp_path)
            else {
                return;
            };
            if f.write_all(&payload).is_err() || f.sync_all().is_err() {
                let _ = std::fs::remove_file(&tmp_path);
                return;
            }
        }
        #[cfg(not(unix))]
        if std::fs::write(&tmp_path, &payload).is_err() {
            return;
        }
        if std::fs::rename(&tmp_path, path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
    }

    /// Indique si `session_id` correspond encore à une session active et non expirée.
    #[must_use]
    pub fn contains_session_id(&self, session_id: &str) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let now = Instant::now();
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .values()
            .any(|entry| entry.session_id == session_id && !self.is_expired(entry, now))
    }

    fn is_expired(&self, entry: &SessionEntry, now: Instant) -> bool {
        now.saturating_duration_since(entry.created_at) >= entry.lifetime
            || entry
                .signed_expiry
                .is_some_and(|exp| exp <= Utc::now().timestamp())
            || now.saturating_duration_since(entry.last_seen) >= self.idle_timeout
    }

    fn expire_locally(&self, entry: &SessionEntry, now: Instant) -> bool {
        if !self.is_expired(entry, now) {
            return false;
        }
        // Une session inactive ne doit pas revenir par le chemin d’import signé.
        if let Some(exp) = entry.signed_expiry
            && exp > Utc::now().timestamp()
        {
            self.record_revoked_id(&entry.session_id, exp);
        }
        true
    }

    fn purge_expired_locked(&self, map: &mut HashMap<[u8; 32], SessionEntry>, now: Instant) {
        map.retain(|_, entry| !self.expire_locally(entry, now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m37_signed_replica_keeps_original_expiry_and_read_only_access() {
        let key = Zeroizing::new(generate_random_token_256().unwrap().as_bytes().to_vec());
        let replica = SessionStore::with_capacity_and_signing_key(
            Duration::from_secs(600),
            Duration::from_secs(600),
            8,
            Some(key.clone()),
        );
        let now_unix = Utc::now().timestamp();
        let token = sign_session_payload(
            &key,
            &SignedSessionPayload {
                v: 1,
                sid: generate_session_id().unwrap(),
                act: "oidc:reader".into(),
                dn: None,
                ro: true,
                csrf: generate_random_token_256().unwrap().to_string(),
                iat: now_unix - 540,
                exp: now_unix + 60,
                end: None,
                ws: Vec::new(),
            },
        )
        .unwrap();
        let now = Instant::now();
        assert!(replica.get_and_touch_at(&token, now).unwrap().read_only);
        assert!(
            replica
                .get_and_touch_at(&token, now + Duration::from_secs(30))
                .is_some()
        );
        assert!(
            replica
                .get_and_touch_at(&token, now + Duration::from_secs(60))
                .is_none()
        );
    }

    #[test]
    fn m37_signed_idle_expiry_survives_direct_lookup_and_purge() {
        for purge in [false, true] {
            let key = Zeroizing::new(generate_random_token_256().unwrap().as_bytes().to_vec());
            let store = SessionStore::with_capacity_and_signing_key(
                Duration::from_secs(600),
                Duration::from_secs(3),
                8,
                Some(key),
            );
            let session = store
                .create_or_rotate(None, "oidc:reader".into(), None)
                .unwrap()
                .created;
            let now = Instant::now() + Duration::from_secs(4);
            if purge {
                store.purge_expired_locked(&mut store.sessions.lock().unwrap(), now);
            } else {
                assert!(store.get_and_touch_at(&session.cookie_token, now).is_none());
            }
            assert!(store.get_and_touch_at(&session.cookie_token, now).is_none());
        }
    }

    #[test]
    fn session_store_hashes_tokens_rotates_and_enforces_ttl_and_idle() {
        let store = SessionStore::new(Duration::from_secs(10), Duration::from_secs(4));
        let outcome = store
            .create_or_rotate(None, String::from("password:admin"), None)
            .expect("create session");
        assert!(outcome.replaced_session_id.is_none());
        assert!(outcome.evicted_session_id.is_none());
        let created = outcome.created;
        assert!(created.cookie_token.len() >= 43);
        assert!(created.snapshot.csrf_token.len() >= 43);

        // Le Debug ne révèle ni le cookie ni le jeton CSRF.
        let dbg_str = format!("{created:?}");
        assert!(!dbg_str.contains(created.cookie_token.as_str()));
        assert!(!dbg_str.contains(created.snapshot.csrf_token.as_str()));

        let now = Instant::now();
        let active = store
            .get_and_touch_at(&created.cookie_token, now + Duration::from_secs(2))
            .expect("session active avant idle");
        assert_eq!(active.actor_label, "password:admin");

        // Inactivité dépassée (>= 4s après le dernier touch à +2s => à +7s)
        assert!(
            store
                .get_and_touch_at(&created.cookie_token, now + Duration::from_secs(7))
                .is_none()
        );

        // Rotation anti session-fixation : l'ancien jeton est invalidé.
        let s1 = store
            .create_or_rotate(None, String::from("local:none"), None)
            .expect("s1")
            .created;
        let rot = store
            .create_or_rotate(Some(&s1.cookie_token), String::from("password:admin"), None)
            .expect("s2");
        assert_eq!(
            rot.replaced_session_id.as_deref(),
            Some(s1.snapshot.session_id.as_str())
        );
        assert!(store.get_and_touch(&s1.cookie_token).is_none());
        assert!(!store.contains_session_id(&s1.snapshot.session_id));
        assert!(store.contains_session_id(&rot.created.snapshot.session_id));
        assert!(store.get_and_touch(&rot.created.cookie_token).is_some());
        assert_ne!(
            s1.snapshot.csrf_token.as_str(),
            rot.created.snapshot.csrf_token.as_str()
        );
    }

    #[test]
    fn session_store_returns_evicted_lru_session_id_at_capacity() {
        let store =
            SessionStore::with_capacity(Duration::from_secs(60), Duration::from_secs(30), 2);
        let s1 = store
            .create_or_rotate(None, String::from("u1"), None)
            .expect("s1")
            .created;
        let s2 = store
            .create_or_rotate(None, String::from("u2"), None)
            .expect("s2")
            .created;
        // Toucher s2 plus tard pour rendre s1 la plus ancienne.
        let _ = store.get_and_touch_at(&s2.cookie_token, Instant::now() + Duration::from_millis(5));

        let s3 = store
            .create_or_rotate(None, String::from("u3"), None)
            .expect("s3");
        assert_eq!(
            s3.evicted_session_id.as_deref(),
            Some(s1.snapshot.session_id.as_str())
        );
        assert!(store.get_and_touch(&s1.cookie_token).is_none());
        assert!(store.get_and_touch(&s2.cookie_token).is_some());
        assert!(store.get_and_touch(&s3.created.cookie_token).is_some());
    }
}

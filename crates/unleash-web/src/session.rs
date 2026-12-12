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
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::error::WebError;

/// Plafond maximal de sessions simultanées conservées en mémoire.
pub const MAX_ACTIVE_SESSIONS: usize = 4_096;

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
    last_seen: Instant,
    oidc_end_session_endpoint: Option<String>,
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
}

impl fmt::Debug for SessionSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionSnapshot")
            .field("session_id", &self.session_id)
            .field("actor_label", &self.actor_label)
            .field("display_name", &self.display_name)
            .field("read_only", &self.read_only)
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
pub struct SessionStore {
    ttl: Duration,
    idle_timeout: Duration,
    max_sessions: usize,
    sessions: Mutex<HashMap<[u8; 32], SessionEntry>>,
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.sessions.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("SessionStore")
            .field("ttl", &self.ttl)
            .field("idle_timeout", &self.idle_timeout)
            .field("max_sessions", &self.max_sessions)
            .field("active_count", &count)
            .finish()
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
        Self {
            ttl,
            idle_timeout,
            max_sessions: max_sessions.max(1),
            sessions: Mutex::new(HashMap::new()),
        }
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
        let cookie_token = generate_random_token_256()?;
        let csrf_token = generate_random_token_256()?;
        let session_id = generate_session_id()?;
        let key = sha256_digest(cookie_token.as_bytes());
        let now = Instant::now();

        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let replaced_session_id = previous_token.and_then(|old| {
            let old_key = sha256_digest(old.as_bytes());
            guard.remove(&old_key).map(|entry| entry.session_id)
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
                last_seen: now,
                oidc_end_session_endpoint,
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
        let expired = match guard.get(&key) {
            Some(entry) => self.is_expired(entry, now),
            None => return None,
        };
        if expired {
            guard.remove(&key);
            return None;
        }
        let entry = guard.get_mut(&key)?;
        entry.last_seen = now;
        Some(SessionSnapshot {
            session_id: entry.session_id.clone(),
            actor_label: entry.actor_label.clone(),
            display_name: entry.display_name.clone(),
            read_only: entry.read_only,
            csrf_token: entry.csrf_token.clone(),
        })
    }

    /// Révoque immédiatement la session associée au jeton cookie opaque.
    #[must_use]
    pub fn revoke(&self, raw_token: &str) -> Option<RevokedSession> {
        if raw_token.is_empty() {
            return None;
        }
        let key = sha256_digest(raw_token.as_bytes());
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&key).map(|entry| RevokedSession {
            session_id: entry.session_id,
            actor_label: entry.actor_label,
            oidc_end_session_endpoint: entry.oidc_end_session_endpoint,
        })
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
        now.saturating_duration_since(entry.created_at) >= self.ttl
            || now.saturating_duration_since(entry.last_seen) >= self.idle_timeout
    }

    fn purge_expired_locked(&self, map: &mut HashMap<[u8; 32], SessionEntry>, now: Instant) {
        map.retain(|_, entry| !self.is_expired(entry, now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

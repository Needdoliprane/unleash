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
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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
const MAX_SHARED_REGISTRY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PENDING_JOURNAL_BYTES: u64 = 4 * 1024 * 1024;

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
    last_seen_unix: i64,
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

/// Statut explicite de propagation d'une révocation de session (`ASTRA-144`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevocationPropagation {
    /// Instance locale sans registre partagé (révocation locale seule).
    LocalOnly,
    /// Révocation écrite et confirmée dans le registre partagé multi-réplicas.
    Confirmed,
    /// Révocation locale effectuée mais confirmation distante en attente : une obligation durable
    /// locale est enregistrée pour reprise automatique dès rétablissement du registre.
    PendingPropagation,
    /// Révocation locale effectuée mais la persistance partagée et la durabilité locale de
    /// l'obligation ont échoué : aucune reprise automatique n'est garantie.
    Failed,
}

/// Résultat structuré d'une révocation explicite de session (`ASTRA-144`).
#[derive(Debug)]
pub struct RevokeOutcome {
    /// Métadonnées de la session révoquée localement (`None` si inconnue ou déjà révoquée).
    pub session: Option<RevokedSession>,
    /// Confirmation explicite de portée locale ou de propagation au registre partagé.
    pub propagation: RevocationPropagation,
}

/// Indisponibilité du registre partagé de sessions (`ASTRA-143`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedSessionRegistryUnavailable {
    /// Motif borné non secret de l'indisponibilité.
    pub reason: String,
}

impl fmt::Display for SharedSessionRegistryUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "registre partagé de sessions indisponible : {}",
            self.reason
        )
    }
}

impl std::error::Error for SharedSessionRegistryUnavailable {}

/// Enregistrement minimal d'activité partagée (aucune donnée d'identité supplémentaire, `ASTRA-143`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedActivityRecord {
    /// Horodatage Unix (secondes) de la dernière activité confirmée tous réplicas confondus.
    pub last_activity_unix: i64,
    /// Échéance absolue Unix (secondes) initiale de la session (jamais prolongée).
    pub expires_at_unix: i64,
}

/// État sérialisé du registre partagé multi-réplicas (`ASTRA-143` / `ASTRA-144`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedSessionRegistryState {
    /// Version du schéma du registre (`2`).
    pub version: u8,
    /// Sessions révoquées (`session_id -> expires_at_unix`).
    #[serde(default)]
    pub revocations: HashMap<String, i64>,
    /// Activité partagée par session (`session_id -> { last_activity_unix, expires_at_unix }`).
    #[serde(default)]
    pub last_activity: HashMap<String, SharedActivityRecord>,
}

impl Default for SharedSessionRegistryState {
    fn default() -> Self {
        Self {
            version: SHARED_REGISTRY_VERSION,
            revocations: HashMap::new(),
            last_activity: HashMap::new(),
        }
    }
}

const SHARED_REGISTRY_VERSION: u8 = 2;
const PENDING_JOURNAL_VERSION: u8 = 1;

/// Port de stockage sérialisé pour le registre partagé multi-réplicas (`ASTRA-143` / `ASTRA-144`).
pub trait SharedSessionRegistryPort: Send + Sync + fmt::Debug {
    /// Exécute une transaction atomique sérialisée (lecture + décision conditionnelle + écriture
    /// si le callback retourne `true`) sur le registre partagé.
    ///
    /// # Errors
    /// Retourne un motif borné non secret si le registre est illisible, non verrouillable ou
    /// impossible à persister de manière fiable.
    fn transact(
        &self,
        mutate: &mut dyn FnMut(&mut SharedSessionRegistryState) -> bool,
    ) -> Result<(), String>;
}

/// Implémentation fichier du registre partagé protégée par verrou OS exclusif et renommage `0600`.
#[derive(Debug, Clone)]
pub struct FileSharedSessionRegistry {
    path: PathBuf,
    lock_path: PathBuf,
}

impl FileSharedSessionRegistry {
    /// Construit un registre partagé fichier sur `path` avec verrou compagnon `.lock`.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        let lock_name = format!(
            "{}.lock",
            path.file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or("sessions")
        );
        let lock_path = path.with_file_name(lock_name);
        Self { path, lock_path }
    }
}

impl SharedSessionRegistryPort for FileSharedSessionRegistry {
    fn transact(
        &self,
        mutate: &mut dyn FnMut(&mut SharedSessionRegistryState) -> bool,
    ) -> Result<(), String> {
        let lock_file = open_lock_file_private(&self.lock_path)?;
        lock_file
            .lock()
            .map_err(|err| format!("verrou exclusif registre partagé : {err}"))?;
        let mut state = match read_private_file_bounded(&self.path, MAX_SHARED_REGISTRY_BYTES) {
            Ok(raw) => parse_shared_registry_json(&raw)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                SharedSessionRegistryState::default()
            }
            Err(err) => return Err(format!("lecture registre partagé impossible : {err}")),
        };
        let dirty = mutate(&mut state);
        if dirty {
            state.version = SHARED_REGISTRY_VERSION;
            let payload = serde_json::to_vec(&state)
                .map_err(|err| format!("sérialisation registre partagé : {err}"))?;
            write_private_bytes_atomic(&self.path, &payload)?;
        }
        drop(lock_file);
        Ok(())
    }
}

fn default_pending_revocations_path(revocation_file: &Path) -> PathBuf {
    let name = format!(
        "{}.pending.json",
        revocation_file
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("revocations")
    );
    revocation_file.with_file_name(name)
}

fn parse_shared_registry_json(raw: &str) -> Result<SharedSessionRegistryState, String> {
    if raw.trim().is_empty() {
        return Ok(SharedSessionRegistryState::default());
    }
    if let Ok(state) = serde_json::from_str::<SharedSessionRegistryState>(raw)
        && state.version == SHARED_REGISTRY_VERSION
    {
        return Ok(state);
    }
    if let Ok(legacy) = serde_json::from_str::<HashMap<String, i64>>(raw) {
        return Ok(SharedSessionRegistryState {
            version: SHARED_REGISTRY_VERSION,
            revocations: legacy,
            last_activity: HashMap::new(),
        });
    }
    Err(String::from(
        "format de registre partagé invalide ou corrompu",
    ))
}

fn read_private_file_bounded(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    use std::io::Read as _;
    #[cfg(unix)]
    let file = {
        let fd = rustix::fs::open(
            path,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(std::io::Error::from)?;
        std::fs::File::from(fd)
    };
    #[cfg(not(unix))]
    let file = {
        if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "lien symbolique refusé",
            ));
        }
        std::fs::File::open(path)?
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "fichier régulier requis",
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "taille maximale autorisée dépassée",
        ));
    }
    String::from_utf8(buf).map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

fn open_lock_file_private(path: &Path) -> Result<std::fs::File, String> {
    #[cfg(unix)]
    let file = {
        let fd = rustix::fs::open(
            path,
            rustix::fs::OFlags::CREATE
                | rustix::fs::OFlags::RDWR
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::from_raw_mode(0o600),
        )
        .map_err(|err| format!("ouverture verrou fichier partagé : {err}"))?;
        std::fs::File::from(fd)
    };
    #[cfg(not(unix))]
    let file = {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(String::from(
                "ouverture verrou fichier partagé : lien symbolique refusé",
            ));
        }
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|err| format!("ouverture verrou fichier partagé : {err}"))?
    };
    let meta = file
        .metadata()
        .map_err(|err| format!("métadonnées verrou fichier partagé : {err}"))?;
    if !meta.is_file() {
        return Err(String::from(
            "verrou fichier partagé : fichier régulier requis",
        ));
    }
    Ok(file)
}

fn write_private_bytes_atomic(path: &Path, payload: &[u8]) -> Result<(), String> {
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|err| format!("entropie fichier temporaire : {err}"))?;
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
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|err| format!("création fichier temporaire privé : {err}"))?;
        if let Err(err) = f.write_all(payload).and_then(|()| f.sync_all()) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("écriture fichier temporaire privé : {err}"));
        }
    }
    #[cfg(not(unix))]
    if let Err(err) = std::fs::write(&tmp_path, payload) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("écriture fichier temporaire : {err}"));
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("renommage atomique registre : {err}"));
    }
    Ok(())
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingRevocationJournal {
    version: u8,
    #[serde(default)]
    pending: HashMap<String, i64>,
}

fn read_pending_journal(path: &Path) -> Result<HashMap<String, i64>, String> {
    match read_private_file_bounded(path, MAX_PENDING_JOURNAL_BYTES) {
        Ok(raw) => {
            let parsed: PendingRevocationJournal = serde_json::from_str(&raw)
                .map_err(|err| format!("lecture journal révocations en attente : {err}"))?;
            if parsed.version != PENDING_JOURNAL_VERSION {
                return Err(String::from("version journal révocations invalide"));
            }
            Ok(parsed.pending)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(err) => Err(format!("lecture journal révocations en attente : {err}")),
    }
}

fn write_pending_journal(path: &Path, pending: &HashMap<String, i64>) -> Result<(), String> {
    if pending.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("nettoyage journal révocations : {err}")),
        };
    }
    let payload = serde_json::to_vec(&PendingRevocationJournal {
        version: PENDING_JOURNAL_VERSION,
        pending: pending.clone(),
    })
    .map_err(|err| format!("sérialisation journal révocations : {err}"))?;
    write_private_bytes_atomic(path, &payload)
}

/// Source d'horloge Unix (secondes) commune injectable pour les tests multi-réplicas (`ASTRA-143`).
pub type SharedUnixClock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn default_unix_clock() -> SharedUnixClock {
    Arc::new(|| Utc::now().timestamp())
}

enum SharedLookupCandidate {
    Cached {
        sid: String,
        signed_expiry: i64,
        last_seen_unix: i64,
        snapshot: SessionSnapshot,
    },
    Signed(SignedSessionPayload),
}

enum SharedTouchDecision {
    Active(i64),
    Revoked,
    AbsoluteExpired,
    IdleExpired,
}

enum SharedIdleCheckDecision {
    StillActive(i64),
    Revoked,
    AbsoluteExpired,
    IdleExpired,
}

/// Magasin en mémoire borné des sessions authentifiées d'`unleash-web`.
///
/// Lorsque `signing_key` est renseigné (`HA-Active`, `replicas >= 2`), les jetons cookie sont
/// signés en HMAC-SHA256 afin que tout réplica partageant la même clé valide immédiatement
/// une session ouverte sur un autre Pod. Lorsque le registre partagé (`revocation_file` ou
/// [`SharedSessionRegistryPort`]) est configuré, l'activité multi-réplicas (`ASTRA-143`) et
/// la propagation durable des révocations (`ASTRA-144`) sont arbitrées de manière sérialisée.
pub struct SessionStore {
    ttl: Duration,
    idle_timeout: Duration,
    max_sessions: usize,
    signing_key: Option<Zeroizing<Vec<u8>>>,
    shared_registry: Option<Arc<dyn SharedSessionRegistryPort>>,
    pending_revocations_file: Option<PathBuf>,
    clock_unix: SharedUnixClock,
    sessions: Mutex<HashMap<[u8; 32], SessionEntry>>,
    revoked: Mutex<HashMap<String, i64>>,
    pending_revocations: Mutex<HashMap<String, i64>>,
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.sessions.lock().map(|g| g.len()).unwrap_or(0);
        let revoked_count = self.revoked.lock().map(|g| g.len()).unwrap_or(0);
        let pending_count = self
            .pending_revocations
            .lock()
            .map(|g| g.len())
            .unwrap_or(0);
        f.debug_struct("SessionStore")
            .field("ttl", &self.ttl)
            .field("idle_timeout", &self.idle_timeout)
            .field("max_sessions", &self.max_sessions)
            .field("multi_pod_signed", &self.signing_key.is_some())
            .field("shared_registry", &self.shared_registry.is_some())
            .field("active_count", &count)
            .field("revoked_count", &revoked_count)
            .field("pending_revocation_count", &pending_count)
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

    /// Crée un magasin de sessions multi-Pod avec registre partagé fichier (`HYP-UNL-037`,
    /// `ASTRA-143`, `ASTRA-144`).
    #[must_use]
    pub fn with_capacity_signing_and_revocation(
        ttl: Duration,
        idle_timeout: Duration,
        max_sessions: usize,
        signing_key: Option<Zeroizing<Vec<u8>>>,
        revocation_file: Option<PathBuf>,
    ) -> Self {
        let (shared_registry, pending_file) = match (&signing_key, revocation_file) {
            (Some(_), Some(path)) => {
                let pending = default_pending_revocations_path(&path);
                let port: Arc<dyn SharedSessionRegistryPort> =
                    Arc::new(FileSharedSessionRegistry::new(path));
                (Some(port), Some(pending))
            }
            _ => (None, None),
        };
        Self::with_shared_registry(
            ttl,
            idle_timeout,
            max_sessions,
            signing_key,
            shared_registry,
            pending_file,
            default_unix_clock(),
        )
    }

    /// Crée un magasin de sessions avec port de registre partagé, journal d'obligations de
    /// révocation local et horloge Unix injectable (`ASTRA-143`, `ASTRA-144`).
    #[must_use]
    pub fn with_shared_registry(
        ttl: Duration,
        idle_timeout: Duration,
        max_sessions: usize,
        signing_key: Option<Zeroizing<Vec<u8>>>,
        shared_registry: Option<Arc<dyn SharedSessionRegistryPort>>,
        pending_revocations_file: Option<PathBuf>,
        clock_unix: SharedUnixClock,
    ) -> Self {
        let initial_pending = match pending_revocations_file.as_deref() {
            Some(p) => match read_pending_journal(p) {
                Ok(pending) => pending,
                Err(err) => {
                    tracing::warn!(
                        error_code = "SESSION_REVOCATION_JOURNAL_CORRUPT",
                        error = %err,
                        "Journal local de révocations en attente illisible ou corrompu au démarrage"
                    );
                    HashMap::new()
                }
            },
            None => HashMap::new(),
        };
        let store = Self {
            ttl,
            idle_timeout,
            max_sessions: max_sessions.max(1),
            signing_key,
            shared_registry,
            pending_revocations_file,
            clock_unix,
            sessions: Mutex::new(HashMap::new()),
            revoked: Mutex::new(HashMap::new()),
            pending_revocations: Mutex::new(initial_pending),
        };
        if store.is_shared_registry_mode() {
            let _ = store.flush_pending_revocations();
        }
        store
    }

    /// Indique si le mode sessions signées multi-Pod (`HA-Active`) est actif.
    #[must_use]
    pub const fn is_multi_pod_signed(&self) -> bool {
        self.signing_key.is_some()
    }

    /// Indique si le profil multi-réplicas avec registre partagé est actif (`ASTRA-143`/`144`).
    #[must_use]
    pub const fn is_shared_registry_mode(&self) -> bool {
        self.signing_key.is_some() && self.shared_registry.is_some()
    }

    /// Retourne le nombre d'obligations de révocation durablement en attente de propagation.
    #[must_use]
    pub fn pending_revocation_count(&self) -> usize {
        self.pending_revocations
            .lock()
            .map(|g| g.len())
            .unwrap_or(0)
    }

    fn now_unix(&self) -> i64 {
        (self.clock_unix)()
    }

    fn idle_timeout_secs(&self) -> i64 {
        i64::try_from(self.idle_timeout.as_secs()).unwrap_or(i64::MAX)
    }

    fn shared_registry_cap(&self) -> usize {
        self.max_sessions.saturating_mul(4).max(64)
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
    /// Retourne [`WebError::Server`] si l'aléa cryptographique échoue ou si le registre partagé
    /// est indisponible en mode multi-réplicas.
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
        let now_unix = self.now_unix();
        let ttl_secs = i64::try_from(self.ttl.as_secs()).unwrap_or(28_800);
        let expires_at_unix = now_unix.saturating_add(ttl_secs);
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
                    exp: expires_at_unix,
                    end: oidc_end_session_endpoint.clone(),
                    ws: authorized_workspaces.clone(),
                },
            )?
        } else {
            generate_random_token_256()?
        };
        let key = sha256_digest(cookie_token.as_bytes());
        let now = Instant::now();

        let replaced_entry = self.take_replaced_session(previous_token, now_unix, expires_at_unix);

        if let Some((ref old_sid, old_exp)) = replaced_entry {
            self.cache_local_revocation(old_sid, old_exp, now_unix);
        }

        if self.is_shared_registry_mode() {
            self.register_created_session_in_shared_registry(
                &session_id,
                now_unix,
                expires_at_unix,
                replaced_entry.as_ref(),
            )?;
            let _ = self.purge_expired_at(now);
        } else if let Some((ref old_sid, old_exp)) = replaced_entry {
            self.record_local_signed_revocation(old_sid, old_exp, now_unix);
        }

        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.is_shared_registry_mode() {
            self.purge_expired_locked(&mut guard, now);
        }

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
                signed_expiry: self.signing_key.as_ref().map(|_| expires_at_unix),
                last_seen: now,
                last_seen_unix: now_unix,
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
            replaced_session_id: replaced_entry.map(|(sid, _)| sid),
            evicted_session_id,
        })
    }

    /// Résout une session par son jeton cookie opaque, vérifie les expirations absolue et
    /// d'inactivité (locales ou partagées selon le profil), et rafraîchit la dernière activité.
    #[must_use]
    pub fn get_and_touch(&self, raw_token: &str) -> Option<SessionSnapshot> {
        self.get_and_touch_at_checked(raw_token, Instant::now())
            .ok()
            .flatten()
    }

    /// Variante qui distingue explicitement une indisponibilité du registre partagé (`ASTRA-143`)
    /// d'une session absente, révoquée ou expirée.
    ///
    /// # Errors
    /// Retourne [`SharedSessionRegistryUnavailable`] si le registre partagé multi-réplicas est
    /// illisible ou indisponible (refus fail-closed sans fabrication d'activité).
    pub fn get_and_touch_checked(
        &self,
        raw_token: &str,
    ) -> Result<Option<SessionSnapshot>, SharedSessionRegistryUnavailable> {
        self.get_and_touch_at_checked(raw_token, Instant::now())
    }

    /// Variante testable avec horloge monotone explicite `now`.
    #[must_use]
    pub fn get_and_touch_at(&self, raw_token: &str, now: Instant) -> Option<SessionSnapshot> {
        self.get_and_touch_at_checked(raw_token, now).ok().flatten()
    }

    /// Variante testable avec horloge monotone explicite `now` remontant l'indisponibilité du
    /// registre partagé (`ASTRA-143`).
    ///
    /// # Errors
    /// Retourne [`SharedSessionRegistryUnavailable`] en mode multi-réplicas si la décision
    /// commune ne peut pas être lue ou persistée.
    pub fn get_and_touch_at_checked(
        &self,
        raw_token: &str,
        now: Instant,
    ) -> Result<Option<SessionSnapshot>, SharedSessionRegistryUnavailable> {
        if raw_token.is_empty() {
            return Ok(None);
        }
        if self.is_shared_registry_mode() {
            return self.get_and_touch_shared(raw_token, now);
        }
        Ok(self.get_and_touch_local_only(raw_token, now))
    }

    /// Résout en lecture seule une session locale ou signée pour autoriser une déconnexion
    /// explicite (`POST /api/v1/auth/logout`) lorsque le registre partagé est indisponible
    /// (`ASTRA-144`), sans muter le cache local afin qu'un rejet CSRF reste sans effet de bord.
    #[must_use]
    pub fn resolve_for_logout(&self, raw_token: &str) -> Option<SessionSnapshot> {
        if raw_token.is_empty() {
            return None;
        }
        let key = sha256_digest(raw_token.as_bytes());
        let now = Instant::now();
        let now_unix = self.now_unix();
        {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.get(&key) {
                if self.is_expired(entry, now)
                    || self.is_locally_revoked(&entry.session_id, now_unix)
                {
                    return None;
                }
                return Some(SessionSnapshot {
                    session_id: entry.session_id.clone(),
                    actor_label: entry.actor_label.clone(),
                    display_name: entry.display_name.clone(),
                    read_only: entry.read_only,
                    csrf_token: entry.csrf_token.clone(),
                    authorized_workspaces: entry.authorized_workspaces.clone(),
                });
            }
        }
        let signing_key = self.signing_key.as_ref()?;
        let payload = verify_signed_session_payload(signing_key, raw_token, now_unix)?;
        if self.is_locally_revoked(&payload.sid, now_unix) {
            return None;
        }
        Some(SessionSnapshot {
            session_id: payload.sid,
            actor_label: payload.act,
            display_name: payload.dn,
            read_only: payload.ro,
            csrf_token: Zeroizing::new(payload.csrf),
            authorized_workspaces: payload.ws,
        })
    }

    fn get_and_touch_local_only(&self, raw_token: &str, now: Instant) -> Option<SessionSnapshot> {
        let key = sha256_digest(raw_token.as_bytes());
        let now_unix = self.now_unix();
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get(&key) {
            if self.expire_locally(entry, now)
                || self.is_locally_revoked(&entry.session_id, now_unix)
            {
                guard.remove(&key);
                return None;
            }
            let entry = guard.get_mut(&key)?;
            entry.last_seen = now;
            entry.last_seen_unix = now_unix;
            return Some(SessionSnapshot {
                session_id: entry.session_id.clone(),
                actor_label: entry.actor_label.clone(),
                display_name: entry.display_name.clone(),
                read_only: entry.read_only,
                csrf_token: entry.csrf_token.clone(),
                authorized_workspaces: entry.authorized_workspaces.clone(),
            });
        }

        // Repli multi-Pod signé sans registre partagé (tests locaux).
        let signing_key = self.signing_key.as_ref()?;
        let payload = verify_signed_session_payload(signing_key, raw_token, now_unix)?;
        let remaining =
            Duration::from_secs(u64::try_from(payload.exp.checked_sub(now_unix)?).ok()?);
        let age =
            Duration::from_secs(u64::try_from(now_unix.saturating_sub(payload.iat).max(0)).ok()?);
        let lifetime = remaining.min(self.ttl.checked_sub(age)?);
        if lifetime.is_zero() || self.is_locally_revoked(&payload.sid, now_unix) {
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
                last_seen_unix: now_unix,
                oidc_end_session_endpoint: payload.end,
                authorized_workspaces: payload.ws,
            },
        );
        Some(snapshot)
    }

    fn take_replaced_session(
        &self,
        previous_token: Option<&str>,
        now_unix: i64,
        default_expiry: i64,
    ) -> Option<(String, i64)> {
        let old = previous_token?;
        let old_key = sha256_digest(old.as_bytes());
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&old_key);
        if let Some(entry) = removed {
            return Some((
                entry.session_id,
                entry.signed_expiry.unwrap_or(default_expiry),
            ));
        }
        let signing_key = self.signing_key.as_ref()?;
        verify_signed_session_payload(signing_key, old, now_unix).map(|p| (p.sid, p.exp))
    }

    fn register_created_session_in_shared_registry(
        &self,
        session_id: &str,
        now_unix: i64,
        expires_at_unix: i64,
        replaced_entry: Option<&(String, i64)>,
    ) -> Result<(), WebError> {
        let Some(ref registry) = self.shared_registry else {
            return Ok(());
        };
        let sid_clone = session_id.to_owned();
        let replaced_clone = replaced_entry.cloned();
        let pending_snapshot = self.snapshot_live_pending_revocations(now_unix);
        let cap = self.shared_registry_cap();
        registry
            .transact(&mut |state| {
                prune_shared_state(state, now_unix, cap);
                for (psid, pexp) in &pending_snapshot {
                    state
                        .revocations
                        .entry(psid.clone())
                        .and_modify(|cur| *cur = (*cur).max(*pexp))
                        .or_insert(*pexp);
                    state.last_activity.remove(psid);
                }
                if let Some((ref old_sid, old_exp)) = replaced_clone {
                    state
                        .revocations
                        .entry(old_sid.clone())
                        .and_modify(|cur| *cur = (*cur).max(old_exp))
                        .or_insert(old_exp);
                    state.last_activity.remove(old_sid);
                }
                state.last_activity.insert(
                    sid_clone.clone(),
                    SharedActivityRecord {
                        last_activity_unix: now_unix,
                        expires_at_unix,
                    },
                );
                true
            })
            .map_err(|reason| {
                WebError::Server(format!(
                    "registre partagé de sessions indisponible : {reason}"
                ))
            })?;
        if !pending_snapshot.is_empty() {
            self.retire_pending_revocations(&pending_snapshot, now_unix);
        }
        Ok(())
    }

    fn resolve_shared_lookup_candidate(
        &self,
        signing_key: &[u8],
        raw_token: &str,
        key: [u8; 32],
        now_unix: i64,
    ) -> Option<SharedLookupCandidate> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get(&key) {
            let Some(exp) = entry.signed_expiry else {
                guard.remove(&key);
                return None;
            };
            if exp <= now_unix {
                guard.remove(&key);
                return None;
            }
            return Some(SharedLookupCandidate::Cached {
                sid: entry.session_id.clone(),
                signed_expiry: exp,
                last_seen_unix: entry.last_seen_unix,
                snapshot: SessionSnapshot {
                    session_id: entry.session_id.clone(),
                    actor_label: entry.actor_label.clone(),
                    display_name: entry.display_name.clone(),
                    read_only: entry.read_only,
                    csrf_token: entry.csrf_token.clone(),
                    authorized_workspaces: entry.authorized_workspaces.clone(),
                },
            });
        }
        drop(guard);
        verify_signed_session_payload(signing_key, raw_token, now_unix)
            .map(SharedLookupCandidate::Signed)
    }

    fn transact_shared_touch(
        &self,
        registry: &dyn SharedSessionRegistryPort,
        sid: &str,
        now_unix: i64,
        signed_expiry: i64,
        fallback_activity: i64,
    ) -> Result<SharedTouchDecision, SharedSessionRegistryUnavailable> {
        let idle_secs = self.idle_timeout_secs();
        let cap = self.shared_registry_cap();
        let pending_snapshot = self.snapshot_live_pending_revocations(now_unix);
        let mut decision = SharedTouchDecision::AbsoluteExpired;
        registry
            .transact(&mut |state| {
                let mut dirty = prune_shared_state(state, now_unix, cap);
                for (psid, pexp) in &pending_snapshot {
                    let already_ok = state.revocations.get(psid).is_some_and(|cur| *cur >= *pexp)
                        && !state.last_activity.contains_key(psid);
                    if !already_ok {
                        state
                            .revocations
                            .entry(psid.clone())
                            .and_modify(|cur| *cur = (*cur).max(*pexp))
                            .or_insert(*pexp);
                        state.last_activity.remove(psid);
                        dirty = true;
                    }
                }
                if state.revocations.contains_key(sid) {
                    decision = SharedTouchDecision::Revoked;
                    return dirty;
                }
                if signed_expiry <= now_unix {
                    if state.last_activity.remove(sid).is_some() {
                        dirty = true;
                    }
                    decision = SharedTouchDecision::AbsoluteExpired;
                    return dirty;
                }
                let prev_activity = state
                    .last_activity
                    .get(sid)
                    .map_or(fallback_activity, |rec| rec.last_activity_unix);
                if now_unix.saturating_sub(prev_activity) >= idle_secs {
                    state
                        .revocations
                        .entry(sid.to_owned())
                        .and_modify(|cur| *cur = (*cur).max(signed_expiry))
                        .or_insert(signed_expiry);
                    state.last_activity.remove(sid);
                    decision = SharedTouchDecision::IdleExpired;
                    return true;
                }
                let updated_activity = prev_activity.max(now_unix);
                let preserved_exp = state
                    .last_activity
                    .get(sid)
                    .map_or(signed_expiry, |rec| rec.expires_at_unix.min(signed_expiry));
                if preserved_exp <= now_unix {
                    state.last_activity.remove(sid);
                    decision = SharedTouchDecision::AbsoluteExpired;
                    return true;
                }
                let new_rec = SharedActivityRecord {
                    last_activity_unix: updated_activity,
                    expires_at_unix: preserved_exp,
                };
                if state.last_activity.get(sid) != Some(&new_rec) {
                    state.last_activity.insert(sid.to_owned(), new_rec);
                    dirty = true;
                }
                decision = SharedTouchDecision::Active(updated_activity);
                dirty
            })
            .map_err(|reason| SharedSessionRegistryUnavailable { reason })?;
        if !pending_snapshot.is_empty() {
            self.retire_pending_revocations(&pending_snapshot, now_unix);
        }
        Ok(decision)
    }

    fn apply_shared_active_candidate(
        &self,
        key: [u8; 32],
        candidate: SharedLookupCandidate,
        now: Instant,
        now_unix: i64,
        updated_activity: i64,
    ) -> Option<SessionSnapshot> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match candidate {
            SharedLookupCandidate::Cached { snapshot, .. } => {
                if let Some(entry) = guard.get_mut(&key) {
                    entry.last_seen = now;
                    entry.last_seen_unix = updated_activity;
                }
                Some(snapshot)
            }
            SharedLookupCandidate::Signed(payload) => {
                let rem_secs = payload
                    .exp
                    .checked_sub(now_unix)
                    .and_then(|s| u64::try_from(s).ok())?;
                let age_secs =
                    u64::try_from(now_unix.saturating_sub(payload.iat).max(0)).unwrap_or(0);
                let ttl_remaining = self.ttl.checked_sub(Duration::from_secs(age_secs))?;
                let lifetime = Duration::from_secs(rem_secs).min(ttl_remaining);
                if lifetime.is_zero() {
                    return None;
                }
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
                        last_seen_unix: updated_activity,
                        oidc_end_session_endpoint: payload.end,
                        authorized_workspaces: payload.ws,
                    },
                );
                Some(snapshot)
            }
        }
    }

    fn get_and_touch_shared(
        &self,
        raw_token: &str,
        now: Instant,
    ) -> Result<Option<SessionSnapshot>, SharedSessionRegistryUnavailable> {
        let Some(ref signing_key) = self.signing_key else {
            return Ok(None);
        };
        let Some(ref registry) = self.shared_registry else {
            return Ok(None);
        };
        let key = sha256_digest(raw_token.as_bytes());
        let now_unix = self.now_unix();
        let Some(candidate) =
            self.resolve_shared_lookup_candidate(signing_key, raw_token, key, now_unix)
        else {
            return Ok(None);
        };
        let (sid, signed_expiry, fallback_activity) = match &candidate {
            SharedLookupCandidate::Cached {
                sid,
                signed_expiry,
                last_seen_unix,
                ..
            } => (sid.clone(), *signed_expiry, *last_seen_unix),
            SharedLookupCandidate::Signed(payload) => {
                (payload.sid.clone(), payload.exp, payload.iat)
            }
        };
        if self.is_locally_revoked(&sid, now_unix) {
            self.sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key);
            return Ok(None);
        }
        match self.transact_shared_touch(
            registry.as_ref(),
            &sid,
            now_unix,
            signed_expiry,
            fallback_activity,
        )? {
            SharedTouchDecision::Revoked | SharedTouchDecision::IdleExpired => {
                self.cache_local_revocation(&sid, signed_expiry, now_unix);
                self.sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&key);
                Ok(None)
            }
            SharedTouchDecision::AbsoluteExpired => {
                self.sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&key);
                Ok(None)
            }
            SharedTouchDecision::Active(updated_activity) => Ok(
                self.apply_shared_active_candidate(key, candidate, now, now_unix, updated_activity)
            ),
        }
    }

    /// Révoque immédiatement la session associée au jeton cookie opaque ou signé.
    #[must_use]
    pub fn revoke(&self, raw_token: &str) -> Option<RevokedSession> {
        self.revoke_with_propagation(raw_token).session
    }

    /// Révoque immédiatement la session locale et retourne la confirmation explicite de portée
    /// locale ou de propagation vers le registre partagé (`ASTRA-144`).
    #[must_use]
    pub fn revoke_with_propagation(&self, raw_token: &str) -> RevokeOutcome {
        let default_prop = if self.is_shared_registry_mode() {
            RevocationPropagation::Confirmed
        } else {
            RevocationPropagation::LocalOnly
        };
        if raw_token.is_empty() {
            return RevokeOutcome {
                session: None,
                propagation: default_prop,
            };
        }
        let key = sha256_digest(raw_token.as_bytes());
        let now_unix = self.now_unix();
        let ttl_secs = i64::try_from(self.ttl.as_secs()).unwrap_or(28_800);

        let local_removed = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(&key)
        };

        let (revoked_session, expires_at_unix) = if let Some(entry) = local_removed {
            let exp = entry
                .signed_expiry
                .unwrap_or_else(|| now_unix.saturating_add(ttl_secs));
            (
                RevokedSession {
                    session_id: entry.session_id,
                    actor_label: entry.actor_label,
                    oidc_end_session_endpoint: entry.oidc_end_session_endpoint,
                },
                exp,
            )
        } else if let Some(ref signing_key) = self.signing_key {
            let Some(payload) = verify_signed_session_payload(signing_key, raw_token, now_unix)
            else {
                return RevokeOutcome {
                    session: None,
                    propagation: default_prop,
                };
            };
            if self.is_locally_revoked(&payload.sid, now_unix) {
                return RevokeOutcome {
                    session: None,
                    propagation: default_prop,
                };
            }
            (
                RevokedSession {
                    session_id: payload.sid,
                    actor_label: payload.act,
                    oidc_end_session_endpoint: payload.end,
                },
                payload.exp,
            )
        } else {
            return RevokeOutcome {
                session: None,
                propagation: RevocationPropagation::LocalOnly,
            };
        };

        if self.signing_key.is_some() {
            self.cache_local_revocation(&revoked_session.session_id, expires_at_unix, now_unix);
        }

        let propagation = if self.is_shared_registry_mode() {
            self.publish_shared_revocation_durable(
                &revoked_session.session_id,
                expires_at_unix,
                now_unix,
            )
        } else {
            RevocationPropagation::LocalOnly
        };

        RevokeOutcome {
            session: Some(revoked_session),
            propagation,
        }
    }

    /// Rejoue de manière idempotente les obligations durables de révocation en attente vers le
    /// registre partagé (`ASTRA-144`). Retourne le nombre d'obligations soldées (publiées, déjà
    /// présentes après erreur ambiguë ou parvenues à leur échéance absolue).
    pub fn flush_pending_revocations(&self) -> usize {
        let Some(ref registry) = self.shared_registry else {
            return 0;
        };
        let now_unix = self.now_unix();
        // Recharge le journal disque (pour couvrir redémarrage et reprise) et purge les expirées.
        let (live_pending, expired_count) = {
            let mut pending = self
                .pending_revocations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ref path) = self.pending_revocations_file
                && let Ok(disk) = read_pending_journal(path)
            {
                for (sid, exp) in disk {
                    pending
                        .entry(sid)
                        .and_modify(|cur| *cur = (*cur).max(exp))
                        .or_insert(exp);
                }
            }
            let before = pending.len();
            pending.retain(|_, exp| *exp > now_unix);
            let expired = before.saturating_sub(pending.len());
            if expired > 0
                && let Some(ref path) = self.pending_revocations_file
            {
                let _ = write_pending_journal(path, &pending);
            }
            (pending.clone(), expired)
        };

        if live_pending.is_empty() {
            return expired_count;
        }

        let cap = self.shared_registry_cap();
        let res = registry.transact(&mut |state| {
            let mut dirty = prune_shared_state(state, now_unix, cap);
            for (sid, exp) in &live_pending {
                // Idempotence après erreur ambiguë : ne réécrit pas si déjà présente et complète.
                let already_present = state.revocations.get(sid).is_some_and(|cur| *cur >= *exp)
                    && !state.last_activity.contains_key(sid);
                if !already_present {
                    state
                        .revocations
                        .entry(sid.clone())
                        .and_modify(|cur| *cur = (*cur).max(*exp))
                        .or_insert(*exp);
                    state.last_activity.remove(sid);
                    dirty = true;
                }
            }
            dirty
        });

        if res.is_ok() {
            let settled = live_pending.len();
            self.retire_pending_revocations(&live_pending, now_unix);
            return settled + expired_count;
        }
        expired_count
    }

    fn publish_shared_revocation_durable(
        &self,
        session_id: &str,
        expires_at_unix: i64,
        now_unix: i64,
    ) -> RevocationPropagation {
        let Some(ref registry) = self.shared_registry else {
            return RevocationPropagation::LocalOnly;
        };
        let cap = self.shared_registry_cap();
        let pending_snapshot = self.snapshot_live_pending_revocations(now_unix);
        let sid_owned = session_id.to_owned();
        let publish_res = registry.transact(&mut |state| {
            let mut dirty = prune_shared_state(state, now_unix, cap);
            for (psid, pexp) in &pending_snapshot {
                let already_ok = state.revocations.get(psid).is_some_and(|cur| *cur >= *pexp)
                    && !state.last_activity.contains_key(psid);
                if !already_ok {
                    state
                        .revocations
                        .entry(psid.clone())
                        .and_modify(|cur| *cur = (*cur).max(*pexp))
                        .or_insert(*pexp);
                    state.last_activity.remove(psid);
                    dirty = true;
                }
            }
            let already_ok = state
                .revocations
                .get(&sid_owned)
                .is_some_and(|cur| *cur >= expires_at_unix)
                && !state.last_activity.contains_key(&sid_owned);
            if !already_ok {
                state
                    .revocations
                    .entry(sid_owned.clone())
                    .and_modify(|cur| *cur = (*cur).max(expires_at_unix))
                    .or_insert(expires_at_unix);
                state.last_activity.remove(&sid_owned);
                dirty = true;
            }
            dirty
        });

        if publish_res.is_ok() {
            if !pending_snapshot.is_empty() {
                self.retire_pending_revocations(&pending_snapshot, now_unix);
            }
            return RevocationPropagation::Confirmed;
        }

        // Persistance partagée échouée ou ambiguë : rendre durable l'obligation locale (`ASTRA-144`).
        let mut pending = self
            .pending_revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, exp| *exp > now_unix);
        pending
            .entry(session_id.to_owned())
            .and_modify(|cur| *cur = (*cur).max(expires_at_unix))
            .or_insert(expires_at_unix);
        let persisted = self
            .pending_revocations_file
            .as_deref()
            .is_some_and(|path| write_pending_journal(path, &pending).is_ok());
        drop(pending);
        if persisted {
            RevocationPropagation::PendingPropagation
        } else {
            RevocationPropagation::Failed
        }
    }

    fn snapshot_live_pending_revocations(&self, now_unix: i64) -> HashMap<String, i64> {
        let mut pending = self
            .pending_revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, exp| *exp > now_unix);
        pending.clone()
    }

    fn retire_pending_revocations(&self, settled: &HashMap<String, i64>, now_unix: i64) {
        let mut pending = self
            .pending_revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (sid, settled_exp) in settled {
            if pending.get(sid).is_some_and(|cur| *cur <= *settled_exp) {
                pending.remove(sid);
            }
        }
        pending.retain(|_, exp| *exp > now_unix);
        if let Some(ref path) = self.pending_revocations_file {
            let _ = write_pending_journal(path, &pending);
        }
    }

    fn cache_local_revocation(&self, session_id: &str, expires_at_unix: i64, now_unix: i64) {
        let mut revoked = self
            .revoked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        revoked.retain(|_, exp| *exp > now_unix);
        let cap = self.shared_registry_cap();
        if revoked.len() >= cap
            && let Some(oldest_sid) = revoked
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone())
        {
            revoked.remove(&oldest_sid);
        }
        revoked
            .entry(session_id.to_owned())
            .and_modify(|cur| *cur = (*cur).max(expires_at_unix))
            .or_insert(expires_at_unix);
    }

    fn record_local_signed_revocation(
        &self,
        session_id: &str,
        expires_at_unix: i64,
        now_unix: i64,
    ) {
        if self.signing_key.is_none() {
            return;
        }
        self.cache_local_revocation(session_id, expires_at_unix, now_unix);
    }

    fn is_locally_revoked(&self, session_id: &str, now_unix: i64) -> bool {
        let mut revoked = self
            .revoked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        revoked.retain(|_, exp| *exp > now_unix);
        revoked.contains_key(session_id)
    }

    /// Indique si `session_id` correspond encore à une session active et non expirée en cache local.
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

    /// Vérifie sans prolonger l'horloge d'inactivité si `session_id` est encore active localement
    /// ET non révoquée / non expirée dans le registre partagé HA (`AUD-P5-UNLEASH-005`).
    #[must_use]
    pub fn is_session_id_active_checked(&self, session_id: &str) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let now = Instant::now();
        let now_unix = self.now_unix();
        if self.is_locally_revoked(session_id, now_unix) {
            return false;
        }
        let local_match = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .values()
                .find(|entry| entry.session_id == session_id)
                .map(|entry| (self.is_expired(entry, now), entry.signed_expiry))
        };
        let Some((local_expired, signed_expiry)) = local_match else {
            return false;
        };
        if let Some(exp) = signed_expiry
            && exp <= now_unix
        {
            return false;
        }
        if let Some(ref registry) = self.shared_registry {
            let idle_secs = self.idle_timeout_secs();
            let mut revoked_or_expired = false;
            let mut active_in_shared = false;
            let res = registry.transact(&mut |state| {
                if state.revocations.contains_key(session_id) {
                    revoked_or_expired = true;
                    return false;
                }
                if let Some(rec) = state.last_activity.get(session_id) {
                    if rec.expires_at_unix <= now_unix
                        || now_unix.saturating_sub(rec.last_activity_unix) >= idle_secs
                    {
                        revoked_or_expired = true;
                    } else {
                        active_in_shared = true;
                    }
                }
                false
            });
            if res.is_err() || revoked_or_expired {
                return false;
            }
            if active_in_shared {
                return true;
            }
        }
        !local_expired
    }

    /// Collecte les entrées expirées en arbitrant l'inactivité contre le registre partagé lorsqu'il
    /// est actif (`ASTRA-143`), sans jamais révoquer globalement une session encore active sur un
    /// autre réplica. Retourne le nombre d'entrées retirées du cache local.
    pub fn purge_expired(&self) -> usize {
        self.purge_expired_at(Instant::now())
    }

    /// Variante testable de [`Self::purge_expired`] avec horloge monotone explicite `now`.
    pub fn purge_expired_at(&self, now: Instant) -> usize {
        if !self.is_shared_registry_mode() {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = guard.len();
            self.purge_expired_locked(&mut guard, now);
            return before.saturating_sub(guard.len());
        }

        let Some(ref registry) = self.shared_registry else {
            return 0;
        };
        let now_unix = self.now_unix();
        let idle_secs = self.idle_timeout_secs();

        let candidates: Vec<([u8; 32], String, i64)> = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .iter()
                .filter_map(|(k, entry)| {
                    let exp = entry.signed_expiry.unwrap_or(now_unix);
                    let looks_abs_expired = exp <= now_unix;
                    let looks_idle = now_unix.saturating_sub(entry.last_seen_unix) >= idle_secs
                        || now.saturating_duration_since(entry.last_seen) >= self.idle_timeout;
                    if looks_abs_expired || looks_idle {
                        Some((*k, entry.session_id.clone(), exp))
                    } else {
                        None
                    }
                })
                .collect()
        };

        let mut removed = 0_usize;
        for (key, sid, signed_expiry) in candidates {
            if self.evaluate_shared_idle_candidate(
                registry.as_ref(),
                key,
                &sid,
                signed_expiry,
                now,
                now_unix,
            ) {
                removed += 1;
            }
        }
        removed
    }

    fn evaluate_shared_idle_candidate(
        &self,
        registry: &dyn SharedSessionRegistryPort,
        key: [u8; 32],
        sid: &str,
        signed_expiry: i64,
        now: Instant,
        now_unix: i64,
    ) -> bool {
        if signed_expiry <= now_unix {
            return self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key)
                .is_some();
        }
        let idle_secs = self.idle_timeout_secs();
        let cap = self.shared_registry_cap();
        let mut decision = SharedIdleCheckDecision::IdleExpired;
        let tx_res = registry.transact(&mut |state| {
            let mut dirty = prune_shared_state(state, now_unix, cap);
            if state.revocations.contains_key(sid) {
                decision = SharedIdleCheckDecision::Revoked;
                return dirty;
            }
            if signed_expiry <= now_unix {
                if state.last_activity.remove(sid).is_some() {
                    dirty = true;
                }
                decision = SharedIdleCheckDecision::AbsoluteExpired;
                return dirty;
            }
            if let Some(rec) = state.last_activity.get(sid) {
                if rec.expires_at_unix <= now_unix {
                    state.last_activity.remove(sid);
                    decision = SharedIdleCheckDecision::AbsoluteExpired;
                    return true;
                }
                if now_unix.saturating_sub(rec.last_activity_unix) < idle_secs {
                    decision = SharedIdleCheckDecision::StillActive(rec.last_activity_unix);
                    return dirty;
                }
            }
            state
                .revocations
                .entry(sid.to_owned())
                .and_modify(|cur| *cur = (*cur).max(signed_expiry))
                .or_insert(signed_expiry);
            state.last_activity.remove(sid);
            decision = SharedIdleCheckDecision::IdleExpired;
            true
        });

        if let Ok(()) = tx_res {
            match decision {
                SharedIdleCheckDecision::StillActive(shared_last) => {
                    let mut guard = self
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(entry) = guard.get_mut(&key) {
                        entry.last_seen_unix = shared_last;
                        entry.last_seen = now;
                    }
                    false
                }
                SharedIdleCheckDecision::Revoked | SharedIdleCheckDecision::IdleExpired => {
                    self.cache_local_revocation(sid, signed_expiry, now_unix);
                    self.sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&key)
                        .is_some()
                }
                SharedIdleCheckDecision::AbsoluteExpired => self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&key)
                    .is_some(),
            }
        } else {
            // Registre indisponible (`ASTRA-143`) : ne JAMAIS publier d'expiration globale
            // non prouvée ; éviction purement locale afin que la prochaine requête échoue
            // fail-closed tant que la décision commune reste indisponible.
            self.sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key)
                .is_some()
        }
    }

    fn is_expired(&self, entry: &SessionEntry, now: Instant) -> bool {
        let now_unix = self.now_unix();
        now.saturating_duration_since(entry.created_at) >= entry.lifetime
            || entry.signed_expiry.is_some_and(|exp| exp <= now_unix)
            || now.saturating_duration_since(entry.last_seen) >= self.idle_timeout
    }

    fn expire_locally(&self, entry: &SessionEntry, now: Instant) -> bool {
        if !self.is_expired(entry, now) {
            return false;
        }
        // En mode local signé sans registre partagé, empêche le réimport d'une session inactive.
        let now_unix = self.now_unix();
        if !self.is_shared_registry_mode()
            && let Some(exp) = entry.signed_expiry
            && exp > now_unix
        {
            self.record_local_signed_revocation(&entry.session_id, exp, now_unix);
        }
        true
    }

    fn purge_expired_locked(&self, map: &mut HashMap<[u8; 32], SessionEntry>, now: Instant) {
        map.retain(|_, entry| !self.expire_locally(entry, now));
    }
}

fn prune_shared_state(
    state: &mut SharedSessionRegistryState,
    now_unix: i64,
    max_entries: usize,
) -> bool {
    let before_rev = state.revocations.len();
    let before_act = state.last_activity.len();
    state.revocations.retain(|_, exp| *exp > now_unix);
    state
        .last_activity
        .retain(|sid, rec| rec.expires_at_unix > now_unix && !state.revocations.contains_key(sid));
    let mut dirty =
        state.revocations.len() != before_rev || state.last_activity.len() != before_act;
    while state.revocations.len() > max_entries {
        let Some(oldest) = state
            .revocations
            .iter()
            .min_by_key(|(_, exp)| **exp)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        state.revocations.remove(&oldest);
        dirty = true;
    }
    while state.last_activity.len() > max_entries {
        let Some(oldest) = state
            .last_activity
            .iter()
            .min_by_key(|(_, rec)| rec.last_activity_unix)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        state.last_activity.remove(&oldest);
        dirty = true;
    }
    dirty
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

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FaultMode {
        Normal,
        FailBeforeCommit,
        FailAfterCommit,
        ReadUnavailable,
    }

    #[derive(Debug)]
    struct ControlledSharedRegistry {
        state: Mutex<SharedSessionRegistryState>,
        mode: Mutex<FaultMode>,
        commits: std::sync::atomic::AtomicUsize,
    }

    impl ControlledSharedRegistry {
        fn new() -> Self {
            Self {
                state: Mutex::new(SharedSessionRegistryState::default()),
                mode: Mutex::new(FaultMode::Normal),
                commits: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn set_mode(&self, mode: FaultMode) {
            *self.mode.lock().unwrap() = mode;
        }

        fn snapshot(&self) -> SharedSessionRegistryState {
            self.state.lock().unwrap().clone()
        }
    }

    impl SharedSessionRegistryPort for ControlledSharedRegistry {
        fn transact(
            &self,
            mutate: &mut dyn FnMut(&mut SharedSessionRegistryState) -> bool,
        ) -> Result<(), String> {
            let mode = *self.mode.lock().unwrap();
            match mode {
                FaultMode::ReadUnavailable => return Err(String::from("simulated read outage")),
                FaultMode::FailBeforeCommit => {
                    return Err(String::from("simulated pre-publish failure"));
                }
                FaultMode::Normal | FaultMode::FailAfterCommit => {}
            }
            let mut guard = self.state.lock().unwrap();
            let dirty = mutate(&mut guard);
            if dirty {
                self.commits
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            drop(guard);
            if mode == FaultMode::FailAfterCommit {
                return Err(String::from("simulated lost confirmation after publish"));
            }
            Ok(())
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "Scénario complet multi-réplicas ASTRA-143 (activité, sweep, panne, redémarrage, TTL absolue)"
    )]
    fn t_astra_143_shared_idle_activity_survives_peer_sweep_restart_expiry_and_outage() {
        use std::sync::atomic::{AtomicI64, Ordering};

        let key = Zeroizing::new(generate_random_token_256().unwrap().as_bytes().to_vec());
        let clock_val = Arc::new(AtomicI64::new(1_770_000_000));
        let clock: SharedUnixClock = {
            let c = Arc::clone(&clock_val);
            Arc::new(move || c.load(Ordering::SeqCst))
        };
        let registry = Arc::new(ControlledSharedRegistry::new());
        let reg_port: Arc<dyn SharedSessionRegistryPort> = registry.clone();

        // TTL absolue = 300 s, inactivité = 60 s.
        let store_a = SessionStore::with_shared_registry(
            Duration::from_secs(300),
            Duration::from_secs(60),
            16,
            Some(key.clone()),
            Some(Arc::clone(&reg_port)),
            None,
            Arc::clone(&clock),
        );
        let store_b = SessionStore::with_shared_registry(
            Duration::from_secs(300),
            Duration::from_secs(60),
            16,
            Some(key.clone()),
            Some(Arc::clone(&reg_port)),
            None,
            Arc::clone(&clock),
        );

        // 1) Création sur A à T0, lecture sur A et B à T0+10.
        let created = store_a
            .create_or_rotate(None, String::from("oidc:alice"), None)
            .expect("create session on A")
            .created;
        clock_val.store(1_770_000_010, Ordering::SeqCst);
        assert!(store_a.get_and_touch(&created.cookie_token).is_some());
        assert!(store_b.get_and_touch(&created.cookie_token).is_some());

        // 2) Activité continue sur B seul à T0+50 ; à T0+80, A a dépassé son idle local (70 >= 60),
        //    mais l'activité partagée (T0+50, âge 30 < 60) doit protéger la session lors du sweep de A.
        clock_val.store(1_770_000_050, Ordering::SeqCst);
        assert!(store_b.get_and_touch(&created.cookie_token).is_some());

        clock_val.store(1_770_000_080, Ordering::SeqCst);
        let purged = store_a.purge_expired();
        assert_eq!(
            purged, 0,
            "le sweep de A ne doit pas révoquer une session active sur B"
        );
        assert!(
            !registry
                .snapshot()
                .revocations
                .contains_key(&created.snapshot.session_id),
            "aucune révocation partagée ne doit être publiée tant que B est actif"
        );
        assert!(
            store_b.get_and_touch(&created.cookie_token).is_some(),
            "la session reste vivante sur B après sweep sur A"
        );

        // 3) Indisponibilité du registre partagé : refus fail-closed sans inventer d'activité
        //    ni publier d'expiration globale non prouvée.
        clock_val.store(1_770_000_110, Ordering::SeqCst);
        registry.set_mode(FaultMode::ReadUnavailable);
        assert!(
            store_b
                .get_and_touch_checked(&created.cookie_token)
                .is_err()
        );
        let _ = store_a.purge_expired();
        registry.set_mode(FaultMode::Normal);
        assert!(
            !registry
                .snapshot()
                .revocations
                .contains_key(&created.snapshot.session_id),
            "une panne de registre ne doit jamais publier d'expiration globale"
        );
        // Rétablissement du registre à T0+110 (dernier touch B = T0+80 -> 30 < 60) -> continuité !
        assert!(store_b.get_and_touch(&created.cookie_token).is_some());

        // 4) Redémarrage de A (nouveau magasin sur le même registre) : conserve l'état confirmé
        //    et ne prolonge JAMAIS l'échéance absolue initiale (T0 + 300).
        let store_a_restarted = SessionStore::with_shared_registry(
            Duration::from_secs(300),
            Duration::from_secs(60),
            16,
            Some(key.clone()),
            Some(Arc::clone(&reg_port)),
            None,
            Arc::clone(&clock),
        );
        // Maintenir une activité régulière (< 60 s) jusqu'à T0+295.
        for ts in [1_770_000_160, 1_770_000_210, 1_770_000_260, 1_770_000_295] {
            clock_val.store(ts, Ordering::SeqCst);
            assert!(
                store_a_restarted
                    .get_and_touch(&created.cookie_token)
                    .is_some()
            );
        }
        // À T0+300 (échéance absolue initiale) -> refus absolu malgré l'activité récente !
        clock_val.store(1_770_000_300, Ordering::SeqCst);
        assert!(
            store_a_restarted
                .get_and_touch(&created.cookie_token)
                .is_none()
        );
        assert!(store_b.get_and_touch(&created.cookie_token).is_none());

        // 5) Vrai délai d'inactivité tous réplicas confondus + révocation volontaire non rouvrable.
        clock_val.store(1_770_001_000, Ordering::SeqCst);
        let s_idle = store_a_restarted
            .create_or_rotate(None, String::from("oidc:bob"), None)
            .unwrap()
            .created;
        assert!(store_b.get_and_touch(&s_idle.cookie_token).is_some());
        clock_val.store(1_770_001_060, Ordering::SeqCst);
        assert_eq!(store_a_restarted.purge_expired(), 1);
        assert!(
            registry
                .snapshot()
                .revocations
                .contains_key(&s_idle.snapshot.session_id)
        );
        assert!(store_b.get_and_touch(&s_idle.cookie_token).is_none());

        let s_explicit = store_a_restarted
            .create_or_rotate(None, String::from("oidc:carol"), None)
            .unwrap()
            .created;
        assert!(store_b.get_and_touch(&s_explicit.cookie_token).is_some());
        let rev = store_a_restarted.revoke_with_propagation(&s_explicit.cookie_token);
        assert_eq!(rev.propagation, RevocationPropagation::Confirmed);
        assert!(store_b.get_and_touch(&s_explicit.cookie_token).is_none());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "Scénario complet multi-réplicas ASTRA-144 (succès, panne avant/après publication, redémarrage, échec durable)"
    )]
    fn t_astra_144_logout_separates_local_revocation_and_durable_propagation_recovery() {
        use std::sync::atomic::{AtomicI64, Ordering};

        let dir = tempfile::tempdir().expect("tempdir");
        let pending_file = dir.path().join("pending-revocations.json");
        let key = Zeroizing::new(generate_random_token_256().unwrap().as_bytes().to_vec());
        let clock_val = Arc::new(AtomicI64::new(1_770_010_000));
        let clock: SharedUnixClock = {
            let c = Arc::clone(&clock_val);
            Arc::new(move || c.load(Ordering::SeqCst))
        };
        let registry = Arc::new(ControlledSharedRegistry::new());
        let reg_port: Arc<dyn SharedSessionRegistryPort> = registry.clone();

        let make_store = |pending: Option<PathBuf>| {
            SessionStore::with_shared_registry(
                Duration::from_secs(600),
                Duration::from_secs(120),
                16,
                Some(key.clone()),
                Some(Arc::clone(&reg_port)),
                pending,
                Arc::clone(&clock),
            )
        };

        let store_a = make_store(Some(pending_file.clone()));
        let store_b = make_store(None);

        // Session indépendante qui ne doit jamais être affectée.
        let s_keep = store_a
            .create_or_rotate(None, String::from("oidc:keep"), None)
            .unwrap()
            .created;
        assert!(store_b.get_and_touch(&s_keep.cookie_token).is_some());

        // Cas 1 : Réussite nominale -> Confirmed et révocation immédiate sur B.
        let s_ok = store_a
            .create_or_rotate(None, String::from("oidc:ok"), None)
            .unwrap()
            .created;
        assert!(store_b.get_and_touch(&s_ok.cookie_token).is_some());
        let out_ok = store_a.revoke_with_propagation(&s_ok.cookie_token);
        assert!(out_ok.session.is_some());
        assert_eq!(out_ok.propagation, RevocationPropagation::Confirmed);
        assert!(store_a.get_and_touch(&s_ok.cookie_token).is_none());
        assert!(store_b.get_and_touch(&s_ok.cookie_token).is_none());

        // Cas 2 : Erreur AVANT publication -> retrait local immédiat + PendingPropagation durable
        //         sur disque -> redémarrage de A après retour du stockage -> convergence sur B.
        let s_pre_fail = store_a
            .create_or_rotate(None, String::from("oidc:pre-fail"), None)
            .unwrap()
            .created;
        assert!(store_b.get_and_touch(&s_pre_fail.cookie_token).is_some());

        registry.set_mode(FaultMode::FailBeforeCommit);
        let out_pre = store_a.revoke_with_propagation(&s_pre_fail.cookie_token);
        assert!(out_pre.session.is_some());
        assert_eq!(
            out_pre.propagation,
            RevocationPropagation::PendingPropagation
        );
        assert_eq!(store_a.pending_revocation_count(), 1);
        assert!(!store_a.contains_session_id(&s_pre_fail.snapshot.session_id));

        // Redémarrage de A alors que le stockage est rétabli : convergence automatique au boot
        // sans nouvelle requête de l'utilisateur déconnecté.
        registry.set_mode(FaultMode::Normal);
        let store_a_restarted = make_store(Some(pending_file.clone()));
        assert_eq!(store_a_restarted.pending_revocation_count(), 0);
        assert!(
            store_b.get_and_touch(&s_pre_fail.cookie_token).is_none(),
            "B doit rejeter la session une fois l'obligation rejouée après redémarrage"
        );
        assert!(
            store_b.get_and_touch(&s_keep.cookie_token).is_some(),
            "la session indépendante doit rester active"
        );

        // Cas 3 : Réponse perdue APRÈS publication (erreur ambiguë) -> PendingPropagation, puis
        //         reprise idempotente sans réécriture superflue une fois le stockage rétabli.
        let s_post_fail = store_a_restarted
            .create_or_rotate(None, String::from("oidc:post-fail"), None)
            .unwrap()
            .created;
        assert!(store_b.get_and_touch(&s_post_fail.cookie_token).is_some());

        registry.set_mode(FaultMode::FailAfterCommit);
        let out_post = store_a_restarted.revoke_with_propagation(&s_post_fail.cookie_token);
        assert!(out_post.session.is_some());
        assert_eq!(
            out_post.propagation,
            RevocationPropagation::PendingPropagation
        );
        assert_eq!(store_a_restarted.pending_revocation_count(), 1);
        let commits_after_ambiguous = registry.commits.load(Ordering::SeqCst);

        registry.set_mode(FaultMode::Normal);
        let settled = store_a_restarted.flush_pending_revocations();
        assert_eq!(settled, 1);
        assert_eq!(store_a_restarted.pending_revocation_count(), 0);
        assert_eq!(
            registry.commits.load(Ordering::SeqCst),
            commits_after_ambiguous,
            "la reprise après erreur ambiguë doit constater la présence existante sans réécrire"
        );
        assert!(store_b.get_and_touch(&s_post_fail.cookie_token).is_none());
        assert!(store_b.get_and_touch(&s_keep.cookie_token).is_some());

        // Cas 4 : Échec du registre ET absence/échec du journal durable -> Failed explicite.
        let s_no_durable = store_b
            .create_or_rotate(None, String::from("oidc:no-durable"), None)
            .unwrap()
            .created;
        registry.set_mode(FaultMode::FailBeforeCommit);
        let out_fail = store_b.revoke_with_propagation(&s_no_durable.cookie_token);
        assert!(out_fail.session.is_some());
        assert_eq!(out_fail.propagation, RevocationPropagation::Failed);
        registry.set_mode(FaultMode::Normal);
        assert!(store_b.get_and_touch(&s_keep.cookie_token).is_some());

        // Cas 5 : Magasin local sans registre partagé -> LocalOnly.
        let local_store = SessionStore::new(Duration::from_secs(60), Duration::from_secs(30));
        let s_local = local_store
            .create_or_rotate(None, String::from("password:local"), None)
            .unwrap()
            .created;
        let out_local = local_store.revoke_with_propagation(&s_local.cookie_token);
        assert!(out_local.session.is_some());
        assert_eq!(out_local.propagation, RevocationPropagation::LocalOnly);
    }

    #[test]
    fn aud_p5_unleash_005_is_session_id_active_checked_detects_expiry_and_peer_revocation() {
        let local_store = SessionStore::new(Duration::from_millis(20), Duration::from_secs(30));
        let created = local_store
            .create_or_rotate(None, String::from("password:sse-ttl"), None)
            .unwrap()
            .created;
        assert!(
            local_store.is_session_id_active_checked(&created.snapshot.session_id),
            "fresh session must be active for SSE sweep"
        );
        std::thread::sleep(Duration::from_millis(35));
        assert!(
            !local_store.is_session_id_active_checked(&created.snapshot.session_id),
            "AUD-P5-UNLEASH-005: expired session must report inactive so SSE sweep closes it"
        );
    }
}

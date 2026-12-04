// SPDX-License-Identifier: Apache-2.0
//! Pont hôte natif sécurisé pour `BeginSecretImport` (`REQ-SEC-003`, `INV-048`).
//!
//! La `WebView` ne manipule jamais aucun octet de secret : elle envoie uniquement une
//! [`NativeSecretImportSpec`] non secrète. L'hôte Rust natif capture la saisie dans un tampon
//! borné `Zeroizing<Vec<u8>>` (`<= 64 Kio`), persiste le secret dans le coffre injecté
//! ([`unleash_platform::KeyringPort`]) sous `secret_ref_id`, zéroïse immédiatement le tampon
//! mémoire et ne retourne à la `WebView` que les métadonnées [`NativeSecretImportOutcome`].
//!
//! ## Frontière OS (`EXT-OS` / `EXT-DIST`)
//! Côté trousseau, [`GuiAppState`] câble désormais par défaut
//! [`unleash_platform::keyring::OsNativeKeyring::detect_default`] (trousseau macOS Keychain ou
//! Linux Secret Service, avec repli *fail-closed* sur
//! [`unleash_platform::UnavailableOsKeyring`] lorsqu'aucun backend OS actif n'est disponible),
//! garantissant qu'aucun état `Completed` factice n'est jamais renvoyé sans persistance réelle.
//! Seul le lecteur par défaut [`PlatformSecretPromptReader<TtySecretPrompt>`] reste dépendant
//! d'un terminal interactif (`TTY`) : il retourne [`NativeSecretImportState::NoInteractiveChannel`]
//! hors TTY en l'absence d'un dialogue natif desktop GUI (`EXT-OS`), sans jamais retomber sur
//! une saisie dans la `WebView`.

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use unleash_domain::SecretRef;
use unleash_platform::{
    DEFAULT_MAX_SECRET_BYTES, KeyringError, KeyringPort, MAX_SECRET_PROMPT_BYTES,
    SecretPromptError, SecretPromptOutcome, SecretPromptPort, SecretPromptRequest, TtySecretPrompt,
};
use zeroize::{Zeroize, Zeroizing};

use crate::errors::GuiError;
use crate::state::GuiAppState;

/// Plafond strict de capture native d'un secret en mémoire protégée (64 Kio).
pub const MAX_NATIVE_SECRET_BYTES: usize = MAX_SECRET_PROMPT_BYTES;

/// Longueur maximale en octets des identifiants `import_session_id` et `secret_ref_id`.
pub const MAX_SECRET_IDENTIFIER_BYTES: usize = 128;

/// Longueur maximale en octets du libellé d'invite `prompt_label`.
pub const MAX_SECRET_PROMPT_LABEL_BYTES: usize = 256;

/// Longueur maximale en octets de l'intention métier `purpose`.
pub const MAX_SECRET_PURPOSE_BYTES: usize = 512;

/// Spécification non secrète transmise par la `WebView` pour lancer la capture native d'un secret.
///
/// Rejette tout champ inconnu (`#[serde(deny_unknown_fields)]`) afin qu'aucune tentative de
/// transmission d'octets secrets depuis la `WebView` ne soit jamais acceptée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NativeSecretImportSpec {
    /// Identifiant de session retourné par `BeginSecretImport` (`1..=128` octets).
    pub import_session_id: String,
    /// Identifiant logique non secret de la référence de secret ciblée (`1..=128` octets).
    pub secret_ref_id: String,
    /// Libellé non secret présenté à l'utilisateur dans l'invite native (`1..=256` octets).
    pub prompt_label: String,
    /// Intention métier non secrète (ex. `BeginSecretImport:openai`, `1..=512` octets).
    pub purpose: String,
    /// Plafond optionnel en octets (`1..=65536`, défaut : `DEFAULT_MAX_SECRET_BYTES`).
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_bytes: Option<usize>,
}

impl NativeSecretImportSpec {
    /// Retourne le plafond effectif en octets pour cette demande.
    #[must_use]
    pub fn effective_max_bytes(&self) -> usize {
        self.max_bytes.unwrap_or(DEFAULT_MAX_SECRET_BYTES)
    }

    /// Valide les métadonnées non secrètes et les bornes avant toute interaction native.
    ///
    /// # Errors
    /// Retourne [`GuiError::InvalidInput`] si un champ est vide, dépasse son plafond, contient
    /// des caractères de contrôle, une traversée de chemin (`..`) ou un secret brut.
    pub fn validate(&self) -> Result<(SecretPromptRequest, SecretRef), GuiError> {
        validate_bounded_text(
            &self.import_session_id,
            "import_session_id",
            MAX_SECRET_IDENTIFIER_BYTES,
            true,
        )?;
        validate_safe_secret_identifier(&self.import_session_id, "import_session_id")?;
        validate_bounded_text(
            &self.secret_ref_id,
            "secret_ref_id",
            MAX_SECRET_IDENTIFIER_BYTES,
            true,
        )?;
        validate_safe_secret_identifier(&self.secret_ref_id, "secret_ref_id")?;
        validate_bounded_text(
            &self.prompt_label,
            "prompt_label",
            MAX_SECRET_PROMPT_LABEL_BYTES,
            false,
        )?;
        reject_embedded_raw_secret(&self.prompt_label, "prompt_label")?;
        validate_bounded_text(&self.purpose, "purpose", MAX_SECRET_PURPOSE_BYTES, false)?;
        reject_embedded_raw_secret(&self.purpose, "purpose")?;

        let secret_ref =
            SecretRef::new(self.secret_ref_id.clone()).map_err(|err| GuiError::InvalidInput {
                detail: format!("secret_ref_id invalide : {err}"),
            })?;

        let max_bytes = self.effective_max_bytes();
        if max_bytes == 0 || max_bytes > MAX_NATIVE_SECRET_BYTES {
            return Err(GuiError::InvalidInput {
                detail: format!("max_bytes doit être compris entre 1 et {MAX_NATIVE_SECRET_BYTES}"),
            });
        }
        let prompt_req = SecretPromptRequest::new(self.prompt_label.clone(), self.purpose.clone())
            .with_max_bytes(max_bytes)
            .with_allow_empty(false);
        prompt_req
            .validate()
            .map_err(|err| GuiError::InvalidInput {
                detail: err.to_string(),
            })?;
        Ok((prompt_req, secret_ref))
    }
}

fn validate_bounded_text(
    value: &str,
    field: &str,
    max_len: usize,
    forbid_edge_whitespace: bool,
) -> Result<(), GuiError> {
    if value.trim().is_empty()
        || (forbid_edge_whitespace && value.trim() != value)
        || value.len() > max_len
        || value.chars().any(char::is_control)
    {
        return Err(GuiError::InvalidInput {
            detail: format!(
                "{field} invalide (requis non vide, sans contrôle, <= {max_len} octets)"
            ),
        });
    }
    Ok(())
}

pub(crate) fn validate_safe_secret_identifier(value: &str, field: &str) -> Result<(), GuiError> {
    if value.chars().any(char::is_whitespace)
        || value.contains("..")
        || value.contains(['"', '\'', '\\'])
    {
        return Err(GuiError::InvalidInput {
            detail: format!(
                "{field} invalide (espaces, guillemets, backslash et séquences '..' interdits)"
            ),
        });
    }
    reject_embedded_raw_secret(value, field)
}

fn reject_embedded_raw_secret(value: &str, field: &str) -> Result<(), GuiError> {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let has_known_prefix = trimmed.starts_with("sk-")
        || trimmed.starts_with("sk_live_")
        || trimmed.starts_with("sk_test_")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("github_pat_")
        || trimmed.starts_with("xoxb-")
        || trimmed.starts_with("xoxp-")
        || trimmed.starts_with("AIza")
        || trimmed.starts_with("AKIA")
        || trimmed.starts_with("ASIA")
        || trimmed.starts_with("eyJ")
        || lower.starts_with("bearer ")
        || lower.starts_with("basic ");
    let has_url_creds = trimmed.contains("://")
        && trimmed
            .split("://")
            .nth(1)
            .and_then(|after| after.split('/').next())
            .is_some_and(|auth| auth.contains('@'));
    let has_kv_secret = [
        "token=",
        "password=",
        "passwd=",
        "secret=",
        "api_key=",
        "apikey=",
        "authorization:",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if has_known_prefix
        || has_url_creds
        || has_kv_secret
        || trimmed.to_ascii_uppercase().contains("-----BEGIN ")
    {
        return Err(GuiError::InvalidInput {
            detail: format!("{field} refusé : motif de secret brut détecté"),
        });
    }
    Ok(())
}

const MAX_TRACKED_IMPORT_SESSIONS: usize = 256;
const MAX_COMPLETED_IMPORT_TOMBSTONES: usize = 16_384;

/// Durée de vie maximale d'une session `BeginSecretImport` en attente côté hôte (10 min = `600_000` ms, `PRIV-002`).
pub const SECRET_IMPORT_SESSION_TTL_MS: u64 = 600_000;

#[derive(Debug, Default, Clone)]
struct BoundImportSession {
    bound_secret_ref_id: Option<String>,
    expected_purpose: Option<String>,
    expires_at_ms: u64,
    in_flight: bool,
}

/// Registre borné côté hôte liant `import_session_id` à son `secret_ref_id` et son `purpose`,
/// refusant toute session inconnue/expirée et empêchant tout rejeu d'une session déjà complétée (`REQ-SEC-003`, `PRIV-002`).
#[derive(Debug, Default)]
pub(crate) struct SecretImportSessionRegistry {
    sessions: BTreeMap<String, BoundImportSession>,
    completed_sessions: BTreeSet<String>,
}

impl SecretImportSessionRegistry {
    fn purge_expired_at(&mut self, now_ms: u64) {
        self.sessions
            .retain(|_, entry| entry.in_flight || now_ms < entry.expires_at_ms);
    }

    fn register_session_internal_at(
        &mut self,
        import_session_id: &str,
        secret_ref_id: &str,
        expected_purpose: Option<&str>,
        now_ms: u64,
    ) -> Result<(), GuiError> {
        validate_bounded_text(
            import_session_id,
            "import_session_id",
            MAX_SECRET_IDENTIFIER_BYTES,
            true,
        )?;
        validate_safe_secret_identifier(import_session_id, "import_session_id")?;
        validate_bounded_text(
            secret_ref_id,
            "secret_ref_id",
            MAX_SECRET_IDENTIFIER_BYTES,
            true,
        )?;
        validate_safe_secret_identifier(secret_ref_id, "secret_ref_id")?;
        if let Some(purpose) = expected_purpose {
            validate_bounded_text(purpose, "purpose", MAX_SECRET_PURPOSE_BYTES, false)?;
            reject_embedded_raw_secret(purpose, "purpose")?;
        }

        if self.completed_sessions.contains(import_session_id) {
            return Err(GuiError::InvalidInput {
                detail: String::from("Session d'import secrète déjà terminée : rejeu refusé"),
            });
        }

        self.purge_expired_at(now_ms);

        if !self.sessions.contains_key(import_session_id)
            && (self.sessions.len() >= MAX_TRACKED_IMPORT_SESSIONS
                || self.completed_sessions.len() >= MAX_COMPLETED_IMPORT_TOMBSTONES)
        {
            return Err(GuiError::InvalidInput {
                detail: String::from("Capacité maximale de sessions d'import secrètes atteinte"),
            });
        }

        let entry = self
            .sessions
            .entry(import_session_id.to_owned())
            .or_default();
        if let Some(existing) = &entry.bound_secret_ref_id
            && existing != secret_ref_id
        {
            return Err(GuiError::InvalidInput {
                detail: String::from("import_session_id déjà lié à un autre secret_ref_id"),
            });
        }
        if let Some(purpose) = expected_purpose {
            if let Some(existing) = &entry.expected_purpose
                && existing != purpose
            {
                return Err(GuiError::InvalidInput {
                    detail: String::from("purpose discordant pour import_session_id"),
                });
            }
            entry.expected_purpose = Some(purpose.to_owned());
        }
        entry.bound_secret_ref_id = Some(secret_ref_id.to_owned());
        entry.expires_at_ms = now_ms.saturating_add(SECRET_IMPORT_SESSION_TTL_MS);
        Ok(())
    }

    pub(crate) fn register_binding(
        &mut self,
        import_session_id: &str,
        secret_ref_id: &str,
    ) -> Result<(), GuiError> {
        self.register_session_internal_at(
            import_session_id,
            secret_ref_id,
            None,
            crate::state::current_unix_ms_nonneg(),
        )
    }

    pub(crate) fn register_begin_session(
        &mut self,
        import_session_id: &str,
        secret_ref_id: &str,
        expected_purpose: &str,
    ) -> Result<(), GuiError> {
        self.register_begin_session_at(
            import_session_id,
            secret_ref_id,
            expected_purpose,
            crate::state::current_unix_ms_nonneg(),
        )
    }

    pub(crate) fn register_begin_session_at(
        &mut self,
        import_session_id: &str,
        secret_ref_id: &str,
        expected_purpose: &str,
        now_ms: u64,
    ) -> Result<(), GuiError> {
        self.register_session_internal_at(
            import_session_id,
            secret_ref_id,
            Some(expected_purpose),
            now_ms,
        )
    }

    fn preflight_and_claim(&mut self, spec: &NativeSecretImportSpec) -> Result<(), GuiError> {
        self.preflight_and_claim_at(spec, crate::state::current_unix_ms_nonneg())
    }

    fn preflight_and_claim_at(
        &mut self,
        spec: &NativeSecretImportSpec,
        now_ms: u64,
    ) -> Result<(), GuiError> {
        let _ = spec.validate()?;
        if self.completed_sessions.contains(&spec.import_session_id) {
            return Err(GuiError::InvalidInput {
                detail: String::from("import_session_id déjà consommé : rejeu refusé"),
            });
        }
        self.purge_expired_at(now_ms);
        let Some(entry) = self.sessions.get_mut(&spec.import_session_id) else {
            return Err(GuiError::InvalidInput {
                detail: String::from(
                    "import_session_id inconnu, expiré ou non enregistré par BeginSecretImport",
                ),
            });
        };
        if entry.in_flight {
            return Err(GuiError::InvalidInput {
                detail: String::from("Capture déjà en cours pour cet import_session_id"),
            });
        }
        let Some(expected_ref) = &entry.bound_secret_ref_id else {
            return Err(GuiError::InvalidInput {
                detail: String::from(
                    "import_session_id dépourvu de secret_ref_id lié par BeginSecretImport",
                ),
            });
        };
        if expected_ref != &spec.secret_ref_id {
            return Err(GuiError::InvalidInput {
                detail: String::from(
                    "secret_ref_id divergent de la liaison BeginSecretImport de la session",
                ),
            });
        }
        if let Some(expected_purpose) = &entry.expected_purpose
            && expected_purpose != &spec.purpose
        {
            return Err(GuiError::InvalidInput {
                detail: String::from(
                    "purpose divergent de la session BeginSecretImport enregistrée",
                ),
            });
        }
        entry.in_flight = true;
        Ok(())
    }

    fn release_claim(&mut self, import_session_id: &str, state: Option<NativeSecretImportState>) {
        if state == Some(NativeSecretImportState::Completed) {
            self.sessions.remove(import_session_id);
            self.completed_sessions.insert(import_session_id.to_owned());
        } else if let Some(entry) = self.sessions.get_mut(import_session_id) {
            entry.in_flight = false;
        }
    }
}

struct ClaimGuard {
    registry: Arc<Mutex<SecretImportSessionRegistry>>,
    session_id: String,
    final_state: Option<NativeSecretImportState>,
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.registry.lock() {
            guard.release_claim(&self.session_id, self.final_state);
        }
    }
}

/// État final non secret retourné à la `WebView` après exécution du pont natif.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NativeSecretImportState {
    /// Secret capturé dans un tampon protégé côté hôte natif et persisté dans le coffre.
    Completed,
    /// Saisie annulée explicitement par l'utilisateur.
    Cancelled,
    /// Aucun canal natif interactif disponible (aucun repli en clair ni vers la `WebView`).
    NoInteractiveChannel,
    /// Entrée vide rejetée.
    EmptyRejected,
    /// Entrée au-delà du plafond autorisé (`<= 64 Kio`), zéroïsée et rejetée.
    TooLong,
}

/// Issue non secrète retournée à la `WebView` (`REQ-SEC-003`).
///
/// Ne porte jamais d'octets secrets, ni en JSON, ni en `Debug`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NativeSecretImportOutcome {
    /// Identifiant de session d'import `BeginSecretImport`.
    pub import_session_id: String,
    /// Identifiant logique de la référence de secret ciblée.
    pub secret_ref_id: String,
    /// État final de la capture native.
    pub state: NativeSecretImportState,
    /// Nombre d'octets acceptés et persistés côté hôte (`0` hors état `completed`).
    #[ts(type = "number")]
    pub byte_length_accepted: usize,
}

/// Résultat interne d'une lecture native côté hôte Rust (jamais sérialisé vers la `WebView`).
pub enum NativeSecretReadResult {
    /// Secret capturé en mémoire protégée [`Zeroizing<Vec<u8>>`].
    Captured(Zeroizing<Vec<u8>>),
    /// Saisie annulée par l'utilisateur.
    Cancelled,
    /// Aucun canal natif interactif disponible.
    NoInteractiveChannel,
    /// Saisie vide rejetée.
    EmptyRejected,
    /// Saisie dépassant la borne maximale d'octets.
    TooLong,
}

impl fmt::Debug for NativeSecretReadResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Captured(_) => f.write_str("NativeSecretReadResult::Captured([REDACTED])"),
            Self::Cancelled => f.write_str("NativeSecretReadResult::Cancelled"),
            Self::NoInteractiveChannel => {
                f.write_str("NativeSecretReadResult::NoInteractiveChannel")
            }
            Self::EmptyRejected => f.write_str("NativeSecretReadResult::EmptyRejected"),
            Self::TooLong => f.write_str("NativeSecretReadResult::TooLong"),
        }
    }
}

/// Port testable de lecture native d'un secret côté hôte Rust (hors `WebView`).
pub trait NativeSecretReader: Send + Sync {
    /// Lit le secret demandé de manière native dans un tampon protégé `Zeroizing<Vec<u8>>`.
    ///
    /// # Errors
    /// Retourne [`GuiError`] sans jamais inclure d'octet secret dans le message d'erreur.
    fn read_native_secret(
        &self,
        spec: &NativeSecretImportSpec,
    ) -> Result<NativeSecretReadResult, GuiError>;
}

/// Implémentation par défaut de [`NativeSecretReader`] adossée à [`unleash_platform::SecretPromptPort`]
/// (par défaut [`TtySecretPrompt`]), sérialisant les invites concurrentes via un verrou interne.
///
/// Sans `TTY` interactif, [`TtySecretPrompt`] retourne [`NativeSecretReadResult::NoInteractiveChannel`]
/// sans jamais effectuer de repli en clair ni vers la `WebView` (`EXT-OS`, `REQ-SEC-003`).
pub struct PlatformSecretPromptReader<P = TtySecretPrompt> {
    prompt: P,
    prompt_lock: Mutex<()>,
}

impl Default for PlatformSecretPromptReader<TtySecretPrompt> {
    fn default() -> Self {
        Self::new(TtySecretPrompt::new())
    }
}

impl<P> PlatformSecretPromptReader<P> {
    /// Crée un lecteur natif adossé au port [`SecretPromptPort`] fourni.
    #[must_use]
    pub const fn new(prompt: P) -> Self {
        Self {
            prompt,
            prompt_lock: Mutex::new(()),
        }
    }
}

impl<P> fmt::Debug for PlatformSecretPromptReader<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformSecretPromptReader")
            .field("prompt", &"[REDACTED_PORT]")
            .finish_non_exhaustive()
    }
}

impl<P: SecretPromptPort> NativeSecretReader for PlatformSecretPromptReader<P> {
    fn read_native_secret(
        &self,
        spec: &NativeSecretImportSpec,
    ) -> Result<NativeSecretReadResult, GuiError> {
        let (prompt_req, _) = spec.validate()?;
        let _guard = self
            .prompt_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outcome = self
            .prompt
            .prompt_masked_secret(&prompt_req)
            .map_err(|err| match err {
                SecretPromptError::InvalidRequest { reason } => {
                    GuiError::InvalidInput { detail: reason }
                }
                SecretPromptError::Io { reason } => GuiError::SecretImport { detail: reason },
                other => GuiError::SecretImport {
                    detail: other.to_string(),
                },
            })?;

        match outcome {
            SecretPromptOutcome::Submitted(mut redacted) => {
                let bytes = Zeroizing::new(redacted.expose_for_vault().as_bytes().to_vec());
                redacted.zeroize();
                Ok(NativeSecretReadResult::Captured(bytes))
            }
            SecretPromptOutcome::Cancelled => Ok(NativeSecretReadResult::Cancelled),
            SecretPromptOutcome::NoInteractiveTty => {
                Ok(NativeSecretReadResult::NoInteractiveChannel)
            }
            SecretPromptOutcome::EmptyRejected => Ok(NativeSecretReadResult::EmptyRejected),
            SecretPromptOutcome::TooLong { .. } => Ok(NativeSecretReadResult::TooLong),
            _ => Err(GuiError::SecretImport {
                detail: String::from("Issue inconnue du prompt natif de secret"),
            }),
        }
    }
}

fn map_keyring_error(err: &KeyringError) -> GuiError {
    match err {
        KeyringError::InvalidReference(detail) => GuiError::InvalidInput {
            detail: detail.clone(),
        },
        other => GuiError::SecretImport {
            detail: other.to_string(),
        },
    }
}

/// Exécute côté hôte Rust la lecture native bornée (`<= 64 Kio`), applique le consommateur
/// `on_secret` (par ex. dépôt dans le coffre OS) sur le tampon `Zeroizing<Vec<u8>>`, zéroïse
/// immédiatement le tampon et ne retourne que [`NativeSecretImportOutcome`].
///
/// # Errors
/// Retourne [`GuiError`] si `spec` est invalide, si le canal natif échoue ou si `on_secret` échoue.
/// Aucune erreur retournée ne contient jamais d'octet secret.
pub fn complete_native_secret_import_with_sink<R, F>(
    spec: &NativeSecretImportSpec,
    reader: &R,
    on_secret: F,
) -> Result<NativeSecretImportOutcome, GuiError>
where
    R: NativeSecretReader + ?Sized,
    F: FnOnce(&NativeSecretImportSpec, &Zeroizing<Vec<u8>>) -> Result<(), GuiError>,
{
    let _ = spec.validate()?;
    let max_bytes = spec.effective_max_bytes().min(MAX_NATIVE_SECRET_BYTES);

    let read_result = reader.read_native_secret(spec)?;
    let (state, byte_length_accepted) = match read_result {
        NativeSecretReadResult::Captured(buf) => {
            if buf.is_empty() {
                drop(buf);
                (NativeSecretImportState::EmptyRejected, 0)
            } else if buf.len() > max_bytes {
                drop(buf);
                (NativeSecretImportState::TooLong, 0)
            } else {
                let accepted_len = buf.len();
                let sink_res = on_secret(spec, &buf);
                drop(buf);
                sink_res?;
                (NativeSecretImportState::Completed, accepted_len)
            }
        }
        NativeSecretReadResult::Cancelled => (NativeSecretImportState::Cancelled, 0),
        NativeSecretReadResult::NoInteractiveChannel => {
            (NativeSecretImportState::NoInteractiveChannel, 0)
        }
        NativeSecretReadResult::EmptyRejected => (NativeSecretImportState::EmptyRejected, 0),
        NativeSecretReadResult::TooLong => (NativeSecretImportState::TooLong, 0),
    };

    tracing::info!(
        import_session_id = %spec.import_session_id,
        secret_ref_id = %spec.secret_ref_id,
        state = ?state,
        byte_length_accepted,
        "Capture native BeginSecretImport terminée (zéro octet secret journalisé)"
    );

    Ok(NativeSecretImportOutcome {
        import_session_id: spec.import_session_id.clone(),
        secret_ref_id: spec.secret_ref_id.clone(),
        state,
        byte_length_accepted,
    })
}

/// Exécute côté hôte Rust la lecture native bornée (`<= 64 Kio`), persiste réellement le secret
/// dans `keyring` sous `spec.secret_ref_id`, puis zéroïse le tampon mémoire avant de retourner
/// [`NativeSecretImportOutcome`].
///
/// Ne retourne [`NativeSecretImportState::Completed`] que si [`KeyringPort::store`] réussit.
///
/// # Errors
/// Retourne [`GuiError::InvalidInput`] si `spec` est invalide ou [`GuiError::SecretImport`] si
/// le secret n'est pas UTF-8 valide ou si le coffre échoue (zéro octet secret dans l'erreur).
pub fn complete_native_secret_import<R, K>(
    spec: &NativeSecretImportSpec,
    reader: &R,
    keyring: &K,
) -> Result<NativeSecretImportOutcome, GuiError>
where
    R: NativeSecretReader + ?Sized,
    K: KeyringPort + ?Sized,
{
    let (_, secret_ref) = spec.validate()?;
    complete_native_secret_import_with_sink(spec, reader, |_spec, buf| {
        let secret_str =
            std::str::from_utf8(buf.as_slice()).map_err(|_| GuiError::SecretImport {
                detail: String::from("Le secret capturé n'est pas une chaîne UTF-8 valide"),
            })?;
        let mut owned = Zeroizing::new(String::with_capacity(secret_str.len()));
        owned.push_str(secret_str);
        let secret = SecretString::from(std::mem::take(&mut *owned));
        keyring
            .store(&secret_ref, secret)
            .map_err(|err| map_keyring_error(&err))
    })
}

/// Commande Tauri `gui_complete_native_secret_import` (`REQ-SEC-003`).
///
/// Sérialise les invites natives concurrentes, exécute la lecture bloquante et la persistance
/// dans le [`KeyringPort`] de [`GuiAppState`] via `tokio::task::spawn_blocking`, puis ne renvoie
/// jamais aucun octet secret à la `WebView`.
///
/// # Errors
/// Retourne [`GuiError`] (sans octet secret) si la spécification, la capture native ou la
/// persistance dans le coffre échoue.
#[tauri::command]
pub async fn gui_complete_native_secret_import(
    state: tauri::State<'_, GuiAppState>,
    input: NativeSecretImportSpec,
) -> Result<NativeSecretImportOutcome, GuiError> {
    let _ = input.validate()?;
    let registry = state.secret_import_sessions();
    {
        let mut reg_guard = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg_guard.preflight_and_claim(&input)?;
    }
    let mut claim_guard = ClaimGuard {
        registry,
        session_id: input.import_session_id.clone(),
        final_state: None,
    };
    let reader = state.secret_reader();
    let keyring = state.secret_keyring();
    let prompt_lock = state.secret_prompt_lock();
    let outcome = tokio::task::spawn_blocking(move || {
        let _guard = prompt_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        complete_native_secret_import(&input, reader.as_ref(), keyring.as_ref())
    })
    .await
    .map_err(|err| GuiError::SecretImport {
        detail: format!("tâche native de capture interrompue : {err}"),
    })??;
    claim_guard.final_state = Some(outcome.state);
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t_priv_002_session_ttl_expiry_and_capacity_reclamation() {
        assert_eq!(SECRET_IMPORT_SESSION_TTL_MS, 600_000);
        let mut reg = SecretImportSessionRegistry::default();
        let t0: u64 = 1_000_000;

        for idx in 0..MAX_TRACKED_IMPORT_SESSIONS {
            reg.register_begin_session_at(
                &format!("sis-ttl-{idx:03}"),
                &format!("sec-ttl-{idx:03}"),
                "api_key",
                t0,
            )
            .expect("capacité initiale disponible");
        }

        // Juste avant l'échéance, la saturation refuse toute nouvelle session.
        assert!(
            reg.register_begin_session_at(
                "sis-before-ttl",
                "sec-before-ttl",
                "api_key",
                t0 + SECRET_IMPORT_SESSION_TTL_MS - 1,
            )
            .is_err()
        );

        // Réclamation d'une session active en vol : non purgée à l'échéance.
        let in_flight_spec = NativeSecretImportSpec {
            import_session_id: String::from("sis-ttl-000"),
            secret_ref_id: String::from("sec-ttl-000"),
            prompt_label: String::from("Clé"),
            purpose: String::from("api_key"),
            max_bytes: None,
        };
        reg.preflight_and_claim_at(&in_flight_spec, t0 + SECRET_IMPORT_SESSION_TTL_MS - 1)
            .expect("session active avant TTL");

        // Une session déjà terminée (tombstone) reste bloquée même après expiration du TTL.
        reg.release_claim("sis-ttl-000", Some(NativeSecretImportState::Completed));
        let completed_replay =
            reg.preflight_and_claim_at(&in_flight_spec, t0 + SECRET_IMPORT_SESSION_TTL_MS + 10_000);
        assert!(completed_replay.is_err());

        // À T + 600_000 ms, une session non complétée et non en vol est expirée et purgée.
        let expired_spec = NativeSecretImportSpec {
            import_session_id: String::from("sis-ttl-001"),
            secret_ref_id: String::from("sec-ttl-001"),
            prompt_label: String::from("Clé"),
            purpose: String::from("api_key"),
            max_bytes: None,
        };
        assert!(
            reg.preflight_and_claim_at(&expired_spec, t0 + SECRET_IMPORT_SESSION_TTL_MS)
                .is_err(),
            "une session expirée (TTL SQLite 600 000 ms) ne doit plus être acceptée"
        );

        // Les créneaux expirés ayant été purgés, une nouvelle session peut être enregistrée.
        reg.register_begin_session_at(
            "sis-after-ttl",
            "sec-after-ttl",
            "api_key",
            t0 + SECRET_IMPORT_SESSION_TTL_MS,
        )
        .expect("les sessions expirées doivent libérer la capacité du cache");
    }
}

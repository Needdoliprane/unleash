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
//! Le lecteur par défaut [`PlatformSecretPromptReader<TtySecretPrompt>`] retourne
//! [`NativeSecretImportState::NoInteractiveChannel`] en l'absence de terminal interactif (`TTY`) ;
//! l'intégration d'un dialogue natif desktop GUI relève de `EXT-OS`, sans jamais retomber sur
//! une saisie dans la `WebView`. De même, le coffre par défaut [`unleash_platform::UnavailableOsKeyring`]
//! échoue *fail-closed* tant qu'aucun backend trousseau OS signé (`EXT-DIST`) n'est configuré,
//! garantissant qu'aucun état `Completed` factice n'est jamais renvoyé sans persistance réelle.

use core::fmt;
use std::sync::Mutex;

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
    /// des caractères de contrôle ou si `max_bytes` sort de `1..=65536`.
    pub fn validate(&self) -> Result<(SecretPromptRequest, SecretRef), GuiError> {
        validate_bounded_text(
            &self.import_session_id,
            "import_session_id",
            MAX_SECRET_IDENTIFIER_BYTES,
            true,
        )?;
        validate_bounded_text(
            &self.secret_ref_id,
            "secret_ref_id",
            MAX_SECRET_IDENTIFIER_BYTES,
            true,
        )?;
        validate_bounded_text(
            &self.prompt_label,
            "prompt_label",
            MAX_SECRET_PROMPT_LABEL_BYTES,
            false,
        )?;
        validate_bounded_text(&self.purpose, "purpose", MAX_SECRET_PURPOSE_BYTES, false)?;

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
    let reader = state.secret_reader();
    let keyring = state.secret_keyring();
    let prompt_lock = state.secret_prompt_lock();
    tokio::task::spawn_blocking(move || {
        let _guard = prompt_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        complete_native_secret_import(&input, reader.as_ref(), keyring.as_ref())
    })
    .await
    .map_err(|err| GuiError::SecretImport {
        detail: format!("tâche native de capture interrompue : {err}"),
    })?
}

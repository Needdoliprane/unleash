// SPDX-License-Identifier: Apache-2.0
//! Pont hôte natif sécurisé pour `BeginSecretImport` (`REQ-SEC-003`).
//!
//! La `WebView` ne manipule jamais aucun octet de secret : elle envoie uniquement une
//! [`NativeSecretImportSpec`] non secrète. L'hôte Rust natif capture la saisie dans un tampon
//! borné `Zeroizing<Vec<u8>>` (`<= 64 Kio`), zéroïse immédiatement le tampon après dépôt/contrôle,
//! et ne retourne à la `WebView` que les métadonnées [`NativeSecretImportOutcome`].

use core::fmt;

use serde::{Deserialize, Serialize};
use unleash_platform::{
    DEFAULT_MAX_SECRET_BYTES, MAX_SECRET_PROMPT_BYTES, SecretPromptError, SecretPromptOutcome,
    SecretPromptPort, SecretPromptRequest, TtySecretPrompt,
};
use zeroize::{Zeroize, Zeroizing};

use crate::errors::GuiError;
use crate::state::GuiAppState;

/// Plafond strict de capture native d'un secret en mémoire protégée (64 Kio).
pub const MAX_NATIVE_SECRET_BYTES: usize = MAX_SECRET_PROMPT_BYTES;

const MAX_IDENTIFIER_BYTES: usize = 128;

/// Spécification non secrète transmise par la `WebView` pour lancer la capture native d'un secret.
///
/// Rejette tout champ inconnu (`#[serde(deny_unknown_fields)]`) afin qu'aucune tentative de
/// transmission d'octets secrets depuis la `WebView` ne soit jamais acceptée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeSecretImportSpec {
    /// Identifiant de session retourné par `BeginSecretImport`.
    pub import_session_id: String,
    /// Identifiant logique non secret de la référence de secret ciblée.
    pub secret_ref_id: String,
    /// Libellé non secret présenté à l'utilisateur dans l'invite native.
    pub prompt_label: String,
    /// Intention métier non secrète (ex. `BeginSecretImport:openai`).
    pub purpose: String,
    /// Plafond optionnel en octets (`1..=65536`, défaut : `DEFAULT_MAX_SECRET_BYTES`).
    #[serde(default)]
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
    /// Retourne [`GuiError::InvalidInput`] si un identifiant est vide/malformé, contient des
    /// caractères de contrôle ou si `max_bytes` sort de `1..=65536`.
    pub fn validate(&self) -> Result<SecretPromptRequest, GuiError> {
        validate_identifier(&self.import_session_id, "import_session_id")?;
        validate_identifier(&self.secret_ref_id, "secret_ref_id")?;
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
        Ok(prompt_req)
    }
}

fn validate_identifier(value: &str, field: &str) -> Result<(), GuiError> {
    if value.trim().is_empty()
        || value.trim() != value
        || value.len() > MAX_IDENTIFIER_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(GuiError::InvalidInput {
            detail: format!(
                "{field} invalide (requis non vide, sans contrôle, <= {MAX_IDENTIFIER_BYTES} octets)"
            ),
        });
    }
    Ok(())
}

/// État final non secret retourné à la `WebView` après exécution du pont natif.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeSecretImportState {
    /// Secret capturé dans un tampon protégé côté hôte natif et accepté.
    Completed,
    /// Saisie annulée explicitement par l'utilisateur.
    Cancelled,
    /// Aucun canal natif interactif disponible (aucun repli en clair).
    NoInteractiveChannel,
    /// Entrée vide rejetée.
    EmptyRejected,
    /// Entrée au-delà du plafond autorisé (`<= 64 Kio`), zéroïsée et rejetée.
    TooLong,
}

/// issue non secrète retournée à la `WebView` (`REQ-SEC-003`).
///
/// Ne porte jamais d'octets secrets, ni en JSON, ni en `Debug`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeSecretImportOutcome {
    /// Identifiant de session d'import `BeginSecretImport`.
    pub import_session_id: String,
    /// Identifiant logique de la référence de secret ciblée.
    pub secret_ref_id: String,
    /// État final de la capture native.
    pub state: NativeSecretImportState,
    /// Nombre d'octets acceptés côté hôte (`0` hors état `completed`).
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
/// (par défaut [`TtySecretPrompt`]).
pub struct PlatformSecretPromptReader<P = TtySecretPrompt> {
    prompt: P,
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
        Self { prompt }
    }
}

impl<P> fmt::Debug for PlatformSecretPromptReader<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformSecretPromptReader")
            .field("prompt", &"[REDACTED_PORT]")
            .finish()
    }
}

impl<P: SecretPromptPort> NativeSecretReader for PlatformSecretPromptReader<P> {
    fn read_native_secret(
        &self,
        spec: &NativeSecretImportSpec,
    ) -> Result<NativeSecretReadResult, GuiError> {
        let prompt_req = spec.validate()?;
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

/// Exécute côté hôte Rust la lecture native bornée (`<= 64 Kio`) puis zéroïse le tampon mémoire
/// avant de retourner uniquement les métadonnées [`NativeSecretImportOutcome`].
///
/// # Errors
/// Propage [`complete_native_secret_import_with_sink`].
pub fn complete_native_secret_import<R>(
    spec: &NativeSecretImportSpec,
    reader: &R,
) -> Result<NativeSecretImportOutcome, GuiError>
where
    R: NativeSecretReader + ?Sized,
{
    complete_native_secret_import_with_sink(spec, reader, |_spec, _buf| Ok(()))
}

/// Commande Tauri `gui_complete_native_secret_import` (`REQ-SEC-003`).
///
/// Exécute la lecture bloquante dans `tokio::task::spawn_blocking` via le [`NativeSecretReader`]
/// de [`GuiAppState`] et ne renvoie jamais aucun octet secret à la `WebView`.
///
/// # Errors
/// Retourne [`GuiError`] (sans octet secret) si la spécification ou la capture native échoue.
#[tauri::command]
pub async fn gui_complete_native_secret_import(
    state: tauri::State<'_, GuiAppState>,
    input: NativeSecretImportSpec,
) -> Result<NativeSecretImportOutcome, GuiError> {
    let reader = state.secret_reader();
    tokio::task::spawn_blocking(move || complete_native_secret_import(&input, reader.as_ref()))
        .await
        .map_err(|err| GuiError::SecretImport {
            detail: format!("tâche native de capture interrompue : {err}"),
        })?
}
